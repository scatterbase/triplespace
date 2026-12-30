//! What an erasure takes from the queues, the followers' rows, the jobs and the log's
//! events (01 §5; 03 §9.9, §9.10; 0126 A57 to A60). The battery (`battery.rs`) erases once
//! the worker has caught up, so what waits in a queue at that moment is held here.

use scatter_projection::Backend as _;

use super::erasure::{
    drain, erase, job_event, job_event_as_it_was, job_row, rebuilds_alike, record_of,
};
use super::*;

/// The report projection's waiting rows of the tenant, as `(key, attempts)`.
async fn report_work(db: &tokio_postgres::Client) -> Vec<(String, i32)> {
    db.query(
        "SELECT key, attempts FROM ops.projection_work
         WHERE projection = 'report' AND tenant = $1 ORDER BY id",
        &[&TENANT],
    )
    .await
    .unwrap()
    .iter()
    .map(|r| (r.get(0), r.get(1)))
    .collect()
}

/// The tenant's report entries, one string per row.
async fn entries(db: &tokio_postgres::Client) -> Vec<String> {
    db.query(
        "SELECT concat_ws('|', report, scope, key, sort_value, detail)
         FROM view.report_entry WHERE tenant = $1 ORDER BY 1",
        &[&TENANT],
    )
    .await
    .unwrap()
    .iter()
    .map(|r| r.get(0))
    .collect()
}

/// Writes `text` as the page `title` and gives the revision's ID.
async fn edit(c: &mut Client, token: &str, title: &str, text: &str) -> u64 {
    let e = c
        .api_post(&format!(
            "action=edit&title={}&text={}&token={}",
            enc(title),
            enc(text),
            enc(token)
        ))
        .await;
    e["edit"]["newrevid"]
        .as_u64()
        .unwrap_or_else(|| panic!("{e}"))
}

/// 0126 §2 (A57); 03 §9.6, §9.9: the report projection's rows name the titles and the
/// categories to compute again. An erasure of a page's text finds the tenant's rows as
/// they wait, those a worker gave up on included, and puts one row that computes every
/// report again in their place, so that the queue names nothing only the erased text did.
/// The error a row of any projection keeps can quote what it met, so its text goes too,
/// and that the row failed, and how often, stays. The reports come out as a rebuild makes
/// them.
#[tokio::test(flavor = "multi_thread")]
async fn a_report_waiting_for_the_worker_names_nothing_of_an_erased_text() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("queuedreports").await;
    grant(&app, "Alice", "suppress").await;
    let at = alice.csrf().await;
    let db = direct(&database).await;
    triplespace_projections::reports::rebuild(app.pool(), TENANT)
        .await
        .unwrap();
    drain(&database).await;
    let first = edit(
        &mut alice,
        &at,
        "Project:Queued",
        "See [[Project:Zzlink]]. [[Category:Zzcat]]",
    )
    .await;
    edit(&mut alice, &at, "Project:Queued", "Clean.").await;
    // A row the worker gave up on, and one of another projection that failed once, each
    // with an error that quotes the text.
    let parked = db
        .execute(
            "UPDATE ops.projection_work SET attempts = 100, failed_at = now(),
                    last_error = 'reports: no page \"Zzlink\"'
             WHERE projection = 'report' AND tenant = $1 AND key LIKE 'title:%Zzlink'",
            &[&TENANT],
        )
        .await
        .unwrap();
    assert!(
        parked > 0,
        "the link's title waits: {:?}",
        report_work(&db).await
    );
    db.execute(
        "INSERT INTO ops.projection_work
             (projection, tenant, partition, \"offset\", key, attempts, failed_at, last_error)
         VALUES ('entity', $1, 0, 0, 'Q1', 100, now(), 'entity: bad link \"Zzlink\"')",
        &[&TENANT],
    )
    .await
    .unwrap();
    let waiting = report_work(&db).await;
    for named in ["Zzlink", "Zzcat"] {
        assert!(
            waiting.iter().any(|(key, _)| key.contains(named)),
            "{waiting:?}"
        );
    }

    let record = record_of(&mut alice, first).await;
    let r = erase(
        &mut alice,
        record,
        json!({"reason": "privacy", "authority": "ticket:1", "token": at}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    // Before any worker runs.
    common::held_only(&database, &["Zzlink", "Zzcat"], &[], "after the erasure").await;
    assert_eq!(report_work(&db).await, [("tenant".to_string(), 0)]);
    let failed = db
        .query_one(
            "SELECT attempts, failed_at IS NOT NULL, last_error FROM ops.projection_work
             WHERE projection = 'entity' AND tenant = $1 AND attempts > 0",
            &[&TENANT],
        )
        .await
        .unwrap();
    assert_eq!(failed.get::<_, i32>(0), 100);
    assert!(failed.get::<_, bool>(1));
    assert!(failed.get::<_, Option<String>>(2).is_some());
    drain(&database).await;
    assert_eq!(report_work(&db).await, []);
    let kept = entries(&db).await;
    triplespace_projections::reports::rebuild(app.pool(), TENANT)
        .await
        .unwrap();
    assert_eq!(entries(&db).await, kept, "as a rebuild makes them");
}

/// 0126 §2 (A57): the same while a worker holds the rows. The erasure waits for the worker's
/// unit of work, and a worker that failed and records its error once the erasure is done
/// finds no row of those keys to write it on.
#[tokio::test(flavor = "multi_thread")]
async fn a_report_a_worker_holds_is_taken_by_an_erasure() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("heldreports").await;
    grant(&app, "Alice", "suppress").await;
    let at = alice.csrf().await;
    let db = direct(&database).await;
    triplespace_projections::reports::rebuild(app.pool(), TENANT)
        .await
        .unwrap();
    drain(&database).await;
    let first = edit(&mut alice, &at, "Project:Held", "See [[Project:Zzlink]].").await;
    edit(&mut alice, &at, "Project:Held", "Clean.").await;
    let record = record_of(&mut alice, first).await;

    let worker = triplespace_projections::PgBackend::new(app.pool().clone());
    let mut cx = worker.begin().await.unwrap();
    let claimed = worker
        .claim(&mut cx, "report", TENANT, 100, 8)
        .await
        .unwrap();
    assert!(claimed.iter().any(|q| q.work.key.contains("Zzlink")));
    let mut other = Client {
        router: alice.router.clone(),
        cookie: alice.cookie.clone(),
    };
    let body = json!({"reason": "privacy", "authority": "ticket:1", "token": at});
    let erasing = tokio::spawn(async move { erase(&mut other, record, body).await });
    tokio::time::sleep(std::time::Duration::from_millis(700)).await;
    assert!(!erasing.is_finished(), "the erasure waits for the worker");
    worker.rollback(cx).await.unwrap();
    let r = erasing.await.unwrap();
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let ids: Vec<u64> = claimed.iter().map(|q| q.id).collect();
    let mut cx = worker.begin().await.unwrap();
    worker
        .fail(&mut cx, &ids, "reports: no page \"Zzlink\"")
        .await
        .unwrap();
    worker.commit(cx).await.unwrap();
    common::held_only(&database, &["Zzlink"], &[], "after the worker's error").await;
    assert_eq!(report_work(&db).await, [("tenant".to_string(), 0)]);
}

/// The rows the activity holds of the tenant's `log` partition, one string per row, for
/// the comparison with a rebuild.
async fn log_rows(database: &str) -> Vec<String> {
    direct(database)
        .await
        .query(
            "SELECT concat_ws('|', a.\"offset\", a.kind, a.log_type, a.log_action, a.logid,
                    a.actor_key, a.comment, a.visibility, a.params::text)
             FROM view.activity a JOIN log.partition p USING (partition)
             WHERE a.tenant = $1 AND p.name = 'log' ORDER BY a.\"offset\"",
            &[&TENANT],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect()
}

/// The tenant's partition `name`, as the API names it.
async fn partition_of(db: &tokio_postgres::Client, name: &str) -> (i64, u64) {
    let p: i64 = db
        .query_one(
            "SELECT partition FROM log.partition WHERE tenant = $1 AND name = $2",
            &[&TENANT, &name],
        )
        .await
        .unwrap()
        .get(0);
    (p, u64::from_ne_bytes(p.to_ne_bytes()))
}

/// The offsets under `key` in the tenant's partition `name`, oldest first.
async fn offsets(db: &tokio_postgres::Client, name: &str, key: &str) -> Vec<u64> {
    let (partition, _) = partition_of(db, name).await;
    db.query(
        "SELECT \"offset\" FROM log.record WHERE partition = $1 AND key = $2 ORDER BY 1",
        &[&partition, &key],
    )
    .await
    .unwrap()
    .iter()
    .map(|r| u64::try_from(r.get::<_, i64>(0)).unwrap())
    .collect()
}

/// Saves settings of the tenant, as the settings page does.
async fn save(c: &mut Client, token: &str, set: Value, summary: Option<&str>) {
    let base = c.rest("GET", "/settings", None).await.body["base"].clone();
    let mut body = json!({"set": set, "base": base, "token": token});
    if let Some(s) = summary {
        body["summary"] = json!(s);
    }
    let r = c.rest("PATCH", "/settings", Some(body)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
}

/// The `settings/change` events the public log shows after the first `earlier`, oldest
/// first.
async fn setting_events(c: &mut Client, earlier: usize) -> Vec<Value> {
    let mut events = c
        .api(
            "action=query&list=logevents&letype=settings&ledir=newer&lelimit=50\
         &leprop=ids%7Ctype%7Cdetails%7Ccomment",
        )
        .await["query"]["logevents"]
        .as_array()
        .cloned()
        .unwrap();
    events.drain(..earlier);
    events
}

/// 0126 §2 (A59); 01 §5.1; 16 §2.3: a save of the settings writes the config record and,
/// in the log, a `settings/change` event that holds each setting's old and new value. The
/// erasure of the record's content takes the content of the events that quote it, the
/// save's own and the next change's, whose old value it is, by an `erase` record of their
/// own in the same unit of work, and says so. The events keep their places in the log and
/// say that a setting changed. An event that quotes another record, of the same value
/// even, stands. The event's comment is the record's, and goes when the record's does.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn an_erased_setting_is_in_no_event_of_the_log() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("erasedsetting").await;
    grant(&app, "Alice", "suppress").await;
    let at = alice.csrf().await;
    let db = direct(&database).await;
    let mut anon = Client {
        router: alice.router.clone(),
        cookie: None,
    };
    let body = |parts: Option<Value>| {
        let mut b = json!({"reason": "privacy", "authority": "ticket:1", "token": at});
        if let Some(p) = parts {
            b["parts"] = p;
        }
        b
    };
    for (set, summary) in [
        (json!({"site.name": "Zzfirst"}), None),
        // One save of two settings is one event.
        (
            json!({"site.name": "Zzsecret", "site.language": "de"}),
            Some("Zzwhy"),
        ),
        (json!({"site.name": "Zztwice"}), None),
        (json!({"site.name": "Zzbetween"}), None),
        (json!({"site.name": "Zztwice"}), None),
        (json!({"site.name": "Zzlast"}), None),
    ] {
        save(&mut alice, &at, set, summary).await;
    }
    // The instance was made with a name of its own, and with settings saved for it.
    let named = offsets(&db, "config", "site:site.name").await;
    let named = &named[named.len() - 6..];
    let events = offsets(&db, "log", "settings").await;
    let earlier = events.len() - 6;
    let events = &events[earlier..];
    let (_, config) = partition_of(&db, "config").await;
    let (_, log) = partition_of(&db, "log").await;
    let also = |offsets: &[u64], parts: &Value| -> Value {
        offsets
            .iter()
            .map(|o| json!({"partition": log.to_string(), "offset": o, "parts": parts}))
            .collect()
    };
    common::held_first(&database, &["Zzsecret", "Zztwice", "Zzwhy"]).await;

    // The second save's event quotes the name as the new value, the third's as the old.
    let r = erase(
        &mut alice,
        (config, named[1]),
        body(Some(json!(["content"]))),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(
        r.body["erased"]["also"],
        also(&events[1..3], &json!(["content"])),
        "{}",
        r.body
    );
    common::held_only(&database, &["Zzsecret"], &[], "after the erasure").await;
    let shown = setting_events(&mut anon, earlier).await;
    assert_eq!(shown.len(), 6, "each event keeps its place: {shown:?}");
    for (i, e) in shown.iter().enumerate() {
        assert_eq!(
            (&e["type"], &e["action"]),
            (&json!("settings"), &json!("change"))
        );
        let taken = i == 1 || i == 2;
        assert_eq!(e.get("actionhidden").is_some(), taken, "{e}");
        assert_eq!(e.get("params").is_some(), !taken, "{e}");
    }
    let feed = anon
        .rest("GET", "/activity?type=settings&limit=50", None)
        .await;
    assert_eq!(feed.status, StatusCode::OK, "{}", feed.body);
    assert_eq!(
        feed.body
            .to_string()
            .matches("\"action\":\"change\"")
            .count(),
        earlier + 6,
        "{}",
        feed.body
    );

    // The save's comment is the record's and the event's.
    let r = erase(
        &mut alice,
        (config, named[1]),
        body(Some(json!(["comment"]))),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(
        r.body["erased"]["also"],
        also(&events[1..2], &json!(["comment"])),
        "{}",
        r.body
    );
    let second = offsets(&db, "config", "site:site.language").await;
    let second = *second.last().unwrap();
    let r = erase(&mut alice, (config, second), body(Some(json!(["comment"])))).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    common::held_only(&database, &["Zzwhy"], &[], "after the comments").await;

    // A name that was set twice: the first record's erasure takes the event that set it
    // and the one that changed it, and leaves those of the second, which stands.
    let r = erase(
        &mut alice,
        (config, named[2]),
        body(Some(json!(["content"]))),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    // The event that set it lost its content with the name before it.
    assert_eq!(
        r.body["erased"]["also"],
        also(&events[3..4], &json!(["content"])),
        "{}",
        r.body
    );
    let shown = setting_events(&mut anon, earlier).await;
    assert_eq!(
        shown[4]["params"]["changes"][0]["new"], "Zztwice",
        "{shown:?}"
    );
    assert_eq!(
        shown[5]["params"]["changes"][0]["old"], "Zztwice",
        "{shown:?}"
    );

    // A record whose content went before an erasure took its events: erased again, the
    // events that quote it go.
    let (partition, _) = partition_of(&db, "config").await;
    scatter_log_postgres::log::erase_parts(
        &db,
        u64::from_ne_bytes(partition.to_ne_bytes()),
        named[4],
        &[scatter_log::body::CONTENT],
        None,
    )
    .await
    .unwrap();
    let r = erase(&mut alice, (config, named[4]), body(None)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(
        r.body["erased"]["also"],
        also(&events[4..6], &json!(["content"])),
        "{}",
        r.body
    );
    common::held_only(&database, &["Zztwice"], &[], "after the second").await;
    // What no erasure asked for stands: the first event, and the name the tenant shows.
    let shown = setting_events(&mut anon, earlier).await;
    assert_eq!(
        shown[0]["params"]["changes"][0]["new"], "Zzfirst",
        "{shown:?}"
    );

    let before = log_rows(&database).await;
    rebuilds_alike(&database).await;
    assert_eq!(
        log_rows(&database).await,
        before,
        "a rebuild derives the same"
    );
}

/// What a reader without `ts-viewrejects` asks the outputs that show a log event.
const EVENT_READS: &[&str] = &[
    "/w/api.php?action=query&list=logevents&lelimit=50&leprop=ids%7Ctitle%7Ctype%7Cuser%7Cuserid\
     %7Ctimestamp%7Ccomment%7Cparsedcomment%7Cdetails%7Ctags&format=json",
    "/w/api.php?action=query&list=recentchanges&rclimit=50&rctype=edit%7Cnew%7Clog&rcprop=ids\
     %7Ctitle%7Cuser%7Ccomment%7Cparsedcomment%7Cloginfo%7Ctags&format=json",
    "/w/api.php?action=query&list=usercontribs&ucuser=Alice&uclimit=50&ucprop=ids%7Ctitle\
     %7Ccomment%7Cparsedcomment&format=json",
    "/w/rest.php/triplespace/v0/activity?limit=50",
    "/w/rest.php/triplespace/v0/jobs",
];

/// 0126 §2 (A60); 0118 §6 (A5); 09 §9.5; 01 §5.1: the reason a job's submitter gave is the
/// comment part of the job's start record, and no parameter of it. It is shown where it
/// was: to the job's own actor and to a holder of `ts-viewrejects`, on the job's page, and
/// in no output that shows other events' comments, to a reader with no account or with
/// one. A moderator who hides the event's comment takes the reason from both, while the job
/// runs as after it (A73). Erasing the event's comment takes it from the log, the job's row
/// and the row the runner would run the job from again, and the job's status and counts
/// stand.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn a_jobs_reason_goes_with_the_comment_of_its_start() {
    use triplespace_api_ingest::jobs;
    const WHY: &str = "Zzjobreason";
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("jobreason").await;
    grant(&app, "Alice", "suppress").await;
    let mut carol = account(&alice.router, "Carol", "carol-secret-1234").await;
    let mut anon = Client {
        router: alice.router.clone(),
        cookie: None,
    };
    let at = alice.csrf().await;
    let db = direct(&database).await;
    marker::set_setting(&database, "import.sync_pages", "1").await;
    let page =
        |title: &str| export_page(title, 4, "2021-03-04T05:06:07Z", "Someone", None, "Text.");
    let xml = export_of(&[page("Project:One"), page("Project:Two")]);
    let r = import_file_with(&mut alice, &at, &[("summary", WHY)], &xml).await;
    let job = r["job"]["id"].as_u64().unwrap_or_else(|| panic!("{r}"));
    let ran = Box::pin(jobs::run_once(
        app.store(),
        app.pipeline(),
        &jobs::Runner::new("reason"),
        triplespace_cli::common::now,
    ))
    .await
    .expect("the pass")
    .expect("a job waited");
    assert_eq!((ran.job_id, ran.error), (job, None));
    drain(&database).await;
    let job_id = i64::try_from(job).unwrap();
    let start = job_event(&db, job_id, "start").await;
    let slot = scatter_log_postgres::log::read(&db, start.0, start.1)
        .await
        .unwrap();
    let record = slot.record().unwrap();
    assert_eq!(
        record.body().comment().value().unwrap(),
        Some(scatter_log::cbor::Value::text(WHY)),
        "the start's comment"
    );
    assert!(!format!("{:?}", record.body().content()).contains(WHY));
    // The columns of the store: the record, and the job's row.
    common::held_only(
        &database,
        &[WHY],
        &["log.record.body", "view.job.params"],
        "once the job ran",
    )
    .await;

    // Who is shown it.
    let own = alice.rest("GET", &format!("/jobs/{job}"), None).await;
    assert_eq!(own.body["params"]["summary"], WHY, "{}", own.body);
    for reader in [&mut anon, &mut carol] {
        let page = reader.rest("GET", &format!("/jobs/{job}"), None).await;
        assert_eq!(page.status, StatusCode::OK, "{}", page.body);
        assert!(!page.body.to_string().contains(WHY), "{}", page.body);
        for uri in EVENT_READS {
            let r = reader.send("GET", uri, None, None, &[]).await;
            assert_eq!(r.status, StatusCode::OK, "{uri}: {}", r.body);
            assert!(!r.body.to_string().contains(WHY), "{uri}: {}", r.body);
        }
        // The `log` partition is no reader's (01 §1.4), so no record of it is served.
        let r = reader
            .rest("GET", &format!("/record/{}/{}", start.0, start.1), None)
            .await;
        assert!(!r.status.is_success(), "{}", r.body);
        assert!(!r.body.to_string().contains(WHY), "{}", r.body);
    }
    // Nor do the lists show it to those who may read it: the job's page does.
    for uri in EVENT_READS.iter().filter(|u| !u.ends_with("/jobs")) {
        let r = alice.send("GET", uri, None, None, &[]).await;
        assert!(!r.body.to_string().contains(WHY), "{uri}: {}", r.body);
    }
    // A moderator hides the event's comment: the job's page withholds it from everyone, as
    // the log does another event's.
    let logid: i64 = db
        .query_one(
            "SELECT logid FROM view.activity WHERE tenant = $1 AND log_type = 'job'
                AND log_action = 'start' AND target_id = $2",
            &[&TENANT, &job.to_string()],
        )
        .await
        .unwrap()
        .get(0);
    for (hide, shown) in [("hide", Value::Null), ("show", json!(WHY))] {
        let r = alice
            .api_post(&format!(
                "action=revisiondelete&type=logging&ids={logid}&{hide}=comment&token={}",
                enc(&at)
            ))
            .await;
        assert_eq!(r["revisiondelete"]["status"], "Success", "{r}");
        let own = alice.rest("GET", &format!("/jobs/{job}"), None).await;
        assert_eq!(own.body["params"]["summary"], shown, "{}", own.body);
        let list = alice.rest("GET", "/jobs", None).await;
        assert_eq!(
            list.body.to_string().contains(WHY),
            hide == "show",
            "{}",
            list.body
        );
    }
    let r = import_file_with(&mut alice, &at, &[("summary", "Beside")], &xml).await;
    assert!(r["job"]["id"].as_u64().is_some(), "{r}");

    // The job's row of the queue, as it stands while the job runs.
    db.execute(
        "INSERT INTO ops.job_queue (tenant, job_id, partition, kind, params, actor_key)
         SELECT tenant, $2, partition, kind, jsonb_build_object('summary', $3::text), actor_key
         FROM ops.job_queue WHERE tenant = $1 LIMIT 1",
        &[&TENANT, &job_id, &WHY],
    )
    .await
    .unwrap();
    for (hide, shown) in [("hide", Value::Null), ("show", json!(WHY))] {
        let r = alice
            .api_post(&format!(
                "action=revisiondelete&type=logging&ids={logid}&{hide}=comment&token={}",
                enc(&at)
            ))
            .await;
        assert_eq!(r["revisiondelete"]["status"], "Success", "{r}");
        let own = alice.rest("GET", &format!("/jobs/{job}"), None).await;
        assert_eq!(own.body["status"], "queued", "{}", own.body);
        assert_eq!(own.body["params"]["summary"], shown, "{}", own.body);
        let list = alice.rest("GET", "/jobs", None).await;
        assert_eq!(
            list.body.to_string().contains(WHY),
            hide == "show",
            "{}",
            list.body
        );
    }
    let status = job_row(&db, job_id).await;
    let r = erase(
        &mut alice,
        start,
        json!({"reason": "privacy", "authority": "ticket:1", "token": at}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["erased"]["parts"], json!(["comment"]), "{}", r.body);
    common::held_only(&database, &[WHY], &[], "when the erasure answers").await;
    assert_eq!(job_row(&db, job_id).await, status);
    db.execute("DELETE FROM ops.job_queue WHERE job_id = $1", &[&job_id])
        .await
        .unwrap();
    let own = alice.rest("GET", &format!("/jobs/{job}"), None).await;
    assert_eq!(own.body["status"], "finished", "{}", own.body);
    assert_eq!(
        own.body["params"],
        json!({"history": "full"}),
        "{}",
        own.body
    );
    // The start's content is an act's, and stands.
    let r = erase(
        &mut alice,
        start,
        json!({"reason": "privacy", "authority": "ticket:1", "parts": ["content"], "token": at}),
    )
    .await;
    assert_eq!(r.body["code"], "ts-erase-act", "{}", r.body);
    let before = log_rows(&database).await;
    rebuilds_alike(&database).await;
    assert_eq!(log_rows(&database).await, before);
    assert_eq!(job_row(&db, job_id).await, status);
}

/// 0126 §2 (A60): a start written before the reason was its comment holds it in its
/// content, among the job's parameters. Erasing the event's comment takes that content
/// too, by an `erase` record of its own, and says so: the job stands with its status and
/// counts, and without its source and parameters, as a rebuild derives it.
#[tokio::test(flavor = "multi_thread")]
async fn a_start_that_holds_the_reason_in_its_content_loses_it() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("oldjobreason").await;
    grant(&app, "Alice", "suppress").await;
    let at = alice.csrf().await;
    let db = direct(&database).await;
    let actor: String = db
        .query_one(
            "SELECT actor_key FROM view.actor WHERE tenant = $1 AND name = 'Alice'",
            &[&TENANT],
        )
        .await
        .unwrap()
        .get(0);
    for (job, mode, field) in [
        (9_100_000_u64, "import", "summary"),
        (9_100_001, "nuke", "reason"),
    ] {
        job_event_as_it_was(
            &app,
            &actor,
            job,
            "start",
            json!({"source": "upload", "graph": "pages", "mode": mode,
                   "args": {field: "Zzoldreason", "target": "Zzkept"}}),
        )
        .await;
        job_event_as_it_was(
            &app,
            &actor,
            job,
            "finish",
            json!({"counts": {"created": 3}}),
        )
        .await;
        let id = i64::try_from(job).unwrap();
        let own = alice.rest("GET", &format!("/jobs/{job}"), None).await;
        assert_eq!(own.body["params"][field], "Zzoldreason", "{}", own.body);
        let status = job_row(&db, id).await;
        let start = job_event(&db, id, "start").await;
        let r = erase(
            &mut alice,
            start,
            json!({"reason": "privacy", "authority": "ticket:1", "token": at}),
        )
        .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        assert_eq!(r.body["erased"]["parts"], json!(["comment"]), "{}", r.body);
        assert_eq!(
            r.body["erased"]["also"],
            json!([{"offset": start.1, "parts": ["content"]}]),
            "{}",
            r.body
        );
        common::held_only(&database, &["Zzoldreason"], &[], "after the erasure").await;
        assert_eq!(job_row(&db, id).await, status);
        let own = alice.rest("GET", &format!("/jobs/{job}"), None).await;
        assert_eq!(own.body["status"], "finished", "{}", own.body);
        assert_eq!(own.body["params"], json!({}), "{}", own.body);
        assert_eq!(own.body["counts"]["created"], 3, "{}", own.body);
    }
    let jobs = |c: tokio_postgres::Client| async move {
        c.query(
            "SELECT row_to_json(j)::text FROM view.job j WHERE tenant = $1 ORDER BY job_id",
            &[&TENANT],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get::<_, String>(0))
        .collect::<Vec<_>>()
    };
    let before = (
        jobs(direct(&database).await).await,
        log_rows(&database).await,
    );
    rebuilds_alike(&database).await;
    let after = (
        jobs(direct(&database).await).await,
        log_rows(&database).await,
    );
    assert_eq!(after, before, "a rebuild derives the same");
}

/// The rejects a follower's row holds, as text.
async fn open_rejects(db: &tokio_postgres::Client, tenant: &str, name: &str) -> String {
    db.query_one(
        "SELECT coalesce(job::text, '') FROM ops.repo_cursor WHERE tenant = $1 AND name = $2",
        &[&tenant, &name],
    )
    .await
    .unwrap()
    .get(0)
}

/// A follower's jobs with one rejected line each: the day's open job and the day before's,
/// still compacting.
fn jobs_with_rejects(open: &str, closing: &str) -> Value {
    let job = |id: u64, reason: &str| {
        json!({"id": id, "day": 20_000 + id, "counts": {"created": 0, "merged": 0,
               "unchanged": 0, "rejected": 1}, "batches": 1, "rows": 1, "late": 0, "stale": 0,
               "rejected_total": 1, "rejects": [{"line": 1, "reason": reason}]})
    };
    json!({
        "open": job(2, open),
        "closing": {"job": job(1, closing), "partition": 7, "to": 10, "at": 5, "removed": 0},
    })
}

/// 0126 §2 (A58); 0092 §3: the rejects a follower keeps in its row until its day closes go
/// with an erasure, in its unit of work. An erasure in a tenant reaches the rows of the
/// tenant's entity sources, and a takedown in a mirror the row of that mirror's follower;
/// neither reaches the other's, and the counts stand.
#[tokio::test]
async fn an_erasure_takes_the_open_rejects_of_the_followers_it_concerns() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) =
        instance_mirroring("openrejects", None, vec!["internetdomains".into()]).await;
    // A version of the test's own: the dump's file is named by it, and the tests run at once.
    super::erasure::mirror_sync(
        &database,
        "20261011",
        super::erasure::mirror_dump("Taken down", 71),
        true,
    )
    .await;
    app.work_until_idle(100_000).await.unwrap();
    grant(&app, "Alice", "suppress").await;
    let at = alice.csrf().await;
    let db = direct(&database).await;
    for (tenant, kind, name, open, closing) in [
        ("", "provider", "internetdomains", "Zzmirror1", "Zzmirror2"),
        ("", "provider", "wikidata", "Zzother1", "Zzother2"),
        (TENANT, "source", "lb", "Zzsource1", "Zzsource2"),
    ] {
        db.execute(
            "INSERT INTO ops.repo_cursor (tenant, kind, name, job) VALUES ($1, $2, $3, $4)
             ON CONFLICT (tenant, kind, name) DO UPDATE SET job = EXCLUDED.job",
            &[&tenant, &kind, &name, &jobs_with_rejects(open, closing)],
        )
        .await
        .unwrap();
    }
    let first = edit(&mut alice, &at, "Project:Beside", "First.").await;
    edit(&mut alice, &at, "Project:Beside", "Second.").await;
    let record = record_of(&mut alice, first).await;
    let r = erase(
        &mut alice,
        record,
        json!({"reason": "privacy", "authority": "ticket:1", "token": at}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let mine = open_rejects(&db, TENANT, "lb").await;
    assert!(!mine.contains("Zzsource"), "{mine}");
    assert!(mine.contains("\"rejected_total\": 1"), "{mine}");
    let theirs = open_rejects(&db, "", "internetdomains").await;
    assert!(
        theirs.contains("Zzmirror1") && theirs.contains("Zzmirror2"),
        "{theirs}"
    );

    let r = alice
        .rest(
            "POST",
            "/entity/XDQ21/mirror/erase",
            Some(json!({"reason": "legal", "authority": "notice:7", "token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let theirs = open_rejects(&db, "", "internetdomains").await;
    assert!(!theirs.contains("Zzmirror"), "{theirs}");
    assert!(theirs.contains("\"rejected_total\": 1"), "{theirs}");
    let other = open_rejects(&db, "", "wikidata").await;
    assert!(
        other.contains("Zzother1") && other.contains("Zzother2"),
        "{other}"
    );
}

/// The clock a follower of [`Paced`] runs by: microseconds added to the present.
static AHEAD: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn paced_now() -> u64 {
    triplespace_cli::common::now() + AHEAD.load(std::sync::atomic::Ordering::SeqCst)
}

/// A source of batches of one rejected change each, that takes an entity of the mirror
/// down while the batch before is written and saved: what a running follower holds in
/// memory is then older than the takedown.
struct Paced {
    client: Client,
    database: String,
    token: String,
    read: u32,
}

impl Paced {
    /// Waits until the follower's row holds `text`.
    async fn saved(&self, text: &str) -> Result<String, scatter_ingest::IngestError> {
        let db = direct(&self.database).await;
        for _ in 0..500 {
            let row = open_rejects(&db, "", "internetdomains").await;
            if row.contains(text) {
                return Ok(row);
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        Err(scatter_ingest::IngestError::Store(format!(
            "the follower's row never held {text}"
        )))
    }

    async fn take_down(&mut self, id: &str) {
        let body = json!({"reason": "legal", "authority": "notice:7", "token": self.token});
        let path = format!("/entity/{id}/mirror/erase");
        let r = self.client.rest("POST", &path, Some(body)).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    }
}

impl scatter_ingest::ChangeSource<triplespace_api_ingest::PgIngest> for Paced {
    type Position = triplespace_api_ingest::follow::Saved;
    type Saver = triplespace_api_ingest::follow::Saver;

    async fn next(
        &mut self,
    ) -> Result<(scatter_ingest::ChangeBatch, Self::Position), scatter_ingest::IngestError> {
        self.read += 1;
        let reject = |reason: &str| scatter_ingest::SyncItem::Rejected {
            upstream_id: "Q90".into(),
            reason: reason.into(),
        };
        let mut batch = scatter_ingest::ChangeBatch::default();
        match self.read {
            1 => batch.items = vec![reject("Zzheld1")],
            // The first line is saved, and in memory; the takedown takes the row's.
            2 => {
                self.saved("Zzheld1").await?;
                self.take_down("XDQ21").await;
                batch.items = vec![reject("Zzheld2")];
            }
            // Read after the takedown: kept, but for what is said of the entity taken
            // down, whose key is held (01 §5.4).
            3 => {
                batch.items = vec![
                    reject("Zzheld3"),
                    scatter_ingest::SyncItem::Rejected {
                        upstream_id: "Q21".into(),
                        reason: "Zzheldkey".into(),
                    },
                ];
            }
            4 => {
                let row = self.saved("Zzheld3").await?;
                assert!(!row.contains("Zzheld1"), "written back: {row}");
                assert!(!row.contains("Zzheldkey"), "a held key's line: {row}");
                // The next takedown comes as the day ends: the lines the follower holds
                // are about to become the day's record of rejected lines.
                self.take_down("XDQ22").await;
                AHEAD.fetch_add(86_400_000_000, std::sync::atomic::Ordering::SeqCst);
                batch.caught_up = true;
            }
            _ => batch.caught_up = true,
        }
        let at = triplespace_api_ingest::follow::Saved::at(paced_now() / 1_000_000);
        Ok((batch, at))
    }

    async fn state(&mut self) -> Result<scatter_ingest::FollowState, scatter_ingest::IngestError> {
        Ok(triplespace_api_ingest::follow::position(
            &direct(&self.database).await,
            "",
            triplespace_api_ingest::follow::KIND_PROVIDER,
            "internetdomains",
        )
        .await?
        .state)
    }

    fn saver(&self) -> Self::Saver {
        triplespace_api_ingest::follow::Saver::new(
            "",
            triplespace_api_ingest::follow::KIND_PROVIDER,
            "internetdomains",
            paced_now,
        )
    }
}

/// 0126 §2 (A58); 0092 A8, A10: a running follower holds its open rejects in memory as
/// well. A takedown while it runs empties its row, and the follower drops its own copy at
/// its next save instead of writing it back, and before the day's close writes it to the
/// log. What it rejects afterwards it keeps, but for a line about the entity taken down,
/// and the day's counts stand.
#[tokio::test(flavor = "multi_thread")]
async fn a_running_follower_drops_the_rejects_an_erasure_took() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) =
        instance_mirroring("heldrejects", None, vec!["internetdomains".into()]).await;
    super::erasure::mirror_sync(
        &database,
        "20261012",
        super::erasure::mirror_dump("Taken down", 71),
        true,
    )
    .await;
    app.work_until_idle(100_000).await.unwrap();
    grant(&app, "Alice", "suppress").await;
    let token = alice.csrf().await;
    let operator = triplespace_cli::common::farm_at(&database)
        .await
        .unwrap()
        .operator()
        .to_string();
    let mut source = Paced {
        client: Client {
            router: alice.router.clone(),
            cookie: alice.cookie.clone(),
        },
        database: database.clone(),
        token,
        read: 0,
    };
    let out = Box::pin(scatter_ingest::run_follow(
        app.store(),
        app.pipeline(),
        "",
        "internetdomains",
        scatter_ingest::write::Attestation::by(&operator),
        &mut source,
        scatter_providers::Registry::default_registry(),
        paced_now,
        10,
        true,
    ))
    .await
    .unwrap();
    // The line about the held key is no reject: nothing was taken from it.
    assert_eq!(
        (out.batches, out.counts.rejected, out.counts.unchanged),
        (4, 3, 1)
    );
    common::held_only(
        &database,
        &["Zzheld1", "Zzheld2", "Zzheld3", "Zzheldkey"],
        &[],
        "once the day has closed",
    )
    .await;
    let counts: Value = direct(&database)
        .await
        .query_one(
            "SELECT counts FROM view.job WHERE tenant = '' AND status = 'finished'
                AND params->'follow' = 'true'::jsonb",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(counts["rejected"], 3, "{counts}");
}

/// What of the stored reports' writes fails, with an error that quotes `Zzlink`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Broken {
    /// Every one.
    All,
    /// That of an entry named `Zzlink`.
    One,
    /// None.
    Nothing,
}

/// Makes the writes of the stored reports fail so.
async fn break_the_reports(db: &tokio_postgres::Client, broken: Broken) {
    db.batch_execute(
        "DROP TRIGGER IF EXISTS refused ON view.report_entry;
         CREATE OR REPLACE FUNCTION public.refused() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
           IF TG_LEVEL = 'STATEMENT' OR to_jsonb(coalesce(OLD, NEW))::text LIKE '%Zzlink%' THEN
             RAISE EXCEPTION 'refused at \"Zzlink\"';
           END IF;
           RETURN coalesce(NEW, OLD);
         END $$",
    )
    .await
    .unwrap();
    let each = match broken {
        Broken::All => "STATEMENT",
        Broken::One => "ROW",
        Broken::Nothing => return,
    };
    db.batch_execute(&format!(
        "CREATE TRIGGER refused BEFORE INSERT OR UPDATE OR DELETE ON view.report_entry
             FOR EACH {each} EXECUTE FUNCTION public.refused()"
    ))
    .await
    .unwrap();
}

/// The titles `Special:WantedPages` gives a reader with no account.
pub(super) async fn wanted(c: &mut Client) -> Vec<String> {
    let r = c
        .api("action=query&list=querypage&qppage=Wantedpages&qplimit=max")
        .await;
    r["query"]["querypage"]["results"]
        .as_array()
        .unwrap_or_else(|| panic!("{r}"))
        .iter()
        .map(|row| row["title"].as_str().unwrap().to_owned())
        .collect()
}

/// 0126 §2 (A75); 03 §6.1; 21 §2.5: what a hiding queued for the stored reports is not
/// given up when it has failed as often as the worker retries. The reports are read live
/// until it is applied and name nothing hidden; the worker goes on trying it, by itself
/// and at growing intervals; and once the cause is gone it is applied and the stored
/// reports are read again. `GET /version` says that it is stalled and, to a holder of
/// `ts-config` alone, why; no discard takes it, which would have the stored reports name
/// what is hidden, and an item that is parked goes beside it.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn what_a_hiding_queued_for_the_reports_is_never_given_up() {
    use super::moves::{moderated, save, text_of_revision};
    use triplespace_api_ingest::worker;
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, mut anon) = moderated("stalledreports").await;
    let db = direct(&database).await;
    let says = "See [[Project:Zzlink]]. [[Category:Zzcat]]";
    let held = save(&mut alice, &token, "Project:Source", says).await;
    save(&mut alice, &token, "Project:Plain", "See [[Project:Open]].").await;
    triplespace_projections::reports::rebuild(app.pool(), TENANT)
        .await
        .unwrap();
    drain(&database).await;
    assert_eq!(wanted(&mut anon).await.len(), 2);

    break_the_reports(&db, Broken::All).await;
    text_of_revision(&mut alice, &token, "hide", held).await;
    let open = "Library Base:Open";
    for _ in 0..9 {
        app.work_once().await.unwrap();
        assert_eq!(wanted(&mut anon).await, [open], "read live");
    }
    let failed = report_work(&db).await;
    assert!(
        failed.iter().any(|(key, _)| key.contains("Zzlink"))
            && failed.iter().any(|(key, _)| key.starts_with("page:"))
            && failed.iter().all(|(_, attempts)| *attempts >= 5),
        "{failed:?}"
    );

    // It is not tried again at once, and the wait doubles to five minutes.
    let stalled = async |attempts: i32| {
        db.execute(
            "UPDATE ops.projection_work SET attempts = $1, failed_at = now()
             WHERE projection = 'report'",
            &[&attempts],
        )
        .await
        .unwrap();
        worker::stalled(&db, 5).await.unwrap()
    };
    let [seventh] = &stalled(7).await[..] else {
        panic!("one queue of one tenant");
    };
    let named = (seventh.consumer.as_str(), seventh.tenant.as_str());
    assert_eq!(named, ("report", TENANT));
    assert!((3..=4).contains(&seventh.next_seconds), "{seventh:?}");
    let last = stalled(30).await;
    assert!((290..=300).contains(&last[0].next_seconds), "{last:?}");
    app.work_once().await.unwrap();
    assert!(report_work(&db).await.iter().all(|(_, n)| *n == 30));

    // `GET /version` says so to everybody, and why to a holder of `ts-config` alone.
    let items = failed.len();
    for (reader, told) in [(&mut anon, false), (&mut alice, true)] {
        let v = reader.rest("GET", "/version", None).await.body;
        let of = |list: &str| -> Value {
            v[list]
                .as_array()
                .unwrap()
                .iter()
                .find(|q| q["consumer"] == "report" && q["tenant"] == TENANT)
                .unwrap_or_else(|| panic!("{v}"))
                .clone()
        };
        let queue = of("queues");
        let counts = [&queue["waiting"], &queue["stalled"], &queue["failed"]];
        assert_eq!(counts, [&json!(items), &json!(items), &json!(0)], "{queue}");
        let row = of("stalled");
        assert_eq!(row["items"], items, "{row}");
        assert_eq!(row["attempts"], 30, "{row}");
        assert!(row["next_seconds"].as_u64().unwrap() <= 300, "{row}");
        assert_eq!(row["error"].is_string(), told, "{row}");
        assert_eq!(v.to_string().contains("Zzlink"), told, "{v}");
    }

    // An operator discards what is parked, and not this.
    db.execute(
        "INSERT INTO ops.projection_work (projection, tenant, partition, \"offset\", key, attempts)
         VALUES ('report', $1, 0, 0, 'title:4:Open', 5)",
        &[&TENANT],
    )
    .await
    .unwrap();
    let which = worker::Which {
        consumer: Some("report".into()),
        ..Default::default()
    };
    let listed = worker::parked(&db, 5, &which, 100).await.unwrap();
    assert_eq!(listed.iter().filter(|p| p.stalled).count(), items);
    assert_eq!(listed.len(), items + 1);
    let discard = || {
        use triplespace_cli::worker::{At, Filter, Named, WorkerCommand, run};
        run(WorkerCommand::Discard(Named {
            at: At {
                database: database.clone(),
            },
            filter: Filter {
                consumer: Some("report".into()),
                tenant: None,
                key: None,
            },
            all: false,
        }))
    };
    let refused = discard().await.unwrap_err().to_string();
    assert!(refused.contains("stalled item(s) kept"), "{refused}");
    assert_eq!(report_work(&db).await.len(), items, "the parked item went");
    assert_eq!(wanted(&mut anon).await, [open], "and none of the others");

    // Each is tried by itself, so those that failed for the company of one are applied.
    let later = "UPDATE ops.projection_work SET failed_at = now() - interval '10 minutes'";
    break_the_reports(&db, Broken::One).await;
    db.execute(later, &[]).await.unwrap();
    app.work_until_idle(1000).await.unwrap();
    let left = report_work(&db).await;
    assert_eq!(left, [("title:4:Zzlink".to_owned(), 31)]);
    assert_eq!(wanted(&mut anon).await, [open], "read live still");

    // The cause gone, the next attempt applies it, and the stored rows are read again.
    break_the_reports(&db, Broken::Nothing).await;
    db.execute(later, &[]).await.unwrap();
    app.work_until_idle(1000).await.unwrap();
    assert_eq!(report_work(&db).await, []);
    assert_eq!(wanted(&mut anon).await, [open]);
    let applied = entries(&db).await;
    triplespace_projections::reports::rebuild(app.pool(), TENANT)
        .await
        .unwrap();
    assert_eq!(applied, entries(&db).await, "as a rebuild makes them");
    discard().await.unwrap();
}

/// 0126 §2 (A75); 21 §2.5: while a hiding's work waits, the readers who ask for a report at
/// once share one computation of it, whichever of its rows each asks for, and each gets
/// its own. One that began before the tenant's L0 epoch moved, as a hiding moves it, is
/// not shared with a reader who asks after.
#[tokio::test(flavor = "multi_thread")]
async fn readers_of_a_live_report_share_its_computation() {
    use super::moves::{moderated, save, text_of_revision};
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, anon) = moderated("sharedreports").await;
    let db = direct(&database).await;
    let text = "[[Project:Once]] and [[Project:Twice]].";
    save(&mut alice, &token, "Project:Open", text).await;
    save(&mut alice, &token, "Project:Other", "[[Project:Twice]].").await;
    let held = save(&mut alice, &token, "Project:Held", "[[Project:Zzlink]].").await;
    triplespace_projections::reports::rebuild(app.pool(), TENANT)
        .await
        .unwrap();
    drain(&database).await;
    text_of_revision(&mut alice, &token, "hide", held).await;

    let ask = |offset: usize| {
        let mut c = Client {
            router: anon.router.clone(),
            cookie: None,
        };
        tokio::spawn(async move {
            let q = "action=query&list=querypage&qppage=Wantedpages&qplimit=1";
            let r = c.api(&format!("{q}&qpoffset={offset}")).await;
            r["query"]["querypage"]["results"][0]["title"].clone()
        })
    };
    // How many computations wait for the links, once as many do as will.
    let computing = async |least: i64| -> i64 {
        let mut n = 0;
        for _ in 0..100 {
            n = db
                .query_one(
                    "SELECT count(*) FROM pg_stat_activity
                     WHERE datname = current_database() AND wait_event_type = 'Lock'",
                    &[],
                )
                .await
                .unwrap()
                .get(0);
            if n >= least {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        n
    };
    let mut other = direct(&database).await;
    let links = other.transaction().await.unwrap();
    links
        .batch_execute("LOCK TABLE view.page_link IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();
    let mut asked: Vec<_> = [0, 1, 0].into_iter().map(ask).collect();
    computing(1).await;
    tokio::time::sleep(std::time::Duration::from_millis(700)).await;
    assert_eq!(computing(1).await, 1, "three readers, one computation");
    db.execute(
        "UPDATE ops.visibility_epoch SET l0_epoch = l0_epoch + 1 WHERE tenant = $1",
        &[&TENANT],
    )
    .await
    .unwrap();
    asked.push(ask(1));
    assert_eq!(computing(2).await, 2, "a reader who asks after a hiding");
    links.commit().await.unwrap();
    let mut told = Vec::new();
    for a in asked {
        told.push(a.await.unwrap());
    }
    let title = |s: &str| json!(format!("Library Base:{s}"));
    let (twice, once) = (title("Twice"), title("Once"));
    assert_eq!(told, [twice.clone(), once.clone(), twice, once]);
}

/// Whether one of the `titles` a report gives is `Project:{name}`.
fn names(titles: &[String], name: &str) -> bool {
    titles.iter().any(|t| t == &format!("Library Base:{name}"))
}

/// 0126 §2 (A80); 03 §9.10; 21 §2.5: a stored entry whose title no public page bears or
/// links is not shown, whatever became of the work that was to take the entry out. A page
/// links a title and an edit takes the link out, and that edit's work is given up on with
/// the batch it was in. The page is then deleted, and what the deletion queued is applied:
/// it reads the page's links as they stand, which no longer name the title. No operator's
/// act on what was given up brings the title back.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn a_stored_report_names_nothing_that_only_a_hidden_page_named() {
    use super::moves::{moderated, save};
    use triplespace_cli::worker::{At, Filter, Named, WorkerCommand, run};
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, mut anon) = moderated("parkedreports").await;
    let db = direct(&database).await;
    for (title, text) in [
        (
            "Project:Early",
            "See [[Project:Zzearly]]. [[Category:Zzcat]]",
        ),
        ("Project:Late", "See [[Project:Zzlate]]."),
        ("Project:Plain", "See [[Project:Open]]."),
    ] {
        save(&mut alice, &token, title, text).await;
    }
    triplespace_projections::reports::rebuild(app.pool(), TENANT)
        .await
        .unwrap();
    drain(&database).await;
    let delete = async |c: &mut Client, title: &str| {
        let form = format!("action=delete&title={title}&token={}", enc(&token));
        let r = c.api_post(&form).await;
        assert!(r.get("error").is_none(), "{r}");
    };
    let work = async || {
        for _ in 0..12 {
            db.execute(
                "UPDATE ops.projection_work SET failed_at = now() - interval '10 minutes'
                 WHERE restricts AND failed_at IS NOT NULL",
                &[],
            )
            .await
            .unwrap();
            app.work_once().await.unwrap();
        }
    };

    // One title of the batch cannot be written, so the whole batch is given up on.
    break_the_reports(&db, Broken::One).await;
    save(&mut alice, &token, "Project:Bad", "[[Project:Zzlink]]").await;
    save(&mut alice, &token, "Project:Early", "Clean.").await;
    work().await;
    let parked = report_work(&db).await;
    assert!(
        parked
            .iter()
            .any(|(key, n)| key == "title:4:Zzearly" && *n == 5),
        "{parked:?}"
    );
    // An edit's work that no hiding made wait is applied late, or not at all.
    assert!(names(&wanted(&mut anon).await, "Open"));

    // The deletion comes once the edit's work is given up on, and in one batch with it.
    delete(&mut alice, "Project:Early").await;
    save(
        &mut alice,
        &token,
        "Project:Bad",
        "[[Project:Zzlink]] again",
    )
    .await;
    save(&mut alice, &token, "Project:Late", "Clean.").await;
    delete(&mut alice, "Project:Late").await;
    work().await;
    let left = report_work(&db).await;
    for key in ["title:4:Zzearly", "title:4:Zzlate", "category:Zzcat"] {
        assert!(left.iter().any(|(k, _)| k == key), "{key}: {left:?}");
    }
    assert!(
        !left.iter().any(|(k, _)| k.starts_with("page:")),
        "what the deletions queued is applied: {left:?}"
    );
    let stored = entries(&db).await.join("\n");
    assert!(stored.contains("Zzearly") && stored.contains("Zzlate"));
    let held = async |c: &mut Client, when: &str| {
        for report in ["Wantedpages", "Wantedcategories", "Mostlinkedcategories"] {
            let q = format!("action=query&list=querypage&qppage={report}&qplimit=max");
            let r = c.api(&q).await.to_string();
            for name in ["Zzearly", "Zzlate", "Zzcat"] {
                assert!(!r.contains(name), "{when}: {r}");
            }
        }
        assert!(names(&wanted(c).await, "Open"), "{when}: the rest stands");
    };
    held(&mut anon, "given up on").await;
    held(&mut alice, "given up on").await;
    run(WorkerCommand::Discard(Named {
        at: At {
            database: database.clone(),
        },
        filter: Filter {
            consumer: Some("report".into()),
            tenant: None,
            key: None,
        },
        all: false,
    }))
    .await
    .unwrap();
    assert_eq!(report_work(&db).await, []);
    held(&mut anon, "discarded").await;

    // A public page that names the title shows it, with no work applied.
    db.execute(
        "INSERT INTO view.page_link (tenant, from_page, target_kind, target_id)
         SELECT tenant, page_id, 6, '4:Zzlate' FROM view.page
         WHERE tenant = $1 AND title = 'Plain'",
        &[&TENANT],
    )
    .await
    .unwrap();
    let now = wanted(&mut anon).await;
    assert!(names(&now, "Zzlate") && !names(&now, "Zzearly"), "{now:?}");
}

/// 0126 §2 (A80); 03 §9.10: an older text that is hidden, of a page or of a post, named a
/// title that the edit after it took out. The hiding changes nothing the page shows and
/// queues no work, and the edit's still waits for the worker: the reports name the title no
/// more from the edit on.
#[tokio::test(flavor = "multi_thread")]
async fn an_older_text_hidden_leaves_no_title_in_the_reports() {
    use super::erasure::a_thread;
    use super::hidden_posts::rewrite;
    use super::moves::{moderated, save, text_of_revision};
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, mut anon) = moderated("olderreports").await;
    let db = direct(&database).await;
    let older = save(&mut alice, &token, "Project:Third", "[[Project:Zzthird]]").await;
    let (thread, [_, libel, _], _) = a_thread(&mut alice, &token).await;
    triplespace_projections::reports::rebuild(app.pool(), TENANT)
        .await
        .unwrap();
    drain(&database).await;
    let before = wanted(&mut anon).await;
    assert!(names(&before, "Zzthird") && names(&before, "Libelled"));

    save(&mut alice, &token, "Project:Third", "Clean.").await;
    rewrite(&mut alice, &token, thread, libel, "Clean.").await;
    for revid in [older, libel] {
        text_of_revision(&mut alice, &token, "hide", revid).await;
    }
    let waits: i64 = db
        .query_one(
            "SELECT count(*) FROM ops.projection_work
             WHERE projection = 'report' AND tenant = $1 AND NOT restricts
               AND key IN ('title:4:Zzthird', 'title:4:Libelled')",
            &[&TENANT],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(waits, 2, "the edits' work waits");
    assert_eq!(wanted(&mut anon).await, ["Library Base:Target"]);
    drain(&database).await;
    assert_eq!(wanted(&mut anon).await, ["Library Base:Target"]);
}

/// 0126 §2 (A80); 0047 §4.3: the first reader of a report has a tenant's reports built, and
/// a deletion or an erasure that began before and commits after leaves nothing in them. It
/// found the reports off, and the build read what it had not yet taken.
#[tokio::test(flavor = "multi_thread")]
async fn a_first_build_keeps_nothing_of_what_goes_meanwhile() {
    use super::erasure::a_thread;
    use super::moves::{moderated, save};
    use super::waits::{again, erased, waiting, waits};
    type Act = std::pin::Pin<Box<dyn Future<Output = ()> + Send>>;
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, _app, mut alice, token, mut anon) = moderated("firstbuild").await;
    let db = direct(&database).await;
    let (_, [_, libel, _], _) = a_thread(&mut alice, &token).await;
    let libel = record_of(&mut alice, libel).await;
    for (title, text) in [
        ("Project:Gone", "[[Project:Zzgone]]"),
        ("Project:Plain", "[[Project:Open]]"),
    ] {
        save(&mut alice, &token, title, text).await;
    }
    drain(&database).await;
    let mut deleting = again(&alice);
    let form = format!("action=delete&title=Project:Gone&token={}", enc(&token));
    let acts: [(&str, &str, Act); 2] = [
        (
            "a deletion",
            "Zzgone",
            Box::pin(async move {
                let r = deleting.api_post(&form).await;
                assert!(r.get("error").is_none(), "{r}");
            }),
        ),
        (
            "an erasure",
            "Libelled",
            Box::pin(erased(again(&alice), libel, token.clone())),
        ),
    ];
    for (what, name, act) in acts {
        // The reports are off, as before their first reader.
        db.batch_execute(
            "DELETE FROM view.report_entry; DELETE FROM view.report_state;
             DELETE FROM ops.projection_work",
        )
        .await
        .unwrap();
        // Stopped at the end of its unit of work, where it queues its purges.
        let mut other = direct(&database).await;
        let held = other.transaction().await.unwrap();
        held.batch_execute("LOCK TABLE ops.purge IN SHARE MODE")
            .await
            .unwrap();
        let act = tokio::spawn(act);
        waiting(&db, 1).await;
        // The first reader is answered, or waits for the act to end.
        let mut first = again(&anon);
        let first = tokio::spawn(async move { wanted(&mut first).await });
        for _ in 0..200 {
            if first.is_finished() || waits(&db).await == 2 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        held.commit().await.unwrap();
        act.await.unwrap();
        assert!(names(&first.await.unwrap(), "Open"), "{what}: the first");
        assert!(!names(&wanted(&mut anon).await, name), "{what}: answered");
        drain(&database).await;
        assert_eq!(report_work(&db).await, []);
        let kept = entries(&db).await;
        assert!(!kept.join("\n").contains(name), "{what}: {kept:?}");
        assert!(names(&wanted(&mut anon).await, "Open"), "{what}");
    }
}

/// 0047 §4.3 (A51): a first build that fails is built by the worker, and until it is, the
/// reports are computed as they are read. The first reader turned them on before the build,
/// so nobody built them again and every later reader was told that nothing is listed.
#[tokio::test(flavor = "multi_thread")]
async fn a_first_build_that_fails_is_made_again() {
    use super::moves::{moderated, save};
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, _app, mut alice, token, mut anon) = moderated("failedbuild").await;
    let db = direct(&database).await;
    save(&mut alice, &token, "Project:Plain", "[[Project:Open]]").await;
    drain(&database).await;
    db.batch_execute(
        "DELETE FROM view.report_entry; DELETE FROM view.report_state;
         DELETE FROM ops.projection_work;
         CREATE FUNCTION public.no_entry() RETURNS trigger LANGUAGE plpgsql
           AS $$ BEGIN RAISE EXCEPTION 'no room'; END $$;
         CREATE TRIGGER no_entry BEFORE INSERT ON view.report_entry
           FOR EACH ROW EXECUTE FUNCTION public.no_entry()",
    )
    .await
    .unwrap();
    let first = anon
        .api("action=query&list=querypage&qppage=WantedPages")
        .await;
    assert!(first.get("error").is_some(), "the build fails: {first}");
    assert!(names(&wanted(&mut anon).await, "Open"), "computed as read");
    assert_eq!(entries(&db).await, Vec::<String>::new());
    db.batch_execute("DROP TRIGGER no_entry ON view.report_entry")
        .await
        .unwrap();
    drain(&database).await;
    assert_eq!(report_work(&db).await, []);
    assert!(entries(&db).await.join("\n").contains("Open"), "stored");
    assert!(names(&wanted(&mut anon).await, "Open"), "read from there");
}
