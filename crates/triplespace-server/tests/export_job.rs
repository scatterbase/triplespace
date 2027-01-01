//! The export job (21 §4.2; 0104 A9): a selection over `export.sync_revisions` asked for
//! by a signed-in account is queued and answered `202` with its job, run by a runner
//! pass that streams the file into the blob store, and fetched from `GET /export/{id}`
//! by the account that asked and nobody else; the file is removed after
//! `export.keep_days`. An anonymous caller, and a server without a blob store, are still
//! refused `413`.
//!
//! Needs `TRIPLESPACE_TEST_DATABASE_URL`; without it the test prints why and passes.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode, header};
use http_body_util::BodyExt as _;
use scatter_blob::BlobStore;
use serde_json::{Value, json};
use tokio_postgres::{Config, NoTls};
use tower::ServiceExt as _;
use triplespace_accounts::Secret;
use triplespace_api_action::{App, Config as ServerConfig, Mode as ServerMode, router_with};
use triplespace_api_ingest::jobs;
use triplespace_api_rest::export_job::export_work;
use triplespace_cli::{instance, settings};

const DB: &str = "tsexport_job";
const TENANT: &str = "wiki";
const HOST: &str = "wiki.example";
const AUTH: &str = "auth.example";
const PASSWORD: &str = "owner-secret-1234";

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

/// Librarybase's own export, as raw XML, for the upload.
fn dump_xml() -> Vec<u8> {
    use std::io::Read as _;
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/samples/librarybase/dump/librarybase-wikitext.xml.gz");
    let mut out = Vec::new();
    flate2::read::MultiGzDecoder::new(std::fs::File::open(fixture).unwrap())
        .read_to_end(&mut out)
        .unwrap();
    out
}

async fn set_setting(database: &str, key_file: &Path, key: &str, value: &str) {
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

/// An instance with one tenant and its owner; registration made cheap for Alice. The
/// database, the key file and a directory of the test's own.
async fn setup(name: &str) -> Option<(String, PathBuf, PathBuf)> {
    admin_config()?;
    let database = fresh_database(name).await;
    let dir = std::env::temp_dir().join(format!("{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let pw = dir.join("owner.pw");
    std::fs::write(&pw, format!("{PASSWORD}\n")).unwrap();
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
        adopt: None,
        owner: None,
        owner_name: "Owner".into(),
        owner_password_file: Some(pw),
    })
    .await
    .expect("instance create");
    for (key, value) in [("challenge.bits", "8"), ("challenge.max_bits", "10")] {
        set_setting(&database, &key_file, key, value).await;
    }
    Some((database, key_file, dir))
}

async fn query(database: &str, sql: &str) -> Vec<tokio_postgres::Row> {
    let client = triplespace_cli::common::connect(database).await.unwrap();
    client.query(sql, &[]).await.unwrap()
}

/// The app over the database, with a blob store in `blobs` where one is given, and the
/// Action API and REST routes.
async fn app(database: &str, key_file: &Path, blobs: Option<&Path>) -> (App, Router) {
    let farm = triplespace_cli::common::farm_at(database).await.unwrap();
    let signing = triplespace_cli::common::signing_key(key_file).unwrap();
    let app = App::new(
        triplespace_db::scratch::pools(database, 4),
        Secret::derive(&signing.to_bytes()),
        ServerConfig {
            mode: ServerMode::Production,
            trusted_proxies: vec![],
            dev_tenant: None,
            farm,
            auth_base: Some(format!("https://{AUTH}")),
            generator: "Triplespace test".into(),
            version: None,
        },
    )
    .unwrap();
    if let Some(dir) = blobs {
        app.set_blobs(BlobStore::filesystem(dir).unwrap());
    }
    let router = router_with(app.clone(), triplespace_api_rest::routes());
    (app, router)
}

fn enc(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

/// A client of the tenant's API: one session cookie.
struct Client {
    router: Router,
    cookie: Option<String>,
}

/// What was answered.
struct Got {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl Got {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    fn header(&self, name: header::HeaderName) -> &str {
        self.headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
    }
}

impl Client {
    fn new(router: &Router) -> Self {
        Self {
            router: router.clone(),
            cookie: None,
        }
    }

    async fn send(&mut self, method: &str, path: &str, body: Option<(String, Vec<u8>)>) -> Got {
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, HOST)
            .header(header::ORIGIN, format!("https://{HOST}"));
        if let Some(c) = &self.cookie {
            req = req.header(header::COOKIE, format!("triplespace_session={c}"));
        }
        let req = match body {
            Some((ct, b)) => req
                .header(header::CONTENT_TYPE, ct)
                .body(Body::from(b))
                .unwrap(),
            None => req.body(Body::empty()).unwrap(),
        };
        let r = self.router.clone().oneshot(req).await.unwrap();
        let status = r.status();
        let headers = r.headers().clone();
        for sc in headers.get_all(header::SET_COOKIE) {
            if let Some(v) = sc
                .to_str()
                .unwrap()
                .strip_prefix("triplespace_session=")
                .and_then(|r| r.split(';').next())
            {
                self.cookie = (!v.is_empty()).then(|| v.to_string());
            }
        }
        let body = r.into_body().collect().await.unwrap().to_bytes().to_vec();
        Got {
            status,
            headers,
            body,
        }
    }

    async fn api(&mut self, query: &str) -> Value {
        self.send(
            "GET",
            &format!("/w/api.php?{query}&format=json&formatversion=2"),
            None,
        )
        .await
        .json()
    }

    async fn post(&mut self, query: &str, form: &str) -> Value {
        self.send(
            "POST",
            &format!("/w/api.php?{query}&format=json&formatversion=2"),
            Some((
                "application/x-www-form-urlencoded".into(),
                form.as_bytes().to_vec(),
            )),
        )
        .await
        .json()
    }

    /// `POST /export`.
    async fn export(&mut self, body: &Value) -> Got {
        self.send(
            "POST",
            "/w/rest.php/triplespace/v0/export",
            Some(("application/json".into(), body.to_string().into_bytes())),
        )
        .await
    }

    /// `GET /export/{id}`.
    async fn fetch(&mut self, job: u64) -> Got {
        self.send(
            "GET",
            &format!("/w/rest.php/triplespace/v0/export/{job}"),
            None,
        )
        .await
    }

    /// `action=import` of a file, on the request path.
    async fn import(&mut self, xml: &[u8]) -> Value {
        const B: &str = "----triplespace-export-job-test";
        let csrf = self.token("csrf").await;
        let mut body = Vec::new();
        for (k, v) in [("token", csrf.as_str()), ("interwikiprefix", "librarybase")] {
            body.extend_from_slice(
                format!("--{B}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n")
                    .as_bytes(),
            );
        }
        body.extend_from_slice(
            format!("--{B}\r\nContent-Disposition: form-data; name=\"xml\"; filename=\"export.xml\"\r\nContent-Type: application/xml\r\n\r\n")
                .as_bytes(),
        );
        body.extend_from_slice(xml);
        body.extend_from_slice(format!("\r\n--{B}--\r\n").as_bytes());
        self.send(
            "POST",
            "/w/api.php?action=import&format=json&formatversion=2",
            Some((format!("multipart/form-data; boundary={B}"), body)),
        )
        .await
        .json()
    }

    async fn token(&mut self, kind: &str) -> String {
        self.api(&format!("action=query&meta=tokens&type={kind}"))
            .await["query"]["tokens"][format!("{kind}token")]
        .as_str()
        .unwrap()
        .to_string()
    }

    async fn login(&mut self, name: &str) {
        let token = self.token("login").await;
        let r = self
            .post(
                "action=clientlogin",
                &format!(
                    "username={}&password={}&logintoken={}&loginreturnurl=https://{HOST}/",
                    enc(name),
                    enc(PASSWORD),
                    enc(&token)
                ),
            )
            .await;
        assert_eq!(r["clientlogin"]["status"], "PASS", "{r}");
    }

    /// Registers and logs in.
    async fn register(&mut self, name: &str) {
        let v = self
            .api("action=query&meta=authmanagerinfo&amirequestsfor=create&amimergerequestfields=1")
            .await;
        let challenge = v["query"]["authmanagerinfo"]["fields"]["tschallengeid"]["value"]
            .as_str()
            .map(|id| {
                let bits = scatter_challenge::Challenge::parse(id).unwrap().bits;
                format!(
                    "&tschallengeid={}&tschallengesolution={}",
                    enc(id),
                    scatter_challenge::solve(id, bits)
                )
            })
            .unwrap_or_default();
        let token = self.token("createaccount").await;
        let r = self
            .post(
                "action=createaccount",
                &format!(
                    "username={}&password={}&retype={}&createtoken={}&createreturnurl=https://{HOST}/{challenge}",
                    enc(name),
                    enc(PASSWORD),
                    enc(PASSWORD),
                    enc(&token)
                ),
            )
            .await;
        assert_eq!(r["createaccount"]["status"], "PASS", "{r}");
        self.login(name).await;
    }
}

fn now() -> u64 {
    triplespace_api_action::edit::now_micros()
}

/// One pass of a runner that runs exports: the job it ran.
async fn run_pass(app: &App) -> jobs::Ran {
    let runner = jobs::Runner::new("t").with_work(jobs::Kind::Export, export_work(app.clone()));
    Box::pin(jobs::run_once(app.store(), app.pipeline(), &runner, now))
        .await
        .expect("the pass")
        .expect("a job waited")
}

/// Asks for an export over the limit as `client`: the job it was queued as.
async fn queue_export(client: &mut Client, body: &Value) -> u64 {
    // 0104 §4 (A10): queuing is a write. Without the session's token it is refused, and
    // nothing is queued; with it, it is.
    let refused = client.export(body).await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.text());
    assert_eq!(refused.json()["code"], "badtoken");
    let mut body = body.clone();
    body["token"] = client.token("csrf").await.into();
    let body = &body;
    let got = client.export(body).await;
    assert_eq!(got.status, StatusCode::ACCEPTED, "{}", got.text());
    let v = got.json();
    assert_eq!(v["status"], "queued", "{v}");
    let job = v["job"].as_u64().expect("a job ID");
    let url = format!("https://{HOST}/w/rest.php/triplespace/v0/export/{job}");
    assert_eq!(v["url"], url, "{v}");
    assert_eq!(got.header(header::LOCATION), url);
    job
}

/// `(status, source, counts)` of a job in `view.job`.
async fn job_row(database: &str, id: u64) -> (String, String, Value) {
    let rows = query(
        database,
        &format!(
            "SELECT status, source, coalesce(counts, '{{}}'::jsonb) FROM view.job WHERE tenant = '{TENANT}' AND job_id = {id}"
        ),
    )
    .await;
    let r = rows.first().expect("the job has a record");
    (r.get(0), r.get(1), r.get(2))
}

/// The file of a job in the `fs` blob store under `blobs`.
fn file_of(blobs: &Path, job: u64, name: &str) -> PathBuf {
    blobs
        .join(TENANT)
        .join("job")
        .join(job.to_string())
        .join(name)
}

/// Makes a file look written `days` days ago.
fn backdate(file: &Path, days: u64) {
    let then = SystemTime::now() - Duration::from_secs(days * 24 * 60 * 60);
    std::fs::File::options()
        .write(true)
        .open(file)
        .unwrap()
        .set_modified(then)
        .unwrap();
}

fn pages_in(xml: &[u8]) -> (usize, usize) {
    let pages: Vec<mwdump::Page> = mwdump::DumpReader::new(xml)
        .pages()
        .map(|p| p.expect("a well-formed page"))
        .collect();
    (
        pages.len(),
        pages.iter().map(|p| p.revisions.len()).sum::<usize>(),
    )
}

/// A selection over `export.sync_revisions` is queued for a signed-in account, run, and
/// fetched by that account alone; anonymous callers are refused as before.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn a_large_export_runs_as_a_job() {
    let Some((database, key_file, dir)) = setup(DB).await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let blobs = dir.join("blobs");
    let (app, api) = app(&database, &key_file, Some(&blobs)).await;
    let mut owner = Client::new(&api);
    owner.login("Owner").await;
    let imported = owner.import(&dump_xml()).await;
    assert_eq!(imported["error"], Value::Null, "{imported}");
    let mut alice = Client::new(&api);
    alice.register("Alice").await;
    let mut anon = Client::new(&api);

    // Two pages with their history, and a title that names nothing.
    let selection = json!({
        "pages": ["Project:Home", "Project:Scope", "No such page"],
        "history": true,
    });
    let whole = owner.export(&selection).await;
    assert_eq!(whole.status, StatusCode::OK, "{}", whole.text());
    let (pages, revisions) = pages_in(&whole.body);
    assert_eq!(pages, 2);
    assert!(revisions > 2, "{revisions} revisions");
    assert_eq!(whole.headers["x-export-missing"], "1");

    // Over the limit: an anonymous caller is refused, as before.
    set_setting(&database, &key_file, "export.sync_revisions", "1").await;
    let refused = anon.export(&selection).await;
    assert_eq!(refused.status, StatusCode::PAYLOAD_TOO_LARGE);
    let refusal = refused.json();
    assert_eq!(refusal["code"], "export-too-large", "{refusal}");
    assert!(
        refusal["message"].as_str().unwrap().contains("sign in"),
        "{refusal}"
    );
    // So is anyone on a server that keeps no blob store.
    let (_, bare) = Box::pin(self::app(&database, &key_file, None)).await;
    let mut owner_bare = Client {
        router: bare,
        cookie: owner.cookie.clone(),
    };
    let refused = owner_bare.export(&selection).await;
    assert_eq!(refused.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert!(refused.text().contains("keeps no job output"));
    assert_eq!(owner_bare.fetch(1).await.status, StatusCode::NOT_FOUND);

    // A signed-in caller's is queued (21 §4.2): 202 with the job and where to fetch it.
    let job = queue_export(&mut owner, &selection).await;
    let params: Value = query(
        &database,
        &format!("SELECT params FROM ops.job_queue WHERE job_id = {job} AND kind = 'export'"),
    )
    .await[0]
        .get(0);
    assert_eq!(params["format"], "xml", "the format is written out");
    assert_eq!(params["pages"], selection["pages"]);
    let waiting = owner.fetch(job).await;
    assert_eq!(waiting.status, StatusCode::ACCEPTED);
    assert_eq!(waiting.json(), json!({"job": job, "status": "queued"}));
    // Nobody else learns that it exists.
    for other in [&mut alice, &mut anon] {
        let got = other.fetch(job).await;
        assert_eq!(got.status, StatusCode::NOT_FOUND);
        assert_eq!(got.json()["code"], "export-not-found");
    }

    // A runner pass writes the file into the blob store and finishes the job.
    let ran = run_pass(&app).await;
    assert_eq!((ran.job_id, ran.kind), (job, jobs::Kind::Export));
    assert_eq!(ran.error, None);
    let (status, source, counts) = job_row(&database, job).await;
    assert_eq!((status.as_str(), source.as_str()), ("finished", "export"));
    let file = file_of(&blobs, job, "export.xml");
    let on_disk = std::fs::read(&file).expect("the file is in the blob store");
    assert_eq!(counts["export"]["format"], "xml", "{counts}");
    assert_eq!(counts["export"]["file"], "export.xml");
    assert_eq!(counts["export"]["bytes"], on_disk.len());
    assert_eq!(counts["export"]["missing"], 1);

    // The submitter fetches what an export in place would have sent.
    let fetched = owner.fetch(job).await;
    assert_eq!(fetched.status, StatusCode::OK, "{}", fetched.text());
    assert_eq!(
        fetched.header(header::CONTENT_TYPE),
        "application/xml; charset=utf-8"
    );
    assert_eq!(fetched.header(header::CACHE_CONTROL), "private, no-store");
    assert_eq!(
        fetched.header(header::CONTENT_DISPOSITION),
        format!("attachment; filename=\"{TENANT}-{job}.xml\"")
    );
    assert!(fetched.text().trim_end().ends_with("</mediawiki>"));
    assert_eq!(pages_in(&fetched.body), (pages, revisions));
    assert_eq!(fetched.text(), whole.text(), "the same document");
    // The site serves it too (21 §4.2): `Special:Export?job=N` is the submitter's download,
    // passed on from the API as it arrives, and nobody else's.
    let site =
        api.clone()
            .fallback_service(triplespace_ui::router(triplespace_client::Client::new(
                triplespace_client::ServiceTransport::new(api.clone()),
            )));
    let mut on_site = Client {
        router: site.clone(),
        cookie: owner.cookie.clone(),
    };
    let page = on_site
        .send("GET", &format!("/wiki/Special:Export?job={job}"), None)
        .await;
    assert_eq!(page.status, StatusCode::OK);
    assert_eq!(page.body, fetched.body, "the file, through the site");
    assert!(page.header(header::CONTENT_DISPOSITION).contains(".xml"));
    let mut others = Client {
        router: site,
        cookie: alice.cookie.clone(),
    };
    let page = others
        .send("GET", &format!("/wiki/Special:Export?job={job}"), None)
        .await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(
        page.text().contains("There is no such export of yours."),
        "another reader gets the form and a refusal"
    );
    for other in [&mut alice, &mut anon] {
        assert_eq!(other.fetch(job).await.status, StatusCode::NOT_FOUND);
    }
    // An ID that is no export job, and one that is no ID, are the same refusal.
    assert_eq!(owner.fetch(job + 1000).await.status, StatusCode::NOT_FOUND);

    // The `records` format goes the same way.
    let records = queue_export(
        &mut owner,
        &json!({"format": "records", "pages": ["Project:Home"], "history": true}),
    )
    .await;
    assert_eq!(run_pass(&app).await.error, None);
    let fetched = owner.fetch(records).await;
    assert_eq!(fetched.status, StatusCode::OK, "{}", fetched.text());
    assert_eq!(
        fetched.header(header::CONTENT_TYPE),
        scatter_integrity::records::MEDIA_TYPE
    );
    assert_eq!(
        fetched.header(header::CONTENT_DISPOSITION),
        format!("attachment; filename=\"{TENANT}-{records}.cbor\"")
    );
    assert_eq!(
        fetched.body,
        std::fs::read(file_of(&blobs, records, "export.cbor")).unwrap()
    );
    let (_, _, counts) = job_row(&database, records).await;
    assert_eq!(counts["export"]["format"], "records", "{counts}");
    assert_eq!(alice.fetch(records).await.status, StatusCode::NOT_FOUND);

    // A job that fails says so to its submitter: here, a request that names nothing.
    let actor: String = query(
        &database,
        &format!("SELECT actor_key FROM view.job WHERE tenant = '{TENANT}' AND job_id = {job}"),
    )
    .await[0]
        .get(0);
    let broken = jobs::submit(
        app.store(),
        &jobs::Submission {
            tenant: TENANT.into(),
            kind: jobs::Kind::Export,
            params: json!({"format": "xml", "pages": []}),
            payload: None,
            actor,
            authority: triplespace_api_ingest::authority::Authority::operators(),
        },
    )
    .await
    .unwrap();
    assert!(run_pass(&app).await.error.is_some());
    let failed = owner.fetch(broken).await;
    assert_eq!(failed.status, StatusCode::OK);
    assert_eq!(failed.json()["status"], "failed", "{}", failed.text());
    assert!(
        failed.json()["error"]
            .as_str()
            .unwrap()
            .contains("no-pages"),
        "{}",
        failed.text()
    );
    assert_eq!(alice.fetch(broken).await.status, StatusCode::NOT_FOUND);

    // `export.keep_days` (7): the next export job's sweep removes a file older than it,
    // and leaves the others.
    backdate(&file, 8);
    let later = queue_export(&mut owner, &selection).await;
    assert_eq!(run_pass(&app).await.error, None);
    assert!(!file.exists(), "the sweep removed the old file");
    assert!(file_of(&blobs, records, "export.cbor").exists());
    let gone = owner.fetch(job).await;
    assert_eq!(gone.status, StatusCode::GONE);
    assert_eq!(gone.json()["code"], "export-expired");
    assert_eq!(alice.fetch(job).await.status, StatusCode::NOT_FOUND);
    // A file past its keeping is gone to a fetch even where no sweep has met it.
    assert_eq!(owner.fetch(later).await.status, StatusCode::OK);
    set_setting(&database, &key_file, "export.keep_days", "2").await;
    assert_eq!(owner.fetch(later).await.status, StatusCode::OK);
    backdate(&file_of(&blobs, later, "export.xml"), 3);
    assert_eq!(owner.fetch(later).await.status, StatusCode::GONE);
    assert!(!file_of(&blobs, later, "export.xml").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

// 03 §9.9; 0126 §1 (A20, A25): an erasure takes the tenant's kept export files with it.
// The file of a job that finished before the erasure is refused from then on and its
// bytes are removed; a job that runs afterwards keeps its file.
#[tokio::test]
async fn an_erasure_takes_the_kept_export_files() {
    let Some((database, key_file, dir)) = setup("tsexport_erased").await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let blobs = dir.join("blobs");
    let (app, api) = app(&database, &key_file, Some(&blobs)).await;
    let mut owner = Client::new(&api);
    owner.login("Owner").await;
    let imported = owner.import(&dump_xml()).await;
    assert_eq!(imported["error"], Value::Null, "{imported}");
    set_setting(&database, &key_file, "export.sync_revisions", "1").await;
    let selection = json!({"pages": ["Project:Home", "Project:Scope"], "history": true});
    let before = queue_export(&mut owner, &selection).await;
    assert_eq!(run_pass(&app).await.error, None);
    let file = file_of(&blobs, before, "export.xml");
    assert!(file.exists());
    assert_eq!(owner.fetch(before).await.status, StatusCode::OK);
    assert_eq!(job_row(&database, before).await.2["export"]["epoch"], 0);

    // An earlier revision of a page is erased.
    let at = query(
        &database,
        &format!(
            "SELECT a.partition, a.\"offset\" FROM view.activity a
              WHERE a.tenant = '{TENANT}' AND a.revid IS NOT NULL AND EXISTS (
                    SELECT 1 FROM view.activity b
                     WHERE b.tenant = a.tenant AND b.target_kind = a.target_kind
                       AND b.target_id = a.target_id AND b.revid > a.revid)
              LIMIT 1"
        ),
    )
    .await;
    let partition = scatter_log_postgres::ids::partition_from_db(at[0].get(0));
    let offset = u64::try_from(at[0].get::<_, i64>(1)).unwrap();
    let actor: String = query(
        &database,
        &format!("SELECT actor_key FROM view.job WHERE tenant = '{TENANT}' AND job_id = {before}"),
    )
    .await[0]
        .get(0);
    let farm = triplespace_cli::common::farm_at(&database).await.unwrap();
    let (ingest, pipeline) = triplespace_cli::common::store(&database, &farm).unwrap();
    let mut cx = scatter_projection::Backend::begin(&ingest).await.unwrap();
    triplespace_api_ingest::erasure::erase(
        &ingest,
        &pipeline,
        &mut cx,
        TENANT,
        partition,
        &triplespace_projections::erasure::Erase {
            targets: triplespace_projections::erasure::Targets::Offsets(vec![offset]),
            parts: None,
            reason: "privacy".into(),
            authority: "ticket:77".into(),
            stood: Vec::new(),
        },
        None,
        &actor,
        now(),
    )
    .await
    .expect("the revision is erased");
    // Until the erasure commits, the file is the submitter's to fetch.
    assert_eq!(owner.fetch(before).await.status, StatusCode::OK);
    scatter_projection::Backend::commit(&ingest, cx)
        .await
        .unwrap();

    // The worker's pass removes the bytes, and a fetch is refused whether or not it has.
    let client = app.pool().get().await.unwrap();
    let removed =
        triplespace_api_action::blob_worker::void_exports(app.blobs().unwrap(), &**client, TENANT)
            .await
            .unwrap();
    assert_eq!(removed, 1);
    assert!(!file.exists(), "the erasure took the kept file");
    let gone = owner.fetch(before).await;
    assert_eq!(gone.status, StatusCode::GONE, "{}", gone.text());
    assert_eq!(gone.json()["code"], "export-expired");

    // An export asked for afterwards is written from what is left, and kept.
    let after = queue_export(&mut owner, &selection).await;
    assert_eq!(run_pass(&app).await.error, None);
    assert_eq!(job_row(&database, after).await.2["export"]["epoch"], 1);
    assert_eq!(owner.fetch(after).await.status, StatusCode::OK);
    assert_eq!(
        triplespace_api_action::blob_worker::void_exports(app.blobs().unwrap(), &**client, TENANT)
            .await
            .unwrap(),
        0
    );
    assert!(file_of(&blobs, after, "export.xml").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// 03 §9.9; 01 §8.2 (0006 A81): a restore serves no export file kept from before it. The
/// restored instance has the job and is given the blob store, and refuses the file, whose
/// bytes the blob worker then removes; one asked for afterwards is kept. No migration does
/// this for a restore, since it runs before the log is loaded.
#[tokio::test]
async fn a_restore_serves_no_export_file_from_before_it() {
    let Some((database, key_file, dir)) = setup("tsexport_backup").await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let blobs = dir.join("blobs");
    let (of_old, api) = app(&database, &key_file, Some(&blobs)).await;
    let mut owner = Client::new(&api);
    owner.login("Owner").await;
    let imported = owner.import(&dump_xml()).await;
    assert_eq!(imported["error"], Value::Null, "{imported}");
    set_setting(&database, &key_file, "export.sync_revisions", "1").await;
    let selection = json!({"pages": ["Project:Home", "Project:Scope"], "history": true});
    let before = queue_export(&mut owner, &selection).await;
    assert_eq!(run_pass(&of_old).await.error, None);
    assert_eq!(owner.fetch(before).await.status, StatusCode::OK);

    // The backup, with its private rows, sealed to a key; and the restore of it.
    let holder = scatter_integrity::backup_key::SecretKey::generate();
    let token = owner.token("csrf").await;
    let keys = json!({"keys": [holder.public().to_text()], "token": token});
    let r = owner
        .send(
            "PUT",
            "/w/rest.php/triplespace/v0/backup-keys",
            Some(("application/json".into(), keys.to_string().into_bytes())),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let bundle = dir.join("backup");
    triplespace_cli::log_bundle::export(&triplespace_cli::log_bundle::Export {
        database: database.clone(),
        scope: triplespace_cli::log_bundle::Scope::Backup,
        tenant: None,
        out: bundle.clone(),
        without_private: false,
        blobs: None,
        blob_dir: None,
    })
    .await
    .expect("the backup");
    let (holder_file, share) = (dir.join("holder.key"), dir.join("holder.share"));
    std::fs::write(&holder_file, holder.to_text()).unwrap();
    triplespace_cli::backup_key::run(triplespace_cli::backup_key::BackupKey::Unseal(
        triplespace_cli::backup_key::Unseal {
            sealed: triplespace_cli::restore::sealed_key_path(&bundle),
            key: holder_file,
            out: share.clone(),
        },
    ))
    .await
    .expect("the holder's share");
    let restored = fresh_database("tsexport_restored").await;
    triplespace_cli::restore::restore(&triplespace_cli::restore::Restore {
        database: restored.clone(),
        bundle,
        shares: vec![share],
        without_private: false,
        blob_dir: Some(blobs.clone()),
        without_blobs: false,
        accept_lost: false,
    })
    .await
    .expect("the restore");

    let file = file_of(&blobs, before, "export.xml");
    assert!(file.exists(), "the store is as the old instance left it");
    let (app, api) = app(&restored, &key_file, Some(&blobs)).await;
    let mut owner = Client::new(&api);
    owner.login("Owner").await;
    assert_eq!(job_row(&restored, before).await.0, "finished");
    let client = app.pool().get().await.unwrap();
    let removed =
        triplespace_api_action::blob_worker::void_exports(app.blobs().unwrap(), &**client, TENANT)
            .await
            .unwrap();
    assert_eq!(removed, 1);
    assert!(!file.exists(), "the restore left the file to be removed");
    let gone = owner.fetch(before).await;
    assert_eq!(gone.status, StatusCode::GONE, "{}", gone.text());
    assert_eq!(gone.json()["code"], "export-expired");
    let after = queue_export(&mut owner, &selection).await;
    assert_eq!(run_pass(&app).await.error, None);
    assert_eq!(owner.fetch(after).await.status, StatusCode::OK);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 0126 §1 (A30); 03 §9.9: an export an erasure overtook deletes its own file. The job
/// has read the tenant's export epoch and is held at its first read of a page; the epoch
/// moves, as an erasure's unit of work moves it; the job then writes its file from what
/// it reads and finishes. The sweep that follows an erasure passed before the file was
/// there, so the job removes it itself, and nobody is ever served it.
#[tokio::test]
async fn an_export_an_erasure_overtook_deletes_its_own_file() {
    let Some((database, key_file, dir)) = setup("tsexport_overtaken").await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let blobs = dir.join("blobs");
    let (app, api) = app(&database, &key_file, Some(&blobs)).await;
    let mut owner = Client::new(&api);
    owner.login("Owner").await;
    let imported = owner.import(&dump_xml()).await;
    assert_eq!(imported["error"], Value::Null, "{imported}");
    set_setting(&database, &key_file, "export.sync_revisions", "1").await;
    let selection = json!({"pages": ["Project:Home", "Project:Scope"], "history": true});
    let job = queue_export(&mut owner, &selection).await;
    let file = file_of(&blobs, job, "export.xml");

    // What holds the job between its read of the epoch and its file: a lock on the table
    // of pages, which the job reads first when it resolves the titles asked for, and
    // nothing it does before reads at all. Were that to change, the job would wait before
    // it read the epoch, read the moved one, and keep its file: the test would fail.
    let hold = triplespace_cli::common::connect(&database).await.unwrap();
    hold.batch_execute("BEGIN; LOCK TABLE view.page IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();
    let overtake = async {
        let mut waits = 0;
        loop {
            let waiting: i64 = query(
                &database,
                "SELECT count(*) FROM pg_locks l
                   JOIN pg_database d ON d.oid = l.database AND d.datname = current_database()
                  WHERE NOT l.granted AND l.relation = 'view.page'::regclass",
            )
            .await[0]
                .get(0);
            if waiting > 0 {
                break;
            }
            waits += 1;
            assert!(waits < 600, "the export job never came to read a page");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(!file.exists(), "the job is held before it writes its file");
        // The epoch moves and commits, as it does in an erasure's unit of work
        // (`erasure::dispatch`); the erasure itself is `an_erasure_takes_the_kept_export_files`.
        let farm = triplespace_cli::common::farm_at(&database).await.unwrap();
        let (ingest, _) = triplespace_cli::common::store(&database, &farm).unwrap();
        let cx = scatter_projection::Backend::begin(&ingest).await.unwrap();
        triplespace_projections::export_epoch::void(&cx, TENANT)
            .await
            .unwrap();
        scatter_projection::Backend::commit(&ingest, cx)
            .await
            .unwrap();
        // The sweep that follows an erasure finds no file to remove: it is not written yet.
        let client = app.pool().get().await.unwrap();
        let swept = triplespace_api_action::blob_worker::void_exports(
            app.blobs().unwrap(),
            &**client,
            TENANT,
        )
        .await
        .unwrap();
        assert_eq!(swept, 0);
        drop(client);
        hold.batch_execute("COMMIT").await.unwrap();
    };
    let (ran, ()) = tokio::join!(run_pass(&app), overtake);

    // The job finished, and its record keeps the epoch it read, which is no longer the
    // tenant's: it was overtaken, and did not merely start after the erasure.
    assert_eq!(ran.error, None);
    let (status, _, counts) = job_row(&database, job).await;
    assert_eq!(status, "finished", "{counts}");
    assert_eq!(counts["export"]["epoch"], 0, "{counts}");
    assert!(counts["export"]["bytes"].as_u64().unwrap() > 0, "{counts}");
    let client = app.pool().get().await.unwrap();
    assert_eq!(
        triplespace_projections::export_epoch::current(&**client, TENANT)
            .await
            .unwrap(),
        1
    );
    drop(client);
    // Its file is gone before anybody asks for it, by the job's own hand: no sweep and
    // no fetch has run since it was written.
    assert!(!file.exists(), "the overtaken job deleted its own file");
    let gone = owner.fetch(job).await;
    assert_eq!(gone.status, StatusCode::GONE, "{}", gone.text());
    assert_eq!(gone.json()["code"], "export-expired");
    let _ = std::fs::remove_dir_all(&dir);
}

// 0104 §4 (A9, A10): what an export job does where it cannot run, and how the site
// queues one. A submitter who may no longer read gets no export; a blob store that
// refuses the write fails the job and leaves no file; `Special:Export` queues with the
// form's token and says which job.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn an_export_job_that_cannot_run_fails() {
    let Some((database, key_file, dir)) = setup("tsexport_fail").await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let blobs = dir.join("blobs");
    let (app, api) = app(&database, &key_file, Some(&blobs)).await;
    let mut owner = Client::new(&api);
    owner.login("Owner").await;
    let imported = owner.import(&dump_xml()).await;
    assert_eq!(imported["error"], Value::Null, "{imported}");
    let mut alice = Client::new(&api);
    alice.register("Alice").await;
    set_setting(&database, &key_file, "export.sync_revisions", "1").await;
    let selection = json!({"pages": ["Project:Home", "Project:Scope"], "history": true});
    // The site queues it: the form of a signed-in reader carries their token, and the
    // page that answers names the job.
    let site =
        api.clone()
            .fallback_service(triplespace_ui::router(triplespace_client::Client::new(
                triplespace_client::ServiceTransport::new(api.clone()),
            )));
    let mut on_site = Client {
        router: site,
        cookie: owner.cookie.clone(),
    };
    let form = on_site.send("GET", "/wiki/Special:Export", None).await;
    let html = form.text();
    let token = html
        .split_once("name=\"wpEditToken\" value=\"")
        .and_then(|(_, rest)| rest.split('"').next())
        .expect("the form carries the token")
        .replace("&#43;", "+")
        .replace("&#x5c;", "\\")
        .replace("&#92;", "\\");
    let post = |token: &str| {
        format!(
            "pages={}&format=xml&wpEditToken={}",
            enc("Project:Home\nProject:Scope"),
            enc(token)
        )
    };
    let without = on_site
        .send(
            "POST",
            "/wiki/Special:Export",
            Some((
                "application/x-www-form-urlencoded".into(),
                post("").into_bytes(),
            )),
        )
        .await;
    assert!(
        !without.text().contains("queued as job"),
        "no token, no job"
    );
    assert_eq!(
        query(&database, "SELECT count(*) FROM ops.job_queue").await[0].get::<_, i64>(0),
        0
    );
    let queued = on_site
        .send(
            "POST",
            "/wiki/Special:Export",
            Some((
                "application/x-www-form-urlencoded".into(),
                post(&token).into_bytes(),
            )),
        )
        .await;
    let by_site: i64 = query(
        &database,
        "SELECT job_id FROM ops.job_queue WHERE kind = 'export'",
    )
    .await[0]
        .get(0);
    assert!(
        queued.text().contains(&format!("queued as job {by_site}")),
        "{}",
        queued.text()
    );
    assert_eq!(run_pass(&app).await.error, None);

    // The blob store refuses the write (here, a file where its directory would be): the
    // job fails with the reason, and nothing is left for anyone to fetch.
    let _ = std::fs::remove_dir_all(blobs.join(TENANT).join("job"));
    std::fs::write(blobs.join(TENANT).join("job"), b"in the way").unwrap();
    let refused = queue_export(&mut owner, &selection).await;
    let ran = run_pass(&app).await;
    assert_eq!(ran.job_id, refused);
    assert!(ran.error.is_some(), "{ran:?}");
    assert_eq!(job_row(&database, refused).await.0, "failed");
    let told = owner.fetch(refused).await;
    assert_eq!(told.status, StatusCode::OK);
    assert_eq!(told.json()["status"], "failed", "{}", told.text());
    std::fs::remove_file(blobs.join(TENANT).join("job")).unwrap();

    // A submitter who could read when they asked and cannot when the job runs: the
    // tenant's reading is restricted in between. The job reads as they may read now.
    let mine = queue_export(&mut alice, &selection).await;
    let at = owner.token("csrf").await;
    let restricted = owner
        .send(
            "PUT",
            &format!("/w/rest.php/triplespace/v0/acl/tenant/{TENANT}"),
            Some((
                "application/json".into(),
                json!({"restrictions": {"read": {"group": "owner"}}, "reason": "Private", "token": at})
                    .to_string()
                    .into_bytes(),
            )),
        )
        .await;
    assert_eq!(restricted.status, StatusCode::OK, "{}", restricted.text());
    let ran = run_pass(&app).await;
    assert_eq!(ran.job_id, mine);
    assert!(ran.error.is_some(), "{ran:?}");
    assert_eq!(job_row(&database, mine).await.0, "failed");
    assert!(
        !file_of(&blobs, mine, "export.xml").exists(),
        "nothing was exported for a reader who may not read"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 01 §8.3 (0006 A83): a file that lacks a record the log has lost would be taken for whole,
/// so a queued export that would hold one fails, in either format, naming it, and a dump
/// fails and leaves the one before it as it was. What reads no lost record goes on.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn an_export_or_a_dump_that_would_lack_lost_records_fails() {
    let Some((database, key_file, dir)) = setup("tsexport_lost").await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let (blobs, dumps) = (dir.join("blobs"), dir.join("dumps"));
    let (app, api) = app(&database, &key_file, Some(&blobs)).await;
    let mut owner = Client::new(&api);
    owner.login("Owner").await;
    let imported = owner.import(&dump_xml()).await;
    assert_eq!(imported["error"], Value::Null, "{imported}");
    for n in 0..2 {
        let token = owner.token("csrf").await;
        let data = json!({"labels": {"en": {"language": "en", "value": format!("Item {n}")}}});
        let form = format!("data={}&token={}", enc(&data.to_string()), enc(&token));
        let made = owner.post("action=wbeditentity&new=item", &form).await;
        assert_eq!(made["success"], 1, "{made}");
    }
    set_setting(&database, &key_file, "export.sync_revisions", "1").await;
    let selection =
        |title: &str, format: &str| json!({"pages": [title], "history": true, "format": format});
    let dump = async || {
        let submitted = jobs::submit(
            app.store(),
            &jobs::Submission {
                tenant: TENANT.into(),
                kind: jobs::Kind::Dump,
                params: json!({}),
                payload: None,
                actor: "local:1".into(),
                authority: triplespace_api_ingest::authority::Authority::operators(),
            },
        )
        .await
        .expect("submit");
        let runner = jobs::Runner::new("d").with_dumps(&dumps);
        let ran = Box::pin(jobs::run_once(app.store(), app.pipeline(), &runner, now))
            .await
            .expect("the pass")
            .expect("the dump waited");
        assert_eq!(ran.job_id, submitted);
        ran.error
    };
    let published = || {
        std::fs::read_dir(dumps.join(TENANT))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect::<Vec<_>>()
    };

    // While the log is whole, both are written.
    assert_eq!(dump().await, None);
    let first = published();
    assert_eq!(first.len(), 1);
    for format in ["xml", "records"] {
        queue_export(&mut owner, &selection("Project:Home", format)).await;
        assert_eq!(run_pass(&app).await.error, None, "{format}");
    }

    // The first revision of one page, and the first record of `local`.
    let db = triplespace_cli::common::connect(&database).await.unwrap();
    db.batch_execute(&format!(
        "ALTER TABLE log.record DISABLE TRIGGER append_only_delete;
         DELETE FROM log.record r USING log.partition p
          WHERE p.partition = r.partition AND p.tenant = '{TENANT}'
            AND (p.name = 'local' AND r.\"offset\" = 0
                 OR p.name = 'pages' AND r.\"offset\" =
                    (SELECT min(x.\"offset\") FROM log.record x
                       JOIN view.page g ON g.page_id = x.page_id
                      WHERE x.partition = p.partition AND g.title = 'Home'));
         ALTER TABLE log.record ENABLE TRIGGER append_only_delete"
    ))
    .await
    .unwrap();
    for format in ["xml", "records"] {
        let id = queue_export(&mut owner, &selection("Project:Home", format)).await;
        let ran = run_pass(&app).await;
        let error = ran.error.clone().unwrap_or_default();
        assert!(
            ran.job_id == id
                && error.contains(&format!("`pages` of `{TENANT}`"))
                && error.contains("lost"),
            "{format}: {ran:?}"
        );
        assert_eq!(job_row(&database, id).await.0, "failed", "{format}");
        for name in ["export.xml", "export.cbor"] {
            assert!(!file_of(&blobs, id, name).exists(), "{format}");
        }
    }
    queue_export(&mut owner, &selection("Project:Scope", "xml")).await;
    assert_eq!(run_pass(&app).await.error, None, "it reads no lost record");

    let error = dump().await.expect("the dump failed");
    assert!(
        error.contains("no dump was written") && error.contains(&format!("`local` of `{TENANT}`")),
        "{error}"
    );
    assert_eq!(published(), first, "the dump before it stays, alone");
    let _ = std::fs::remove_dir_all(&dir);
}

// 0104 §4 (A9): an export whose runner died. While the dead run's claim stands the job
// reads as running; the next claim marks it interrupted and runs the export again under
// a new job, which `GET /export/{id}` names for the old one; and a job with a record and
// no queue row is running still. The records file of a queued export verifies.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn an_export_whose_runner_died_runs_again() {
    use scatter_ingest::job::Job;
    use scatter_ingest::write::Attestation;
    use scatter_projection::Backend as _;
    use scatter_wikibase_changeset::JobHeader;
    let Some((database, key_file, dir)) = setup("tsexport_dead").await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let blobs = dir.join("blobs");
    let (app, api) = app(&database, &key_file, Some(&blobs)).await;
    let (store, pipeline) = (app.store(), app.pipeline());
    let mut owner = Client::new(&api);
    owner.login("Owner").await;
    let imported = owner.import(&dump_xml()).await;
    assert_eq!(imported["error"], Value::Null, "{imported}");
    set_setting(&database, &key_file, "export.sync_revisions", "1").await;
    let selection = json!({"pages": ["Project:Home", "Project:Scope"], "history": true});
    let runner =
        jobs::Runner::new("runner dead").with_work(jobs::Kind::Export, export_work(app.clone()));
    let start = async |id: u64, actor: &str| {
        let mut cx = store.begin().await.unwrap();
        let mut header = JobHeader::local("export");
        header.graph = "pages".into();
        header.params.insert("format".into(), "xml".into());
        Job::start_as(
            store,
            pipeline,
            &mut cx,
            TENANT,
            id,
            header,
            Attestation::by(actor),
            now(),
        )
        .await
        .expect("a start record");
        store.commit(cx).await.unwrap();
    };

    // A runner claims the export, writes its start record, and dies.
    let dead = queue_export(&mut owner, &selection).await;
    let claimed = jobs::claim(store, pipeline, &runner, now())
        .await
        .unwrap()
        .expect("the export waited");
    assert_eq!(claimed.job_id, dead);
    start(dead, &claimed.actor).await;
    let running = owner.fetch(dead).await;
    assert_eq!(running.status, StatusCode::ACCEPTED);
    assert_eq!(running.json()["status"], "running", "{}", running.text());

    // Its heartbeat goes stale; the next pass interrupts it and runs the export again.
    query(
        &database,
        &format!(
            "UPDATE ops.job_queue SET heartbeat = now() - interval '10 minutes', claimed_at = now() - interval '10 minutes' WHERE job_id = {dead}"
        ),
    )
    .await;
    let ran = run_pass(&app).await;
    assert_ne!(ran.job_id, dead, "the work runs again under a new job");
    assert_eq!(ran.error, None);
    let interrupted = owner.fetch(dead).await;
    assert_eq!(interrupted.status, StatusCode::OK);
    assert_eq!(
        interrupted.json(),
        json!({
            "job": dead,
            "status": "interrupted",
            "interrupted_by": ran.job_id,
            "url": format!("https://{HOST}/w/rest.php/triplespace/v0/export/{}", ran.job_id),
        })
    );
    let fetched = owner.fetch(ran.job_id).await;
    assert_eq!(fetched.status, StatusCode::OK, "{}", fetched.text());
    assert!(fetched.text().trim_end().ends_with("</mediawiki>"));
    assert!(!file_of(&blobs, dead, "export.xml").exists());

    // A job with its start record and no queue row (its row gone, its end not yet
    // written) is running, to its submitter.
    let orphan = queue_export(&mut owner, &selection).await;
    start(orphan, &claimed.actor).await;
    query(
        &database,
        &format!("DELETE FROM ops.job_queue WHERE job_id = {orphan}"),
    )
    .await;
    let running = owner.fetch(orphan).await;
    assert_eq!(running.status, StatusCode::ACCEPTED);
    assert_eq!(running.json(), json!({"job": orphan, "status": "running"}));

    // A queued `records` export is the verifiable document an export in place is: the
    // file fetched checks out against the key chain it carries (21 §4.4).
    let mut records = selection.clone();
    records["format"] = "records".into();
    let job = queue_export(&mut owner, &records).await;
    assert_eq!(run_pass(&app).await.error, None);
    let fetched = owner.fetch(job).await;
    assert_eq!(fetched.status, StatusCode::OK);
    let file = dir.join("fetched.cbor");
    std::fs::write(&file, &fetched.body).unwrap();
    let (_, reports) = triplespace_cli::log_bundle::verify_records(&file, None)
        .expect("the records file reads and its key chain holds");
    assert!(!reports.is_empty());
    for r in &reports {
        assert!(r.is_clean(), "{r:?}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Queuing does not starve the pool (0104 A9): a request holds no connection while it
/// queues, so more queued exports at once than the pool has connections are all answered,
/// each queued or refused at the account's limit, instead of waiting on one another for
/// ever.
#[tokio::test]
async fn concurrent_queued_exports_all_answer() {
    let Some((database, key_file, dir)) = setup("tsexport_burst").await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let blobs = dir.join("blobs");
    let (_app, api) = app(&database, &key_file, Some(&blobs)).await;
    let mut owner = Client::new(&api);
    owner.login("Owner").await;
    let imported = owner.import(&dump_xml()).await;
    assert_eq!(imported["error"], Value::Null, "{imported}");
    set_setting(&database, &key_file, "export.sync_revisions", "1").await;
    let body = json!({
        "pages": ["Project:Home", "Project:Scope"],
        "history": true,
        "token": owner.token("csrf").await,
    });
    // Twice the test pool's four connections.
    let burst: Vec<_> = (0..8)
        .map(|_| {
            let mut c = Client {
                router: api.clone(),
                cookie: owner.cookie.clone(),
            };
            let body = body.clone();
            tokio::spawn(async move { c.export(&body).await.status })
        })
        .collect();
    let answered = tokio::time::timeout(Duration::from_secs(30), async {
        let mut statuses = Vec::new();
        for h in burst {
            statuses.push(h.await.unwrap());
        }
        statuses
    })
    .await
    .expect("every request is answered: none waits on the pool for ever");
    assert!(
        answered
            .iter()
            .all(|s| *s == StatusCode::ACCEPTED || *s == StatusCode::TOO_MANY_REQUESTS),
        "{answered:?}"
    );
    // And the account's limit holds under the burst: no runner has taken any, so exactly
    // the limit was queued and the rest refused, however the requests interleaved.
    let limit = usize::try_from(triplespace_api_rest::export_job::MAX_QUEUED).unwrap();
    let queued = answered
        .iter()
        .filter(|s| **s == StatusCode::ACCEPTED)
        .count();
    assert_eq!(queued, limit, "{answered:?}");
    let rows: i64 = query(
        &database,
        "SELECT count(*) FROM ops.job_queue WHERE kind = 'export'",
    )
    .await[0]
        .get(0);
    assert_eq!(rows, i64::try_from(limit).unwrap());
    let _ = std::fs::remove_dir_all(&dir);
}

// 0129 §1; 22 §1.2 rule 13; 0006 A62: the bundle's reader reads the log's records through
// the store's slice, so a partition whose hash function this release does not compute is
// refused, in the words the reader gave when it checked each row itself, whether or not a
// record of it has no activity row.
#[tokio::test]
async fn a_bundle_refuses_a_partition_whose_hash_it_cannot_compute() {
    use triplespace_rdf::bundle::{Offsets, Reader, partition_rows};
    let Some((database, _key_file, _dir)) = setup("tsexport_hash").await else {
        eprintln!("skipping: TRIPLESPACE_TEST_DATABASE_URL is not set");
        return;
    };
    let db = triplespace_cli::common::connect(&database).await.unwrap();
    let local = partition_rows(&db, Some(TENANT))
        .await
        .unwrap()
        .into_iter()
        .find(|r| r.name == "local")
        .expect("the tenant's local partition");
    let ids = [scatter_log_postgres::ids::partition_to_db(local.partition)];
    let reader = Reader::new(&db, TENANT, triplespace_projections::acl_read::public())
        .await
        .unwrap();
    reader
        .decide(&db, TENANT, &ids, Offsets::All)
        .await
        .expect("a partition hashed with SHA-256 is read");
    // The registry is rewritten as nothing but damage does: the trigger that refuses it
    // (0013 A126) is set aside while it runs.
    db.batch_execute(&format!(
        "ALTER TABLE log.partition DISABLE TRIGGER append_only_update;
         UPDATE log.partition SET hash = 'blake3' WHERE partition = {};
         ALTER TABLE log.partition ENABLE TRIGGER append_only_update;",
        ids[0]
    ))
    .await
    .unwrap();
    let refused = reader
        .decide(&db, TENANT, &ids, Offsets::All)
        .await
        .expect_err("a partition hashed with a function this release lacks is refused");
    assert_eq!(
        refused,
        "refused: partition `local`: hash function `blake3` is not one this release computes"
    );
}
