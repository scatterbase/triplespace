//! Several server processes over one job queue (0104 §4, A7, A8, A14; 16 §2.2): two
//! `triplespace-server` processes, each with one runner, share `ops.job_queue` as
//! claimers and nothing more. Every job is run once, by one of them; a partition has
//! one running job at a time while the two run jobs of different partitions at once;
//! and a run whose process was killed is found by another process's claim, marked
//! `job/interrupt` and run again under a new ID. Needs `TRIPLESPACE_TEST_DATABASE_URL`;
//! vacuous without it.
//!
//! 0104 §4

use std::collections::BTreeSet;
use std::io::{BufRead as _, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio_postgres::{Config, NoTls};
use triplespace_api_ingest::import::ImportRequest;
use triplespace_api_ingest::jobs;
use triplespace_cli::{instance, tenant};

const DB: &str = "tstwoprocs_test";
const TENANTS: [(&str, &str); 2] = [("wiki", "wiki.example"), ("other", "other.example")];
const AUTH: &str = "auth.example";
/// Imports queued for each tenant while both processes run.
const PER_TENANT: usize = 4;
/// Pages in the import a process is killed in the middle of.
const LONG_PAGES: usize = 3000;

fn admin_config() -> Option<Config> {
    let url = std::env::var("TRIPLESPACE_TEST_DATABASE_URL").ok()?;
    url.parse().ok()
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

async fn query(database: &str, sql: &str) -> Vec<tokio_postgres::Row> {
    let client = triplespace_cli::common::connect(database).await.unwrap();
    client.query(sql, &[]).await.unwrap()
}

/// An instance with two tenants, so that the queue has two partitions.
async fn setup(name: &str) -> Option<(String, PathBuf)> {
    admin_config()?;
    let database = fresh_database(name).await;
    let dir = std::env::temp_dir().join(format!("{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let pw = dir.join("owner.pw");
    std::fs::write(&pw, "owner-secret-1234\n").unwrap();
    let key_file = dir.join("triplespace.key");
    instance::run(instance::Create {
        database: database.clone(),
        key_file: key_file.clone(),
        tenant: TENANTS[0].0.into(),
        base: format!("https://{}", TENANTS[0].1),
        name: None,
        farm_slug: "testfarm".into(),
        tenancy: "isolated".into(),
        farm_base: None,
        providers: vec![],
        adopt: None,
        owner: None,
        owner_name: "Owner".into(),
        owner_password_file: Some(pw),
    })
    .await
    .expect("instance create");
    tenant::run(tenant::TenantCommand::Create(tenant::Create {
        database: database.clone(),
        key_file: key_file.clone(),
        tenant: TENANTS[1].0.into(),
        base: format!("https://{}", TENANTS[1].1),
        name: None,
        adopt: None,
        owner: None,
        owner_name: "Owner".into(),
        owner_password_file: None,
        operator: None,
        auth_base: Some(format!("https://{AUTH}")),
        owner_login_of: None,
        new_use: false,
    }))
    .await
    .expect("tenant create");
    Some((database, key_file))
}

/// A MediaWiki export of `pages` pages, one revision each.
fn export_xml(prefix: &str, pages: usize) -> Vec<u8> {
    use std::fmt::Write as _;
    let mut xml = String::from(
        "<mediawiki xmlns=\"http://www.mediawiki.org/xml/export-0.11/\" version=\"0.11\" xml:lang=\"en\">\n\
         <siteinfo><sitename>Source</sitename><dbname>source</dbname>\
         <base>https://source.example/wiki/Main_Page</base><generator>MediaWiki 1.43.0</generator>\
         <case>first-letter</case><namespaces>\
         <namespace key=\"0\" case=\"first-letter\" />\
         <namespace key=\"4\" case=\"first-letter\">Project</namespace>\
         </namespaces></siteinfo>\n",
    );
    for n in 1..=pages {
        writeln!(
            xml,
            "<page><title>Project:{prefix} {n}</title><ns>4</ns><id>{n}</id>\
             <revision><id>{rev}</id><timestamp>2024-01-01T00:00:00Z</timestamp>\
             <contributor><username>Writer</username><id>2</id></contributor>\
             <comment>made</comment><model>wikitext</model><format>text/x-wiki</format>\
             <text bytes=\"12\" xml:space=\"preserve\">Page {n} text</text></revision></page>",
            rev = 10_000 + n,
        )
        .unwrap();
    }
    xml.push_str("</mediawiki>\n");
    xml.into_bytes()
}

/// An import job of `pages` pages for `tenant`.
fn import(tenant: &str, actor: &str, prefix: &str, pages: usize) -> jobs::Submission {
    let request = ImportRequest {
        source: "upload".into(),
        version: None,
        prefix: "source".into(),
        issuer: None,
        summary: Some("two processes".into()),
        tags: Vec::new(),
        skip_talk: true,
        wiki: triplespace_api_ingest::talk_import::WikiNames::default(),
    };
    jobs::Submission {
        tenant: tenant.into(),
        kind: jobs::Kind::Import,
        params: serde_json::to_value(&request).unwrap(),
        payload: Some(export_xml(prefix, pages)),
        actor: actor.into(),
        authority: triplespace_api_ingest::authority::Authority::operators(),
    }
}

/// A running `triplespace-server` with one job runner, killed when dropped.
struct Server {
    child: Child,
    /// What it has written to standard error.
    lines: Arc<Mutex<Vec<String>>>,
    port: u16,
}

impl Server {
    fn start(database: &str, key_file: &Path, dir: &Path) -> Self {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let mut child = Command::new(env!("CARGO_BIN_EXE_triplespace-server"))
            .args(["--database", database])
            .arg("--key-file")
            .arg(key_file)
            .args(["--listen", &format!("127.0.0.1:{port}")])
            .args(["--auth-base", &format!("https://{AUTH}")])
            .args(["--workers", "0", "--job-runners", "1", "--pool", "4"])
            .arg("--dumps-dir")
            .arg(dir.join("dumps"))
            .arg("--blob-dir")
            .arg(dir.join("blobs"))
            .arg("--mail-log-dir")
            .arg(dir.join("mail"))
            .env_remove("TRIPLESPACE_ENV_FILE")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("the server starts");
        let lines = Arc::new(Mutex::new(Vec::new()));
        let stderr = child.stderr.take().unwrap();
        let sink = lines.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                sink.lock().unwrap().push(line);
            }
        });
        let server = Self { child, lines, port };
        server.wait_for("the server listens", |l| {
            l.contains(&format!("127.0.0.1:{port}"))
        });
        server
    }

    fn lines(&self) -> Vec<String> {
        self.lines.lock().unwrap().clone()
    }

    fn wait_for(&self, what: &str, found: impl Fn(&str) -> bool) {
        let until = Instant::now() + Duration::from_mins(1);
        while !self.lines().iter().any(|l| found(l)) {
            assert!(
                Instant::now() < until,
                "{what}: not within a minute: {:#?}",
                self.lines()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The jobs its runner says it finished.
    fn finished(&self) -> BTreeSet<u64> {
        self.lines()
            .iter()
            .filter(|l| l.ends_with("finished"))
            .filter_map(|l| l.split_once(": job ")?.1.split(' ').next()?.parse().ok())
            .collect()
    }

    /// The status line and the headers `path` is answered with, asked of the first tenant.
    async fn get(&self, path: &str) -> String {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let mut to = tokio::net::TcpStream::connect(("127.0.0.1", self.port))
            .await
            .unwrap();
        let host = TENANTS[0].1;
        to.write_all(
            format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n").as_bytes(),
        )
        .await
        .unwrap();
        let mut answer = Vec::new();
        to.read_to_end(&mut answer).await.unwrap();
        let answer = String::from_utf8_lossy(&answer).to_lowercase();
        answer.split("\r\n\r\n").next().unwrap().to_string()
    }

    /// How often it has said something with `part` in it.
    fn said(&self, part: &str) -> usize {
        self.lines().iter().filter(|l| l.contains(part)).count()
    }

    /// Ends the process with `signal` and waits for it.
    fn end(mut self, signal: &str) {
        let _ = Command::new("kill")
            .args([signal, &self.child.id().to_string()])
            .status();
        let _ = self.child.wait();
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Waits until `sql` answers a row, at most `secs` seconds.
async fn until(database: &str, what: &str, secs: u64, sql: &str) {
    let end = Instant::now() + Duration::from_secs(secs);
    while query(database, sql).await.is_empty() {
        assert!(Instant::now() < end, "{what}: not within {secs} s");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

// 0104 §4 (A7, A8, A14); 16 §2.2: processes share the queue as claimers.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn two_processes_share_the_queue() {
    let Some((database, key_file)) = setup(DB).await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let dir = key_file.parent().unwrap().to_path_buf();
    let farm = triplespace_cli::common::farm_at(&database).await.unwrap();
    let (store, _pipeline) = triplespace_cli::common::store(&database, &farm).unwrap();
    let mut owners = Vec::new();
    for (tenant, _) in TENANTS {
        let rows = query(
            &database,
            &format!(
                "SELECT actor_key FROM view.actor WHERE tenant = '{tenant}' AND name = 'Owner'"
            ),
        )
        .await;
        owners.push(rows[0].get::<_, String>(0));
    }

    // Two processes, each with one runner; then the jobs, a queue of them per tenant.
    let a = Server::start(&database, &key_file, &dir);
    let b = Server::start(&database, &key_file, &dir);
    let mut submitted = BTreeSet::new();
    for round in 0..PER_TENANT {
        for (n, (tenant, _)) in TENANTS.iter().enumerate() {
            let job = import(tenant, &owners[n], &format!("Round {round}"), 400);
            submitted.insert(jobs::submit(&store, &job).await.unwrap());
        }
    }
    // Watched while it empties: the rows claimed at each moment, by partition.
    let watcher = triplespace_cli::common::connect(&database).await.unwrap();
    let (mut most_in_one, mut most_at_once) = (0_i64, 0_usize);
    let end = Instant::now() + Duration::from_mins(5);
    loop {
        let claimed = watcher
            .query(
                "SELECT count(*) FILTER (WHERE claimed_at IS NOT NULL), count(*)
                   FROM ops.job_queue GROUP BY partition",
                &[],
            )
            .await
            .unwrap();
        if claimed.is_empty() {
            break;
        }
        let running: Vec<i64> = claimed.iter().map(|r| r.get(0)).collect();
        most_in_one = most_in_one.max(running.iter().copied().max().unwrap_or(0));
        most_at_once = most_at_once.max(running.iter().filter(|n| **n > 0).count());
        assert!(
            Instant::now() < end,
            "the queue did not empty in five minutes"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // One running job per partition, and the two processes at work at once, each in a
    // partition of its own.
    assert_eq!(
        most_in_one, 1,
        "two jobs of one partition were claimed at once"
    );
    assert_eq!(most_at_once, 2, "the two processes never ran jobs at once");

    // Every job ran once and finished: no job beside those submitted, none interrupted.
    let rows = query(
        &database,
        "SELECT tenant, job_id, status FROM view.job
          WHERE mode = 'import' ORDER BY tenant, job_id",
    )
    .await;
    let ran: BTreeSet<u64> = rows
        .iter()
        .map(|r| u64::try_from(r.get::<_, i64>(1)).unwrap())
        .collect();
    assert_eq!(ran, submitted, "the jobs that ran are the jobs submitted");
    assert_eq!(rows.len(), submitted.len(), "each under one job");
    for r in &rows {
        assert_eq!(
            r.get::<_, String>(2),
            "finished",
            "job {}",
            r.get::<_, i64>(1)
        );
    }
    for (tenant, _) in TENANTS {
        let pages: i64 = query(
            &database,
            &format!(
                "SELECT count(*) FROM view.page WHERE tenant = '{tenant}' AND title LIKE 'Round %'"
            ),
        )
        .await[0]
            .get(0);
        assert_eq!(pages, i64::try_from(PER_TENANT * 400).unwrap(), "{tenant}");
    }
    // One of the two ran each, and each of the two ran some: with one runner each and
    // two partitions, the second process takes the partition the first is not in.
    let (by_a, by_b) = (a.finished(), b.finished());
    assert!(by_a.is_disjoint(&by_b), "{by_a:?} and {by_b:?}");
    let both: BTreeSet<u64> = by_a.union(&by_b).copied().collect();
    assert_eq!(both, submitted);
    assert!(
        !by_a.is_empty() && !by_b.is_empty(),
        "{by_a:?} and {by_b:?}"
    );

    // A process dies in the middle of a job. The other is stopped first, so that the
    // one killed is the one that holds the claim.
    b.end("-TERM");
    let long = jobs::submit(
        &store,
        &import(TENANTS[0].0, &owners[0], "Long", LONG_PAGES),
    )
    .await
    .unwrap();
    until(
        &database,
        "the long job is under way",
        120,
        &format!(
            "SELECT 1 FROM ops.job_queue q WHERE q.job_id = {long} AND q.claimed_at IS NOT NULL
                AND (SELECT count(*) FROM view.page WHERE tenant = 'wiki' AND title LIKE 'Long %') > 0"
        ),
    )
    .await;
    a.end("-KILL");
    let left: i64 = query(
        &database,
        "SELECT count(*) FROM view.page WHERE tenant = 'wiki' AND title LIKE 'Long %'",
    )
    .await[0]
        .get(0);
    assert!(
        left < i64::try_from(LONG_PAGES).unwrap(),
        "the process was killed after its job's last page; make the job longer"
    );
    assert_eq!(
        query(
            &database,
            &format!("SELECT status FROM view.job WHERE job_id = {long}")
        )
        .await[0]
            .get::<_, String>(0),
        "running"
    );
    // Its heartbeat goes stale, which takes two minutes; the test does not wait them.
    query(
        &database,
        &format!(
            "UPDATE ops.job_queue SET heartbeat = now() - interval '10 minutes' WHERE job_id = {long}"
        ),
    )
    .await;

    // Another process finds the dead run, marks it interrupted and runs the job again
    // under a new ID, to its end.
    let c = Server::start(&database, &key_file, &dir);
    until(
        &database,
        "the queue empties again",
        300,
        "SELECT 1 WHERE NOT EXISTS (SELECT 1 FROM ops.job_queue)",
    )
    .await;
    assert_eq!(
        query(
            &database,
            &format!("SELECT status FROM view.job WHERE job_id = {long}")
        )
        .await[0]
            .get::<_, String>(0),
        "interrupted"
    );
    let again = query(
        &database,
        &format!("SELECT job_id, status FROM view.job WHERE mode = 'import' AND job_id > {long}"),
    )
    .await;
    assert_eq!(again.len(), 1, "one run in place of the dead one");
    assert_eq!(again[0].get::<_, String>(1), "finished");
    let rerun = u64::try_from(again[0].get::<_, i64>(0)).unwrap();
    assert_eq!(c.finished(), BTreeSet::from([rerun]));
    let pages: i64 = query(
        &database,
        "SELECT count(*) FROM view.page WHERE tenant = 'wiki' AND title LIKE 'Long %'",
    )
    .await[0]
        .get(0);
    assert_eq!(pages, i64::try_from(LONG_PAGES).unwrap());
    drop(c);
    let _ = std::fs::remove_dir_all(&dir);
}

// 03 §6.1; 0013 A133: a server started beside the views a rebuild left unfinished, which hold
// not even the instance's farm, serves its 503 and does nothing in the background until a
// rebuild has made them; one that is running when a rebuild begins stops what it does.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_waits_for_the_rebuild_that_has_not_finished() {
    use triplespace_cli::status;
    let Some((database, key_file)) = setup("tsrebuildwait_test").await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let dir = key_file.parent().unwrap().to_path_buf();
    let farm = triplespace_cli::common::farm_at(&database).await.unwrap();
    let (store, _pipeline) = triplespace_cli::common::store(&database, &farm).unwrap();
    let owner: String = query(
        &database,
        "SELECT actor_key FROM view.actor WHERE tenant = 'wiki' AND name = 'Owner'",
    )
    .await[0]
        .get(0);
    let job = jobs::submit(&store, &import(TENANTS[0].0, &owner, "Waits", 3))
        .await
        .unwrap();
    let db = triplespace_cli::common::connect(&database).await.unwrap();
    db.batch_execute(
        "ALTER TABLE view.registry ADD CONSTRAINT stops CHECK (kind <> 'farm') NOT VALID",
    )
    .await
    .unwrap();
    let rebuild = async || {
        status::rebuild(status::Rebuild {
            database: database.clone(),
            accept_lost: false,
            wait_for_reads: 0,
        })
        .await
    };
    rebuild().await.expect_err("the replay stops");

    let (waits, runs) = ("background work: waits", "the views are whole again");
    let server = Server::start(&database, &key_file, &dir);
    server.wait_for("it says that it waits", |l| {
        l.contains(waits) && l.contains("triplespace rebuild")
    });
    let page = server.get("/wiki/Main_Page").await;
    assert!(page.starts_with("http/1.1 503"), "{page}");
    assert!(page.contains("retry-after: "), "{page}");
    let live = server.get("/healthz").await;
    assert!(live.starts_with("http/1.1 200"), "{live}");
    // Longer than its runner waits between two looks at the queue.
    tokio::time::sleep(Duration::from_secs(3)).await;
    let claimed = db
        .query(
            "SELECT 1 FROM ops.job_queue WHERE claimed_at IS NOT NULL",
            &[],
        )
        .await
        .unwrap();
    assert!(claimed.is_empty(), "a job was begun: {:#?}", server.lines());
    assert_eq!(server.said(waits), 1, "once: {:#?}", server.lines());

    db.batch_execute("ALTER TABLE view.registry DROP CONSTRAINT stops")
        .await
        .unwrap();
    rebuild().await.expect("the cause, fixed");
    server.wait_for("it goes on", |l| l.contains(runs));
    server.wait_for("the job runs", |l| {
        l.contains(&format!(": job {job} ")) && l.ends_with("finished")
    });
    let page = server.get("/wiki/Main_Page").await;
    assert!(!page.starts_with("http/1.1 503"), "{page}");

    // The mark of another, set while the server runs.
    let end = Instant::now() + Duration::from_secs(30);
    let backend = store
        .backend()
        .clone()
        .waits_for_reads(std::time::Duration::ZERO);
    let cx = scatter_projection::Backend::begin_rebuild(&backend)
        .await
        .unwrap();
    scatter_projection::Backend::commit(&backend, cx)
        .await
        .unwrap();
    while server.said(waits) < 2 {
        assert!(Instant::now() < end, "{:#?}", server.lines());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let page = server.get("/wiki/Main_Page").await;
    assert!(page.starts_with("http/1.1 503"), "{page}");
    assert_eq!(backend.rebuilt(&[]).await.unwrap(), []);
    while server.said(runs) < 2 {
        assert!(Instant::now() < end, "{:#?}", server.lines());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let _ = std::fs::remove_dir_all(&dir);
}
