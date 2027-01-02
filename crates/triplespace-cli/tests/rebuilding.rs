//! What runs until it is stopped, beside a rebuild (03 §6.1; 0013 A134): `triplespace
//! provision`, `triplespace worker run` and `triplespace follow` say once that they wait, wait
//! and go on, started under the mark or running when it is set, and end where they were asked
//! for one pass; and a script is told in a line whether the views are whole. Needs
//! `TRIPLESPACE_TEST_DATABASE_URL`; vacuous without it.

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio_postgres::{Client, Config, NoTls};
use triplespace_cli::instance;

const DB: &str = "tsclirebuilding_test";

fn admin_config() -> Option<Config> {
    let url = std::env::var("TRIPLESPACE_TEST_DATABASE_URL").ok()?;
    Some(url.parse().expect("TRIPLESPACE_TEST_DATABASE_URL parses"))
}

async fn connected(config: &Config) -> Client {
    let (client, connection) = config.connect(NoTls).await.expect("connect");
    tokio::spawn(async move {
        let _ = connection.await;
    });
    client
}

/// An instance of its own, with its key.
async fn setup(name: &str) -> (String, PathBuf) {
    let db = triplespace_db::scratch::name(&format!("{DB}_{name}"));
    let admin = connected(&admin_config().unwrap()).await;
    let _ = admin
        .batch_execute(&format!("DROP DATABASE IF EXISTS {db} WITH (FORCE)"))
        .await;
    admin
        .batch_execute(&format!("CREATE DATABASE {db}"))
        .await
        .expect("create database");
    triplespace_db::scratch::drop_at_thread_end(&db);
    let url = std::env::var("TRIPLESPACE_TEST_DATABASE_URL").unwrap();
    let database = url
        .rsplit_once('/')
        .map(|(head, _)| format!("{head}/{db}"))
        .unwrap();
    let dir = std::env::temp_dir().join(format!("{DB}-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let key_file = dir.join("triplespace.key");
    instance::run(instance::Create {
        database: database.clone(),
        key_file: key_file.clone(),
        tenant: "wiki".into(),
        base: "https://wiki.example".into(),
        name: None,
        farm_slug: "testfarm".into(),
        tenancy: "isolated".into(),
        farm_base: None,
        providers: vec!["wikidata".into()],
        adopt: None,
        owner: None,
        owner_name: "Owner".into(),
        owner_password_file: None,
    })
    .await
    .expect("instance create");
    (database, key_file)
}

/// A running `triplespace`, killed when dropped.
struct Running {
    child: Child,
    lines: Arc<Mutex<Vec<String>>>,
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn command(args: &[&str], database: &str, key_file: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_triplespace"));
    c.args(args)
        .env("TRIPLESPACE_DATABASE_URL", database)
        .env("TRIPLESPACE_KEY_FILE", key_file)
        .env_remove("TRIPLESPACE_ENV_FILE")
        .current_dir(key_file.parent().unwrap())
        .stdin(Stdio::null());
    c
}

impl Running {
    fn start(args: &[&str], database: &str, key_file: &Path) -> Self {
        let mut child = command(args, database, key_file)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("it starts");
        let lines = Arc::new(Mutex::new(Vec::new()));
        let (stderr, sink) = (child.stderr.take().unwrap(), lines.clone());
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                sink.lock().unwrap().push(line);
            }
        });
        Self { child, lines }
    }

    fn lines(&self) -> Vec<String> {
        self.lines.lock().unwrap().clone()
    }

    fn said(&self, part: &str) -> usize {
        self.lines().iter().filter(|l| l.contains(part)).count()
    }

    /// Waits until it has said something with `part` in it `n` times, and still runs.
    fn until_said(&mut self, part: &str, n: usize) {
        let end = Instant::now() + Duration::from_mins(1);
        while self.said(part) < n {
            assert!(
                self.child.try_wait().unwrap().is_none(),
                "it ended: {:#?}",
                self.lines()
            );
            assert!(Instant::now() < end, "`{part}`: {:#?}", self.lines());
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

async fn mark(db: &Client) {
    db.batch_execute("INSERT INTO ops.rebuild DEFAULT VALUES")
        .await
        .unwrap();
}

async fn unmark(db: &Client) {
    db.batch_execute("DELETE FROM ops.rebuild").await.unwrap();
}

/// Before, each of them ended with the first thing it was refused, and a service manager
/// that starts what ended again gave it up after a few times.
#[tokio::test(flavor = "multi_thread")]
async fn what_runs_until_it_is_stopped_waits_for_a_rebuild() {
    if admin_config().is_none() {
        eprintln!("skipping: TRIPLESPACE_TEST_DATABASE_URL is not set");
        return;
    }
    let (database, key_file) = setup("waits").await;
    let db = triplespace_cli::common::connect(&database).await.unwrap();
    // Nothing answers there, so that a follower that goes on says so.
    let api = "http://127.0.0.1:9/w/api.php";
    for (args, once) in [
        (vec!["provision"], vec!["--once"]),
        (
            vec!["worker", "run", "--workers", "1", "--idle-ms", "50"],
            vec!["--until-idle"],
        ),
        (
            vec![
                "follow",
                "--provider",
                "wikidata",
                "--anonymous",
                "--api",
                api,
            ],
            vec!["--once"],
        ),
    ] {
        mark(&db).await;
        let mut running = Running::start(&args, &database, &key_file);
        running.until_said("triplespace rebuild", 1);
        // Asked more than once by now, and said once.
        std::thread::sleep(Duration::from_millis(2500));
        assert_eq!(running.said("waits"), 1, "{:#?}", running.lines());

        let asked = [args.as_slice(), once.as_slice()].concat();
        let o = command(&asked, &database, &key_file).output().unwrap();
        let said = String::from_utf8_lossy(&o.stderr);
        assert!(!o.status.success(), "{asked:?}: {said}");
        assert!(said.contains("triplespace rebuild"), "{asked:?}: {said}");

        unmark(&db).await;
        running.until_said("whole again", 1);
        if args[0] == "follow" {
            // It has gone on to ask the wiki, and ended because nothing answers.
            let end = Instant::now() + Duration::from_mins(1);
            while running.child.try_wait().unwrap().is_none() {
                assert!(Instant::now() < end, "{:#?}", running.lines());
                std::thread::sleep(Duration::from_millis(20));
            }
            continue;
        }
        // One that begins while it runs.
        if args[0] == "provision" {
            running.until_said("listening on", 1);
        }
        mark(&db).await;
        db.batch_execute("NOTIFY ts_tenant_request").await.unwrap();
        running.until_said("waits", 2);
        unmark(&db).await;
        running.until_said("whole again", 2);
    }
    let _ = std::fs::remove_dir_all(key_file.parent().unwrap());
}

/// What the update script goes by (`docs/guides/updating-automatically.md`): the first word
/// of the one line `triplespace status --views` prints.
#[tokio::test(flavor = "multi_thread")]
async fn a_script_is_told_whether_the_views_are_whole() {
    if admin_config().is_none() {
        eprintln!("skipping: TRIPLESPACE_TEST_DATABASE_URL is not set");
        return;
    }
    let (database, key_file) = setup("views").await;
    let mut db = triplespace_cli::common::connect(&database).await.unwrap();
    let asked = || {
        let o = command(&["status", "--views"], &database, &key_file)
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        let said = String::from_utf8(o.stdout).unwrap();
        assert_eq!(said.lines().count(), 1, "{said}");
        said
    };
    assert_eq!(asked(), "whole\n");
    mark(&db).await;
    let said = asked();
    assert!(
        said.starts_with("rebuilding since ") && said.contains("triplespace rebuild"),
        "{said}"
    );
    db.batch_execute("UPDATE ops.rebuild SET restore = true")
        .await
        .unwrap();
    let said = asked();
    assert!(
        said.starts_with("restoring since ") && said.contains("triplespace restore"),
        "{said}"
    );
    unmark(&db).await;
    // One that waits to empty them.
    let tx = db.transaction().await.unwrap();
    tx.execute(
        "SELECT pg_advisory_xact_lock($1)",
        &[&triplespace_db::rebuild::LOCK],
    )
    .await
    .unwrap();
    assert!(asked().starts_with("rebuilding: "));
    tx.rollback().await.unwrap();
    assert_eq!(asked(), "whole\n");
    let _ = std::fs::remove_dir_all(key_file.parent().unwrap());
}

/// 03 §6.1; 0013 A134: a command that has connected before a rebuild waits for the views, and
/// writes after, writes nothing; and what one has written as they were emptied is done, and
/// is in the views the rebuild makes. Before, the first wrote beside the replay, and the
/// second ended with an error over a key that had been rotated.
#[tokio::test(flavor = "multi_thread")]
async fn a_command_writes_before_a_rebuild_or_after_it() {
    if admin_config().is_none() {
        eprintln!("skipping: TRIPLESPACE_TEST_DATABASE_URL is not set");
        return;
    }
    let (database, key_file) = setup("rotate").await;
    let mut db = triplespace_cli::common::connect(&database).await.unwrap();
    let new_key = key_file.with_file_name("new.key");
    let rotate = || {
        command(
            &["key", "rotate", "--new-key-file", new_key.to_str().unwrap()],
            &database,
            &key_file,
        )
        .output()
        .unwrap()
    };
    let keys = "SELECT count(*) FROM log.record WHERE key LIKE 'key:%'";

    // As a rebuild that waits for the views, or empties them, holds it.
    let tx = db.transaction().await.unwrap();
    tx.execute(
        "SELECT pg_advisory_xact_lock($1)",
        &[&triplespace_db::rebuild::LOCK],
    )
    .await
    .unwrap();
    let before: i64 = tx.query_one(keys, &[]).await.unwrap().get(0);
    let o = rotate();
    let said = String::from_utf8_lossy(&o.stderr);
    assert!(
        !o.status.success() && said.contains("about to empty"),
        "{said}"
    );
    assert_eq!(
        tx.query_one(keys, &[]).await.unwrap().get::<_, i64>(0),
        before
    );
    assert!(!new_key.exists(), "a key that signs nothing");
    tx.rollback().await.unwrap();

    // The mark set as the rotation commits.
    db.batch_execute(
        "CREATE FUNCTION log.emptied() RETURNS trigger LANGUAGE plpgsql SECURITY DEFINER AS
         $$ BEGIN INSERT INTO ops.rebuild DEFAULT VALUES ON CONFLICT DO NOTHING; RETURN NULL; END $$;
         CREATE CONSTRAINT TRIGGER emptied AFTER UPDATE ON log.partition
           DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION log.emptied()",
    )
    .await
    .unwrap();
    let o = rotate();
    let said = String::from_utf8_lossy(&o.stderr);
    assert!(o.status.success(), "{said}");
    assert!(said.contains("note: it is written to the log"), "{said}");
    db.batch_execute("DROP TRIGGER emptied ON log.partition")
        .await
        .unwrap();
    assert!(db.query_one(keys, &[]).await.unwrap().get::<_, i64>(0) > before);
    let o = command(&["rebuild", "--wait-for-reads", "0"], &database, &key_file)
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let shown: i64 = db
        .query_one("SELECT count(*) FROM view.registry WHERE kind = 'key'", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(
        shown,
        db.query_one(keys, &[]).await.unwrap().get::<_, i64>(0)
    );
    let _ = std::fs::remove_dir_all(key_file.parent().unwrap());
}

/// An instance that answers 503 to everything, as one under the mark does, and 410 once
/// `gone`; it counts how often it was asked.
struct Stub {
    base: String,
    gone: Arc<AtomicBool>,
    asked: Arc<AtomicU32>,
}

impl Stub {
    fn start() -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let stub = Self {
            base: format!("http://{}", listener.local_addr().unwrap()),
            gone: Arc::default(),
            asked: Arc::default(),
        };
        let (gone, asked) = (stub.gone.clone(), stub.asked.clone());
        std::thread::spawn(move || {
            for mut stream in listener.incoming().map_while(Result::ok) {
                let (mut head, mut byte) = (Vec::new(), [0u8; 1]);
                while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).is_ok_and(|n| n > 0) {
                    head.push(byte[0]);
                }
                asked.fetch_add(1, Ordering::Relaxed);
                let status = if gone.load(Ordering::Relaxed) {
                    "410 Gone"
                } else {
                    "503 Service Unavailable\r\nRetry-After: 1"
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
                );
            }
        });
        stub
    }
}

/// The same for what reads an instance over its API: `sparql-sync` and `credential issue`
/// wait for one that answers 503 with `Retry-After`, and end at what it refuses.
#[test]
fn what_reads_an_instance_waits_for_its_rebuild() {
    let dir = std::env::temp_dir().join(format!("{DB}-api-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("password"), "secret\n").unwrap();
    // Run in `dir`, so that the files need no path.
    let unused = dir.join("triplespace.key");
    let words = |line: &str| line.split(' ').map(str::to_string).collect::<Vec<_>>();
    let run = |args: &[String]| {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        command(&args, "unused", &unused).output().unwrap()
    };
    let o = run(&words(
        "credential key --generate --signing-key-file issuer.key",
    ));
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));

    for line in [
        "sparql-sync --from 1:1 --interval 1 --state cursor --endpoint http://127.0.0.1:9/ --source",
        "credential issue --username Issuer@key --interval 1 --password-file password \
         --signing-key-file issuer.key --api",
    ] {
        let stub = Stub::start();
        let mut args = words(line);
        args.push(stub.base.clone());
        let mut once = args.clone();
        once.push("--once".into());
        assert!(!run(&once).status.success(), "{once:?}");

        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let mut running = Running::start(&args, "unused", &unused);
        running.until_said("waits", 1);
        let end = Instant::now() + Duration::from_secs(30);
        while stub.asked.load(Ordering::Relaxed) < 4 {
            assert!(Instant::now() < end, "asked once: {:#?}", running.lines());
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(running.said("waits"), 1, "{:#?}", running.lines());
        assert!(running.child.try_wait().unwrap().is_none(), "{args:?}");
        stub.gone.store(true, Ordering::Relaxed);
        while running.child.try_wait().unwrap().is_none() {
            assert!(Instant::now() < end, "{:#?}", running.lines());
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}
