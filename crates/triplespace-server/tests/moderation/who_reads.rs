//! Who reads what is hidden (09 §6.2, §6.3; 07 §5.3; 0126 A72): the members of the group
//! the hiding names, and not where a block or the credential of the request took from them
//! the permissions such a reading is made of. One wiki holds a hiding of each kind, and each
//! reader sends every read that answers one. And who is notified of what: a hidden event
//! tells nobody (16 §5.2; 0126 A73).

use std::collections::BTreeSet;

use super::battery::ok;
use super::erasure::{drain, record_of};
use super::marker::set_setting;
use super::moves::{moderated, save};
use super::put_back::{again, ask_revert, reverted, run_job};
use super::*;

const TEXT: &str = "Whotext7301";
const SUMMARY: &str = "Whosummary7302";
const WRITER: &str = "Whowriter7303";
const REASON: &str = "Whoreason7304";
const POST: &str = "Whopost7305";
const GONE: &str = "Whogone7306";
const SUPPRESSED: &str = "Whosuppressed7307";
const NAMELESS: &str = "Whonameless7308";
const WITHDRAWN: &str = "Whowithdrawn7309";

/// What the deletion group's hidings withhold, each by the read that answers it.
const HIDDEN: &[&str] = &[
    "a revision's text",
    "a revision's summary",
    "a revision's user",
    "a record's text",
    "a record's summary",
    "a record's user",
    "a block's reason",
    "a thread's post",
    "a deleted page's record",
    "an exported deleted entity",
];
/// What only a holder of `deletedhistory` is given of a deleted page, whatever its groups.
const HISTORY: &[&str] = &["a deleted page's revisions", "a deleted page's rows"];
/// What the suppression group's hidings withhold.
const SUPPRESSION: &[&str] = &[
    "a suppressed revision's text",
    "a suppressed record's text",
    "a suppression's event",
    "a hidden name",
    "a streamed suppression",
    "a streamed hidden name",
    "an exported hidden name",
];

/// Where each hidden thing is read.
struct Planted {
    /// The revision whose text, summary and user are hidden, and its record.
    held: u64,
    record: (u64, u64),
    /// The revision whose text is suppressed, and its record.
    suppressed: u64,
    suppressed_record: (u64, u64),
    thread: u64,
    /// The deleted page, and the record of its one revision.
    gone: u64,
    gone_record: (u64, u64),
    /// The deleted entity.
    withdrawn: String,
    /// The account whose name is hidden, by its key, as a record's attestation has it.
    nameless: String,
}

async fn plant(alice: &mut Client, token: &str) -> Planted {
    let t = enc(token);
    save(alice, token, "Project:Who", "Clean start.").await;
    let from = at(&alice.router, [192, 0, 2, 2]);
    let mut writer = account(&from, WRITER, "writer-secret-1234").await;
    let wt = enc(&writer.csrf().await);
    let r = writer
        .api_post(&format!(
            "action=edit&title=Project:Who&text={TEXT}&summary={SUMMARY}&token={wt}"
        ))
        .await;
    let held = ok(&r)["edit"]["newrevid"].as_u64().expect("a revision");
    let suppressed = save(alice, token, "Project:Who", SUPPRESSED).await;
    save(alice, token, "Project:Who", "Clean end.").await;
    let gone_rev = save(alice, token, "Project:Gone", GONE).await;
    let gone = alice
        .api("action=query&prop=info&titles=Project:Gone")
        .await["query"]["pages"][0]["pageid"]
        .as_u64()
        .expect("the page to delete");
    let who =
        alice.api("action=query&prop=info&titles=Project:Who").await["query"]["pages"][0]["pageid"]
            .as_u64()
            .expect("the page to talk on");
    let r = alice
        .rest(
            "POST",
            "/thread",
            Some(
                json!({"target": {"kind": "page", "id": who}, "subject": "A subject",
                       "text": POST, "token": token}),
            ),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let thread = r.body["thread"].as_u64().expect("a thread");
    let post = r.body["revid"].as_u64().expect("its post");
    let withdrawn = item(alice, WITHDRAWN, &t).await;
    let planted = Planted {
        held,
        record: record_of(alice, held).await,
        suppressed,
        suppressed_record: record_of(alice, suppressed).await,
        thread,
        gone,
        gone_record: record_of(alice, gone_rev).await,
        withdrawn: withdrawn.clone(),
        nameless: String::new(),
    };
    let from = at(&alice.router, [192, 0, 2, 1]);
    let _blocked = account(&from, "Whoblocked", "blocked-secret-1234").await;
    let mut nameless = account(&from, NAMELESS, "nameless-secret-1234").await;
    let nt = nameless.csrf().await;
    save(&mut nameless, &nt, "Project:Signed", "Signed.").await;
    save(alice, token, "Project:Signed", "Signed twice.").await;
    let r = alice
        .api_post(&format!(
            "action=block&user=Whoblocked&reason={REASON}&token={t}"
        ))
        .await;
    let event = ok(&r)["block"]["id"].as_u64().expect("the block's log ID");
    for hide in [
        format!("type=revision&ids={held}&hide=content%7Ccomment%7Cuser"),
        format!("type=revision&ids={post}&hide=content"),
        format!("type=logging&ids={event}&hide=comment"),
        format!("type=revision&ids={suppressed}&hide=content&suppress=yes"),
    ] {
        let r = alice
            .api_post(&format!("action=revisiondelete&{hide}&token={t}"))
            .await;
        assert_eq!(r["revisiondelete"]["items"][0]["status"], "Success", "{r}");
    }
    for title in ["Project:Gone".to_string(), format!("Item:{withdrawn}")] {
        let r = alice
            .api_post(&format!("action=delete&title={}&token={t}", enc(&title)))
            .await;
        ok(&r);
    }
    let r = alice
        .api_post(&format!(
            "action=block&user={NAMELESS}&expiry=infinite&hidename=1&token={t}"
        ))
        .await;
    ok(&r);
    planted
}

/// Everything hidden that `c` is told, by the names of [`HIDDEN`], [`HISTORY`] and
/// [`SUPPRESSION`].
async fn told(app: &App, c: &mut Client, p: &Planted) -> BTreeSet<&'static str> {
    let mut out = BTreeSet::new();
    let mut note = |what: &'static str, told: bool| {
        if told {
            out.insert(what);
        }
    };
    let says = |v: &Value, word: &str| v.to_string().to_lowercase().contains(&word.to_lowercase());
    let of = |rev: u64| {
        format!(
            "action=query&prop=revisions&revids={rev}&rvslots=main\
             &rvprop=ids%7Cuser%7Ccomment%7Ccontent"
        )
    };
    let r = c.api(&of(p.held)).await;
    let row = &r["query"]["pages"][0]["revisions"][0];
    assert_eq!(row["texthidden"], true, "{r}");
    note("a revision's text", says(&r, TEXT));
    note("a revision's summary", says(&r, SUMMARY));
    note("a revision's user", says(&r, WRITER));
    let r = record(c, p.record).await;
    note("a record's text", says(&r, TEXT));
    note("a record's summary", says(&r, SUMMARY));
    // The attestation names the account by its key.
    note("a record's user", r["parts"][2]["state"] == "hidden");
    let r = c.api("action=query&list=blocks&bkusers=Whoblocked").await;
    assert_eq!(
        r["query"]["blocks"][0]["ts-reason-hidden"], true,
        "the block is listed: {r}"
    );
    note("a block's reason", says(&r, REASON));
    let r = c.rest("GET", &format!("/thread/{}", p.thread), None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["posts"][0]["texthidden"], true, "{}", r.body);
    note("a thread's post", says(&r.body, POST));
    let r = record(c, p.gone_record).await;
    note("a deleted page's record", says(&r, GONE));
    let r = c
        .api(
            "action=query&prop=deletedrevisions&titles=Project:Gone&drvprop=ids%7Ccontent\
             &drvslots=main",
        )
        .await;
    note("a deleted page's revisions", says(&r, GONE));
    let r = c
        .rest("GET", &format!("/activity?target=page%3A{}", p.gone), None)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    note(
        "a deleted page's rows",
        r.body["rows"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|r| !r["revid"].is_null())),
    );
    let r = c.api(&of(p.suppressed)).await;
    note("a suppressed revision's text", says(&r, SUPPRESSED));
    let r = record(c, p.suppressed_record).await;
    note("a suppressed record's text", says(&r, SUPPRESSED));
    let r = c
        .api("action=query&list=logevents&letype=suppress&lelimit=10")
        .await;
    note(
        "a suppression's event",
        r["query"]["logevents"]
            .as_array()
            .is_some_and(|e| !e.is_empty()),
    );
    let r = c.rest("GET", &format!("/actor/{NAMELESS}"), None).await;
    note("a hidden name", r.status == StatusCode::OK);
    let rows = streamed(c).await;
    let row = |what: &dyn Fn(&Value) -> bool| rows.iter().any(what);
    let gone = p.gone.to_string();
    // A stream of everything gives it to nobody, whatever they may read elsewhere.
    note(
        "a streamed row of a deleted page",
        row(&|r| r["target"]["id"] == gone && !r["revid"].is_null()),
    );
    note(
        "a streamed suppression",
        row(&|r| r["log"]["type"] == "suppress"),
    );
    note("a streamed hidden name", row(&|r| says(r, NAMELESS)));
    let file = exported(app, c, p).await;
    note("an exported deleted entity", says(&file, WITHDRAWN));
    note("an exported hidden name", says(&file, &p.nameless));
    out
}

/// Every row `GET /activity/stream` sends `c` of what is in the feed already: it is asked
/// to resume from before the first record.
pub(super) async fn streamed(c: &mut Client) -> Vec<Value> {
    let mut req = Request::builder()
        .uri(format!("{REST}/activity/stream?from=%7B%7D"))
        .header(header::HOST, HOST);
    if let Some(cookie) = &c.cookie {
        req = req.header(header::COOKIE, format!("triplespace_session={cookie}"));
    }
    let mut req = req.body(Body::empty()).unwrap();
    req.extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([203, 0, 113, 9], 50000))));
    let response = c.router.clone().oneshot(req).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body();
    let mut text = String::new();
    // The rows there are come in one read, so the stream is quiet once they are sent.
    loop {
        let begun = text.contains("event: change");
        let wait = std::time::Duration::from_millis(if begun { 1500 } else { 60_000 });
        match tokio::time::timeout(wait, body.frame()).await {
            Ok(Some(Ok(frame))) => {
                if let Some(data) = frame.data_ref() {
                    text.push_str(&String::from_utf8_lossy(data));
                }
            }
            Ok(_) => break,
            Err(_) => {
                assert!(begun, "the stream sent no row: {text}");
                break;
            }
        }
    }
    text.lines()
        .filter_map(|l| l.strip_prefix("data: "))
        .filter_map(|d| serde_json::from_str(d).ok())
        .collect()
}

/// The file of an export `c` has queued and a runner has written, whole: the deleted entity
/// and the page a hidden account wrote on. Null for one who has no account, whose export
/// is not queued.
async fn exported(app: &App, c: &mut Client, p: &Planted) -> Value {
    let Some(job) = queue_export(c, p).await else {
        return Value::Null;
    };
    run_export(app).await;
    let r = c.rest("GET", &format!("/export/{job}"), None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(r.body.to_string().contains("Signed twice."), "{}", r.body);
    r.body
}

/// How a fetch of an export's file ended: its status, and the refusal's code.
async fn fetched(c: &mut Client, job: u64) -> (StatusCode, Value) {
    let r = c.rest("GET", &format!("/export/{job}"), None).await;
    (r.status, r.body["code"].clone())
}

/// Asks for the export of [`exported`]: over `export.sync_revisions` as the test has set
/// it, so queued. `None` for one who has no account.
async fn queue_export(c: &mut Client, p: &Planted) -> Option<u64> {
    let token = c.csrf().await;
    let r = c
        .rest(
            "POST",
            "/export",
            Some(json!({
                "format": "records",
                "pages": [format!("Item:{}", p.withdrawn), "Project:Signed"],
                "history": true,
                "token": token,
            })),
        )
        .await;
    if r.status == StatusCode::PAYLOAD_TOO_LARGE {
        return None;
    }
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);
    r.body["job"].as_u64()
}

/// A runner's pass over the export jobs.
async fn run_export(app: &App) {
    use triplespace_api_ingest::jobs;
    let runner = jobs::Runner::only("exports").with_work(
        jobs::Kind::Export,
        triplespace_api_rest::export_job::export_work(app.clone()),
    );
    let ran = Box::pin(jobs::run_once(
        app.store(),
        app.pipeline(),
        &runner,
        triplespace_cli::common::now,
    ))
    .await
    .expect("the pass")
    .expect("an export waited");
    assert_eq!(ran.error, None);
}

/// Signs what the log holds: an export of records leaves out what no checkpoint covers.
pub(super) async fn signed(database: &str) {
    triplespace_cli::log_bundle::checkpoint(&triplespace_cli::log_bundle::Checkpoint {
        database: database.to_string(),
        key_file: key_file(database),
        tenant: None,
        take_over: false,
    })
    .await
    .expect("a checkpoint");
}

/// A blob store for the files of export jobs, in a directory of the test's own.
pub(super) fn keep_files(app: &App, database: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "tswho-{}-{}",
        database.rsplit('/').next().unwrap(),
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    app.set_blobs(scatter_blob::BlobStore::filesystem(&dir).unwrap());
    dir
}

/// A record as `GET /record` answers it.
async fn record(c: &mut Client, at: (u64, u64)) -> Value {
    let r = c
        .rest("GET", &format!("/record/{}/{}", at.0, at.1), None)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    r.body
}

/// The router with `with` applied to each request before it is answered.
fn changed(
    router: &Router,
    with: impl Fn(&mut Request<Body>) + Clone + Send + Sync + 'static,
) -> Router {
    router.clone().layer(tower::util::MapRequestLayer::new(
        move |mut r: Request<Body>| {
            with(&mut r);
            r
        },
    ))
}

/// The router for requests from this address: an account made through it counts against
/// that address' share of the day.
fn at(router: &Router, address: [u8; 4]) -> Router {
    changed(router, move |r| {
        r.extensions_mut()
            .insert(ConnectInfo(SocketAddr::from((address, 50000))));
    })
}

/// An account's subsidiary in `groups`, with a key of each of `grants`: for each, a client
/// that sends the key and one that logged in with it as a bot password (07 §5.2).
async fn keyed(
    app: &App,
    operator: &mut Client,
    name: &str,
    groups: &[&str],
    grants: &[(&str, &[&str])],
) -> Vec<(Client, Client)> {
    let token = operator.csrf().await;
    let r = operator
        .rest(
            "POST",
            "/account/subsidiaries",
            Some(json!({"name": name, "token": token})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    for g in groups {
        grant(app, name, g).await;
    }
    let mut out = Vec::new();
    for (label, grants) in grants {
        let r = operator
            .rest(
                "POST",
                &format!("/account/subsidiaries/{name}/keys"),
                Some(json!({"label": label, "grants": grants, "token": token})),
            )
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
        let issued = &r.body["issued"];
        let bearer = format!("Bearer {}", issued["bearer"].as_str().expect("the key"));
        let by_key = Client {
            router: changed(&operator.router, move |r| {
                r.headers_mut()
                    .insert(header::AUTHORIZATION, bearer.parse().unwrap());
            }),
            cookie: None,
        };
        let mut by_password = Client {
            router: operator.router.clone(),
            cookie: None,
        };
        let t = by_password
            .api("action=query&meta=tokens&type=login")
            .await["query"]["tokens"]["logintoken"]
            .as_str()
            .expect("a login token")
            .to_string();
        let r = by_password
            .api_post(&format!(
                "action=login&lgname={}&lgpassword={}&lgtoken={}",
                enc(issued["login"].as_str().unwrap()),
                enc(issued["secret"].as_str().unwrap()),
                enc(&t)
            ))
            .await;
        assert_eq!(r["login"]["result"], "Success", "{r}");
        out.push((by_key, by_password));
    }
    out
}

/// 09 §6.3; 07 §5.3; 0126 A72: a hidden part, a deleted page's record, a suppression's
/// event and a hidden name are given to a full session of a member of the group the hiding
/// names, whatever that group holds by itself, and to a credential of such a member only
/// with `viewdeleted`; what is suppressed is given to no credential. A block that leaves
/// nothing but `read` takes the reading away, the account's own, its operator's and that of
/// the address alike, and one that stops edits does not. Every read asks the same.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn a_hidden_part_is_not_given_past_a_block_or_a_credentials_grants() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, mut anon) = moderated("whoreads").await;
    let files = keep_files(&app, &database);
    let mut p = plant(&mut alice, &token).await;
    p.nameless = direct(&database)
        .await
        .query_one(
            "SELECT actor_key FROM view.actor WHERE tenant = $1 AND name = $2",
            &[&TENANT, &NAMELESS],
        )
        .await
        .unwrap()
        .get(0);
    signed(&database).await;
    // Over this many revisions an export is a job (21 §4.2).
    set_setting(&database, "export.sync_revisions", "1").await;
    let from = at(&alice.router, [192, 0, 2, 3]);
    let mut reader = account(&from, "Whoreader", "reader-secret-1234").await;
    let mut keeper = account(&from, "Whokeeper", "keeper-secret-1234").await;
    grant(&app, "Whokeeper", "sysop").await;
    let mut warden = account(&from, "Whowarden", "warden-secret-1234").await;
    grant(&app, "Whowarden", "sysop").await;
    grant(&app, "Whowarden", "suppress").await;
    // A member of a group that includes the deletion group and holds no permission.
    let mut auditor = account(&from, "Whoauditor", "auditor-secret-1234").await;
    grant(&app, "Whoauditor", "read-all").await;
    // One that no block on an address spares, as it spares a `sysop`.
    let mut censor = account(&from, "Whocensor", "censor-secret-1234").await;
    grant(&app, "Whocensor", "suppress").await;
    let mut keys = keyed(
        &app,
        &mut warden,
        "Whobot",
        &["sysop", "suppress"],
        &[("basic", &[]), ("viewing", &["viewdeleted"])],
    )
    .await
    .into_iter();
    let (mut basic, mut basic_login) = keys.next().expect("the basic key");
    let (mut viewing, mut viewing_login) = keys.next().expect("the key with viewdeleted");

    let nothing: BTreeSet<&str> = BTreeSet::new();
    let hidden: BTreeSet<&str> = HIDDEN.iter().copied().collect();
    let deleted: BTreeSet<&str> = HIDDEN.iter().chain(HISTORY).copied().collect();
    let all: BTreeSet<&str> = HIDDEN
        .iter()
        .chain(HISTORY)
        .chain(SUPPRESSION)
        .copied()
        .collect();
    let mut wrong = Vec::new();
    for (who, c, expected) in [
        ("no account", &mut anon, &nothing),
        ("an account", &mut reader, &nothing),
        ("a session of the deletion group", &mut keeper, &deleted),
        ("a session of both groups", &mut warden, &all),
        (
            "a session of a group that includes it",
            &mut auditor,
            &hidden,
        ),
        ("a key with `basic`", &mut basic, &nothing),
        ("a bot password with `basic`", &mut basic_login, &nothing),
        ("a key with `viewdeleted`", &mut viewing, &deleted),
        (
            "a bot password with `viewdeleted`",
            &mut viewing_login,
            &deleted,
        ),
    ] {
        let given = told(&app, c, &p).await;
        if given != *expected {
            wrong.push(format!(
                "{who}: given beside what it should be {:?}, not given {:?}",
                given.difference(expected).collect::<Vec<_>>(),
                expected.difference(&given).collect::<Vec<_>>()
            ));
        }
    }

    // A block that stops edits leaves the reading, as it leaves `prop=deletedrevisions`.
    let t = enc(&token);
    let block = |how: &str| format!("action=block&reblock=1&{how}&token={t}");
    ok(&alice.api_post(&block("user=Whokeeper")).await);
    let given = told(&app, &mut keeper, &p).await;
    if given != deleted {
        wrong.push(format!("blocked from edits: {given:?}"));
    }
    // One that leaves nothing but `read` takes it, from the account and its subsidiary.
    ok(&alice
        .api_post(&block("user=Whowarden&tsallbutread=1"))
        .await);
    for (who, c) in [
        ("a blocked session", &mut warden),
        ("a key whose operator is blocked", &mut viewing),
    ] {
        let given = told(&app, c, &p).await;
        if !given.is_empty() {
            wrong.push(format!("{who}: {given:?}"));
        }
    }
    // And so does one on the address, for an account it holds, and for as long as a stream
    // is open and not for its first event alone.
    let given = told(&app, &mut censor, &p).await;
    if !given.contains("a streamed suppression") {
        wrong.push(format!("the suppression group alone: {given:?}"));
    }
    ok(&alice
        .api_post(&block("user=198.51.100.7&tsallbutread=1"))
        .await);
    for (who, cookie) in [
        ("the auditor", &auditor.cookie),
        ("the censor", &censor.cookie),
    ] {
        let mut away = Client {
            router: at(&alice.router, [198, 51, 100, 7]),
            cookie: cookie.clone(),
        };
        let given = told(&app, &mut away, &p).await;
        if !given.is_empty() {
            wrong.push(format!("{who} from a blocked address: {given:?}"));
        }
    }
    let _ = std::fs::remove_dir_all(&files);
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// 16 §5.2; 09 §6.3; 0126 A73: an event about an account whose user or comment is hidden
/// is notified to nobody. Hiding it takes the notification from the account's inbox;
/// addressing that comes to the event after the hiding, as one that is behind does,
/// delivers nothing; and an item that stands in an inbox all the same is not told when the
/// inbox is read, nor counted. Shown again, it is told.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn a_hidden_event_is_notified_to_nobody() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, _anon) = moderated("whonotified").await;
    let t = enc(&token);
    let mut bob = account(&alice.router, "Bob", "bob-secret-1234").await;
    let told = async |c: &mut Client| -> (Vec<(String, String)>, Value) {
        let r = c
            .api("action=query&meta=notifications&notprop=list%7Ccount&notlimit=50")
            .await;
        let of = &r["query"]["notifications"];
        let mut list: Vec<(String, String)> = of["list"]
            .as_array()
            .unwrap_or_else(|| panic!("{r}"))
            .iter()
            .map(|n| {
                (
                    n["type"].as_str().unwrap_or_default().to_string(),
                    n["agent"]["name"].as_str().unwrap_or_default().to_string(),
                )
            })
            .collect();
        list.sort();
        (list, of["rawcount"].clone())
    };
    let r = alice
        .api_post(&format!("action=block&user=Bob&reason=Told&token={t}"))
        .await;
    let block = ok(&r)["block"]["id"].as_u64().expect("the block's log ID");
    let rights = alice
        .api("action=query&meta=tokens&type=userrights")
        .await["query"]["tokens"]["userrightstoken"]
        .as_str()
        .expect("a token")
        .to_string();
    let r = alice
        .api_post(&format!(
            "action=userrights&user=Bob&add=bot&reason=Told&token={}",
            enc(&rights)
        ))
        .await;
    ok(&r);
    let l = alice
        .api("action=query&list=logevents&letype=rights&leprop=ids&lelimit=1")
        .await;
    let member = l["query"]["logevents"][0]["logid"]
        .as_u64()
        .expect("the membership's log ID");
    app.catch_up_async().await.expect("addressing");
    let (whole, counted) = told(&mut bob).await;
    assert_eq!(whole.len(), 2, "{whole:?}");
    assert!(whole.iter().all(|(_, by)| by == "Alice"), "{whole:?}");
    assert_eq!(counted, 2);

    let db = direct(&database).await;
    db.batch_execute("CREATE TABLE public.kept AS SELECT * FROM private.inbox")
        .await
        .unwrap();
    for (event, part) in [(block, "user"), (member, "comment")] {
        let r = alice
            .api_post(&format!(
                "action=revisiondelete&type=logging&ids={event}&hide={part}&token={t}"
            ))
            .await;
        assert_eq!(r["revisiondelete"]["items"][0]["status"], "Success", "{r}");
    }
    drain(&database).await;
    app.catch_up_async().await.expect("the purge");
    assert_eq!(told(&mut bob).await, (Vec::new(), json!(0)), "purged");

    // Addressing that has not come to the events yet when they are hidden.
    let behind = db
        .execute(
            "UPDATE ops.projection_state SET applied_offset = 0
             WHERE projection = 'addressing' AND partition IN
                   (SELECT partition FROM log.partition WHERE tenant = $1 AND name = 'actors')",
            &[&TENANT],
        )
        .await
        .unwrap();
    assert_eq!(behind, 1);
    app.catch_up_async().await.expect("addressing again");
    let held: i64 = db
        .query_one(
            "SELECT count(*) FROM private.inbox i
             JOIN view.activity a ON a.partition = i.partition AND a.\"offset\" = i.\"offset\"
             WHERE a.tenant = $1 AND a.logid = ANY($2)",
            &[
                &TENANT,
                &[block, member]
                    .map(|id| i64::try_from(id).unwrap())
                    .to_vec(),
            ],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(
        told(&mut bob).await,
        (Vec::new(), json!(0)),
        "not delivered"
    );
    assert_eq!(held, 0, "no inbox holds one");

    // One that an inbox holds all the same.
    db.batch_execute(
        "DELETE FROM private.inbox;
         INSERT INTO private.inbox OVERRIDING SYSTEM VALUE SELECT * FROM public.kept",
    )
    .await
    .unwrap();
    assert_eq!(told(&mut bob).await, (Vec::new(), json!(0)), "not told");
    for (event, part) in [(block, "user"), (member, "comment")] {
        let r = alice
            .api_post(&format!(
                "action=revisiondelete&type=logging&ids={event}&show={part}&token={t}"
            ))
            .await;
        assert_eq!(r["revisiondelete"]["items"][0]["status"], "Success", "{r}");
    }
    assert_eq!(
        told(&mut bob).await,
        (whole.clone(), json!(2)),
        "shown again"
    );

    // More of what is withheld than a count reads at once, and newer than what is not (0126
    // A79): the count is of what the list shows.
    let r = alice
        .api_post(&format!(
            "action=revisiondelete&type=logging&ids={block}&hide=user&token={t}"
        ))
        .await;
    assert_eq!(r["revisiondelete"]["items"][0]["status"], "Success", "{r}");
    // Once the purge has come to it: what is put there afterwards stays for the read to
    // withhold.
    let of_the_block = async || -> i64 {
        db.query_one(
            "SELECT count(*) FROM private.inbox i
             JOIN view.activity a ON a.partition = i.partition AND a.\"offset\" = i.\"offset\"
             WHERE a.tenant = $1 AND a.logid = $2",
            &[&TENANT, &i64::try_from(block).unwrap()],
        )
        .await
        .unwrap()
        .get(0)
    };
    for _ in 0..200 {
        app.catch_up_async().await.expect("the purge");
        if of_the_block().await == 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(of_the_block().await, 0, "purged again");
    let copies = db
        .execute(
            "INSERT INTO private.inbox
                    (actor_key, partition, \"offset\", reason, target_kind, target_id, published)
             SELECT k.actor_key, k.partition, k.\"offset\", 'copy ' || n, k.target_kind,
                    k.target_id, now() + make_interval(secs => n)
             FROM public.kept k
             JOIN view.activity a ON a.partition = k.partition AND a.\"offset\" = k.\"offset\"
             CROSS JOIN generate_series(1, 250) n
             WHERE a.tenant = $1 AND a.logid = $2",
            &[&TENANT, &i64::try_from(block).unwrap()],
        )
        .await
        .unwrap();
    assert_eq!(copies, 250);
    let (list, count) = told(&mut bob).await;
    assert_eq!((list.len(), count), (1, json!(1)), "{list:?}");
    assert!(whole.contains(&list[0]), "{list:?}");
    assert_eq!(of_the_block().await, 250, "withheld by the read alone");
}

/// 09 §9.5; 21 §4.2; 0126 A78: the file of an export holds what was left to the request that
/// asked for it, and is given to a request that is left as much, so not to a narrower
/// credential of the same account, nor to one a block has narrowed since. A file with nothing
/// beside it to say what it was made with, as one written before that was kept, is given only
/// where the account's own full reading is left; and a job queued before then reads what every
/// credential does.
#[tokio::test(flavor = "multi_thread")]
async fn an_exports_file_is_given_to_nobody_who_reads_less_than_it_holds() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, _anon) = moderated("whofetches").await;
    let files = keep_files(&app, &database);
    let p = plant(&mut alice, &token).await;
    signed(&database).await;
    set_setting(&database, "export.sync_revisions", "1").await;
    let from = at(&alice.router, [192, 0, 2, 3]);
    let mut warden = account(&from, "Whowarden", "warden-secret-1234").await;
    grant(&app, "Whowarden", "sysop").await;
    let mut keys = keyed(
        &app,
        &mut warden,
        "Whobot",
        &["sysop"],
        &[("basic", &[]), ("viewing", &["viewdeleted"])],
    )
    .await
    .into_iter();
    let (mut basic, _) = keys.next().expect("the basic key");
    let (mut viewing, _) = keys.next().expect("the key with viewdeleted");
    let refused = (StatusCode::FORBIDDEN, json!("export-reads-more"));
    let given = (StatusCode::OK, Value::Null);

    let wide = queue_export(&mut viewing, &p).await.expect("a job");
    run_export(&app).await;
    let narrow = queue_export(&mut basic, &p).await.expect("a job");
    run_export(&app).await;
    assert_eq!(fetched(&mut basic, wide).await, refused, "the wider file");
    assert_eq!(fetched(&mut viewing, wide).await, given, "its own");
    assert_eq!(fetched(&mut viewing, narrow).await, given, "the narrower");
    assert_eq!(fetched(&mut basic, narrow).await, given, "its own");

    // What says who may be given a file is gone, or was never written.
    let beside = files.join(TENANT).join("job").join(narrow.to_string());
    let beside = beside.join("reader.json");
    assert!(beside.exists(), "{}", beside.display());
    std::fs::remove_file(&beside).unwrap();
    assert_eq!(
        fetched(&mut basic, narrow).await,
        refused,
        "it says nothing"
    );
    let own = queue_export(&mut warden, &p).await.expect("a job");
    run_export(&app).await;
    std::fs::remove_file(
        files
            .join(TENANT)
            .join("job")
            .join(own.to_string())
            .join("reader.json"),
    )
    .unwrap();
    assert_eq!(fetched(&mut warden, own).await, given, "a full session");

    // Queued before a job kept what its credential left.
    let old = queue_export(&mut viewing, &p).await.expect("a job");
    let held = direct(&database)
        .await
        .execute("UPDATE ops.job_queue SET authority = NULL", &[])
        .await
        .unwrap();
    assert_eq!(held, 1);
    run_export(&app).await;
    let r = viewing.rest("GET", &format!("/export/{old}"), None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(r.body.to_string().contains("Signed twice."), "{}", r.body);
    assert!(!r.body.to_string().contains(WITHDRAWN), "{}", r.body);

    // A block since the file was made takes the reading, and the file with it.
    ok(&alice
        .api_post(&format!(
            "action=block&user=Whobot&tsallbutread=1&token={}",
            enc(&token)
        ))
        .await);
    assert_eq!(fetched(&mut viewing, wide).await, refused, "blocked since");
    let _ = std::fs::remove_dir_all(&files);
}

/// The jobs a key asks for, by what was done and what each left as it was.
struct Asked<'a> {
    app: &'a App,
    /// Who reads what a revert came to.
    reader: Client,
    batch: u64,
}

impl Asked<'_> {
    /// Asks for the batch's revert with the key, runs it, and gives how many records it took
    /// back and why the rest were left.
    async fn revert(&mut self, key: &mut Client) -> (u64, Vec<String>) {
        let revert = asks_revert(key, self.batch).await;
        run_job(self.app).await;
        reverted(&mut self.reader, revert).await
    }

    /// Asks for the Nuke of Bob with the key and runs it: how many were deleted, how many
    /// rolled back, and why the rest were left.
    async fn nuke(&mut self, key: &mut Client) -> (u64, u64, Vec<String>) {
        let r = key
            .rest("POST", "/nuke", Some(json!({"target": "Bob"})))
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        let job = r.body["job"].as_u64().expect("a job");
        run_job(self.app).await;
        let r = self.reader.rest("GET", &format!("/jobs/{job}"), None).await;
        let n = &r.body["counts"]["nuke"];
        let left = n["left"].as_array().unwrap_or_else(|| panic!("{}", r.body));
        (
            n["deleted"].as_u64().unwrap(),
            n["rolled_back"].as_u64().unwrap(),
            left.iter()
                .map(|l| l["reason"].as_str().unwrap().to_string())
                .collect(),
        )
    }
}

/// 09 §9.5; 07 §5.3; 0126 A78: a revert and a Nuke that a key asked for do what the key's
/// grants allow and no more, whatever the account holds: each edit, move, deletion and
/// undeletion needs the right it needs when it is asked for by itself. A full session is held
/// to its account alone, and moves no page back with `ts-revertjob` and no `move` (0104 A25).
/// A right the account lost while the job waited is lost to the job, and
/// one queued before jobs kept what their credential left does nothing and says so.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn a_queued_job_does_no_more_than_its_key_allows() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, _anon) = moderated("whoacts").await;
    let t = enc(&token);
    let from = at(&alice.router, [192, 0, 2, 3]);
    let mut warden = account(&from, "Whowarden", "warden-secret-1234").await;
    grant(&app, "Whowarden", "sysop").await;
    let mut bob = account(&from, "Bob", "bob-secret-1234").await;
    let bobs = bob.csrf().await;
    let mut keys = keyed(
        &app,
        &mut warden,
        "Whobot",
        // Every right, `move` among them, which a subsidiary has from no other group.
        &["owner"],
        &[
            ("nothing", &["ts-jobs"]),
            ("edits", &["ts-jobs", "editpage"]),
            ("moves", &["ts-jobs", "createeditmovepage"]),
            ("deletes", &["ts-jobs", "delete"]),
            ("rolls", &["delete", "editpage", "rollback"]),
        ],
    )
    .await
    .into_iter()
    .map(|(key, _)| key);
    let mut key = || keys.next().expect("a key");
    let (mut nothing, mut edits, mut moves) = (key(), key(), key());
    let (mut deletes, mut rolls) = (key(), key());

    // A batch with one record of each kind a revert takes back.
    save(&mut alice, &token, "Project:Edited", "Before.").await;
    save(&mut alice, &token, "Project:Moving", "Moving.").await;
    save(&mut alice, &token, "Project:Doomed", "Doomed.").await;
    let changed_item = item(&mut alice, "Before", &t).await;
    let doomed_item = item(&mut alice, "Doomed", &t).await;
    let mut batch = None;
    for act in [
        "action=edit&title=Project:Edited&text=After.".to_string(),
        format!("action=wbsetlabel&id={changed_item}&language=en&value=After"),
        "action=edit&title=Project:Made&text=Made.".to_string(),
        "action=move&from=Project:Moving&to=Project:Moved&noredirect=1".to_string(),
        "action=delete&title=Project:Doomed".to_string(),
        format!("action=delete&title=Item:{doomed_item}"),
    ] {
        let r = alice
            .api_post(&format!("{act}&batch=sweep&token={t}"))
            .await;
        assert!(r.get("error").is_none(), "{act}: {r}");
        batch = batch.or(r["batch"].as_u64());
    }
    close(&mut alice, &token, batch.expect("the batch's job")).await;
    let mut asked = Asked {
        app: &app,
        reader: again(&alice),
        batch: batch.expect("the batch's job"),
    };
    let needs = |what: &str, right: &str| format!("{what} needs the \"{right}\" right");
    let since = || "changed since the job".to_string();
    let undeleting = || needs("undeleting", "undelete");

    assert_eq!(
        asked.revert(&mut nothing).await,
        (
            0,
            vec![
                undeleting(),
                undeleting(),
                needs("taking it back", "move"),
                needs("taking it back", "delete"),
                needs("taking it back", "edit"),
                needs("taking it back", "edit"),
            ]
        ),
        "`ts-jobs` alone"
    );
    assert_eq!(
        asked.revert(&mut edits).await,
        (
            2,
            vec![
                undeleting(),
                undeleting(),
                needs("taking it back", "move"),
                needs("taking it back", "delete"),
            ]
        ),
        "with the edits"
    );
    assert_eq!(
        asked.revert(&mut moves).await,
        (
            1,
            vec![
                undeleting(),
                undeleting(),
                needs("taking it back", "delete"),
                since(),
                since(),
            ]
        ),
        "with the moves"
    );
    assert_eq!(
        asked.revert(&mut deletes).await,
        (
            3,
            vec!["moved again since the job".to_string(), since(), since()]
        ),
        "with the deletions"
    );
    let e = alice
        .api(&format!("action=wbgetentities&ids={doomed_item}"))
        .await;
    assert_eq!(
        e["entities"][&doomed_item]["labels"]["en"]["value"], "Doomed",
        "{e}"
    );

    // A Nuke: a page of Bob's own, and his edits to what others made.
    save(&mut bob, &bobs, "Project:Edited", "Spam.").await;
    save(&mut bob, &bobs, "Project:Spam", "Spam.").await;
    let r = bob
        .api_post(&format!(
            "action=wbsetlabel&id={changed_item}&language=en&value=Spam&token={}",
            enc(&bobs)
        ))
        .await;
    assert_eq!(r["success"], 1, "{r}");
    assert_eq!(
        asked.nuke(&mut deletes).await,
        (
            1,
            0,
            vec![
                needs("rolling it back", "rollback"),
                needs("rolling it back", "rollback"),
            ]
        ),
        "with the deletions"
    );
    assert_eq!(
        asked.nuke(&mut rolls).await,
        (0, 2, vec!["already deleted".to_string()]),
        "with the rollbacks"
    );

    // What the account lost while the job waited, and what an older version queued.
    save(&mut alice, &token, "Project:Late", "Before.").await;
    let r = alice
        .api_post(&format!(
            "action=edit&title=Project:Late&text=After.&batch=late&token={t}"
        ))
        .await;
    let late = ok(&r)["batch"].as_u64().expect("the batch's job");
    close(&mut alice, &token, late).await;
    let db = direct(&database).await;
    for lost in [true, false] {
        let revert = asks_revert(&mut edits, late).await;
        if lost {
            let r = alice
                .api_post(&format!(
                    "action=block&user=Whobot&tsallbutread=1&token={t}"
                ))
                .await;
            ok(&r);
        } else {
            let n = db
                .execute("UPDATE ops.job_queue SET authority = NULL", &[])
                .await
                .unwrap();
            assert_eq!(n, 1);
        }
        let error = failed_job(&app).await;
        assert!(
            error.contains(if lost {
                "no longer holds the \"ts-revertjob\" right"
            } else {
                "submit it again"
            }),
            "{error}"
        );
        let r = alice.rest("GET", &format!("/jobs/{revert}"), None).await;
        assert_eq!(r.body["status"], "failed", "{}", r.body);
        if lost {
            let r = alice
                .api_post(&format!("action=unblock&user=Whobot&token={t}"))
                .await;
            ok(&r);
        }
    }
    let mut keeper = again(&warden);
    let csrf = keeper.csrf().await;
    let revert = ask_revert(&mut keeper, &csrf, late).await;
    run_job(&app).await;
    assert_eq!(
        reverted(&mut asked.reader, revert).await,
        (1, Vec::new()),
        "a session"
    );

    // In a session too, one who may revert jobs and may not move a page moves none back, and
    // the page stays where the job put it (0104 A25). The wiki gives `move` to nobody but its
    // administrators.
    for (group, permissions) in [
        ("reverters", json!(["ts-revertjob"])),
        ("autoconfirmed", json!(["upload"])),
    ] {
        let r = alice
            .rest(
                "PUT",
                &format!("/group/{group}"),
                Some(json!({"permissions": permissions, "token": token})),
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{group}: {}", r.body);
    }
    grant(&app, "Bob", "reverters").await;
    let r = bob.api("action=query&meta=userinfo&uiprop=rights").await;
    let rights = r["query"]["userinfo"]["rights"].to_string();
    assert!(
        rights.contains("\"ts-revertjob\"") && !rights.contains("\"move\""),
        "{rights}"
    );
    let r = alice
        .api_post(&format!(
            "action=move&from=Project:Late&to=Project:Later&noredirect=1&batch=later&token={t}"
        ))
        .await;
    let later = r["batch"]
        .as_u64()
        .unwrap_or_else(|| panic!("the batch's job: {r}"));
    let r = alice
        .api_post(&format!(
            "action=edit&title=Project:Linked&text=linked&token={t}"
        ))
        .await;
    ok(&r);
    let r = alice
        .api_post(&format!(
            "action=move&from=Project:Linked&to=Project:Linked on&batch=later&token={t}"
        ))
        .await;
    ok(&r);
    close(&mut alice, &token, later).await;
    let revert = ask_revert(&mut bob, &bobs, later).await;
    run_job(&app).await;
    let (count, mut left) = reverted(&mut asked.reader, revert).await;
    left.sort();
    assert_eq!(
        (count, left),
        (
            0,
            vec![
                "taking back the move that left it needs the \"move\" right".to_string(),
                "taking it back needs the \"move\" right".to_string(),
                "taking it back needs the \"move\" right".to_string(),
            ]
        ),
        "a session with no `move`"
    );
    // The redirect the move left stays with the move, so the old title still leads there.
    let r = bob
        .api("action=query&prop=info&redirects=1&titles=Project:Linked")
        .await;
    assert_eq!(
        r["query"]["pages"][0]["title"], "Library Base:Linked on",
        "the old title leads to the page: {r}"
    );

    // Given `move`, the same person takes it back.
    let r = alice
        .rest(
            "PUT",
            "/group/reverters",
            Some(json!({"permissions": ["ts-revertjob", "move"], "token": token})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let revert = ask_revert(&mut bob, &bobs, later).await;
    run_job(&app).await;
    assert_eq!(
        reverted(&mut asked.reader, revert).await,
        (3, Vec::new()),
        "a session with `move`"
    );
}

/// Closes a batch.
async fn close(c: &mut Client, token: &str, batch: u64) {
    let r = c
        .rest(
            "POST",
            &format!("/jobs/{batch}/close"),
            Some(json!({"token": token})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
}

/// Asks for a closed batch's revert with a key, which needs no token: the revert's job.
async fn asks_revert(key: &mut Client, batch: u64) -> u64 {
    let r = key
        .rest("POST", &format!("/jobs/{batch}/revert"), Some(json!({})))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    r.body["job"].as_u64().expect("the revert's job")
}

/// Runs the one job that waits, which is to fail: its error.
async fn failed_job(app: &App) -> String {
    triplespace_api_ingest::jobs::run_once(
        app.store(),
        app.pipeline(),
        &triplespace_api_ingest::jobs::Runner::new("runner test"),
        triplespace_cli::common::now,
    )
    .await
    .expect("the pass")
    .expect("a job waited")
    .error
    .expect("the job fails")
}

/// 09 §9.5 (0104 A26): a revert that gives a page back its content model asks
/// `editcontentmodel`, as the edit that changed it did. Where the person may not, the page
/// is left whole: a text the job wrote before it changed the model is not put back under the
/// new one. A page whose model the job changed and changed back is put back as it was, since
/// that changes no model.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn a_revert_gives_back_a_content_model_to_who_may_change_it() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (_database, app, mut alice, token, _anon) = moderated("whomodels").await;
    let t = enc(&token);
    let mut bob = account(&alice.router, "Bob", "bob-secret-1234").await;
    let bobs = bob.csrf().await;

    // Every registered user may change a content model until the wiki takes it from them.
    let g = alice
        .api("action=query&meta=siteinfo&siprop=usergroups")
        .await;
    let users: Vec<Value> = g["query"]["usergroups"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["name"] == "user")
        .and_then(|g| g["rights"].as_array())
        .unwrap_or_else(|| panic!("the group's rights: {g}"))
        .iter()
        .filter(|r| *r != "editcontentmodel")
        .cloned()
        .collect();
    let group = async |alice: &mut Client, name: &str, permissions: Value| {
        let r = alice
            .rest(
                "PUT",
                &format!("/group/{name}"),
                Some(json!({"permissions": permissions, "token": token})),
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{name}: {}", r.body);
    };
    group(&mut alice, "user", json!(users)).await;
    group(&mut alice, "reverters", json!(["ts-revertjob", "delete"])).await;
    grant(&app, "Bob", "reverters").await;
    let r = bob.api("action=query&meta=userinfo&uiprop=rights").await;
    let rights = r["query"]["userinfo"]["rights"].to_string();
    assert!(
        rights.contains("\"edit\"") && !rights.contains("\"editcontentmodel\""),
        "{rights}"
    );

    // One page edited and then given another model, one edited only, and one given another
    // model and its own again.
    for title in ["Project:Modelled", "Project:Plain", "Project:Returned"] {
        save(&mut alice, &token, title, "first").await;
    }
    let mut batch = None;
    for (title, text, model) in [
        ("Project:Modelled", "second", "wikitext"),
        ("Project:Modelled", r#"{"a": 1}"#, "json"),
        ("Project:Plain", "second", "wikitext"),
        ("Project:Returned", r#"{"a": 1}"#, "json"),
        ("Project:Returned", "third", "wikitext"),
    ] {
        let r = alice
            .api_post(&format!(
                "action=edit&title={title}&text={}&contentmodel={model}&batch=models&token={t}",
                enc(text)
            ))
            .await;
        assert_eq!(r["edit"]["result"], "Success", "{r}");
        batch = r["batch"].as_u64();
    }
    let batch = batch.expect("the batch's job");
    close(&mut alice, &token, batch).await;
    let shown = async |c: &mut Client, title: &str| {
        let r = c
            .api(&format!(
                "action=query&prop=revisions&rvprop=content|contentmodel&rvslots=main&titles={title}"
            ))
            .await;
        let slot = &r["query"]["pages"][0]["revisions"][0]["slots"]["main"];
        (
            slot["contentmodel"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
            slot["content"].as_str().unwrap_or_default().to_string(),
        )
    };
    let is = |model: &str, text: &str| (model.to_string(), text.to_string());
    let as_json = shown(&mut alice, "Project:Modelled").await;
    assert_eq!(as_json.0, "json");

    let refused = "taking it back needs the \"editcontentmodel\" right".to_string();
    let revert = ask_revert(&mut bob, &bobs, batch).await;
    run_job(&app).await;
    assert_eq!(
        reverted(&mut alice, revert).await,
        (2, vec![refused.clone(), refused.clone(), refused]),
        "who may not change a model"
    );
    assert_eq!(shown(&mut bob, "Project:Modelled").await, as_json);
    for title in ["Project:Plain", "Project:Returned"] {
        assert_eq!(
            shown(&mut bob, title).await,
            is("wikitext", "first"),
            "{title}"
        );
    }

    // Given the right, the same person takes the rest back; what the first revert wrote over
    // is changed since.
    group(
        &mut alice,
        "reverters",
        json!(["ts-revertjob", "delete", "editcontentmodel"]),
    )
    .await;
    let revert = ask_revert(&mut bob, &bobs, batch).await;
    run_job(&app).await;
    let (count, left) = reverted(&mut alice, revert).await;
    assert_eq!((count, left.len()), (2, 3), "{left:?}");
    assert_eq!(
        shown(&mut bob, "Project:Modelled").await,
        is("wikitext", "first")
    );
}

/// 09 §9.5 (0104 A24): a job's deletions and undeletions ask what `action=delete` and
/// `action=undelete` ask on the target, so that one restricted to a group is neither
/// deleted by a revert or a Nuke of someone outside it, nor undeleted; a page whose talk
/// page alone is restricted is left by a Nuke that would take the talk page too. The jobs
/// had asked for the right alone, whatever restricted the target.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn a_restriction_of_deletion_holds_against_a_job() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (_database, app, mut alice, token, mut anon) = moderated("whodeletes").await;
    let t = enc(&token);
    let mut warden = account(&alice.router, "Whowarden", "warden-secret-1234").await;
    grant(&app, "Whowarden", "sysop").await;
    let csrf = warden.csrf().await;
    let mut bob = account(&alice.router, "Bob", "bob-secret-1234").await;
    let bobs = bob.csrf().await;

    let restrict = async |c: &mut Client, target: String, right: &str| {
        let r = c
            .rest(
                "PUT",
                &format!("/acl/{target}"),
                Some(json!({"restrictions": {right: {"group": "suppress"}}, "token": token})),
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{target}: {}", r.body);
    };
    let page_of = async |c: &mut Client, title: &str| {
        let r = c
            .api(&format!("action=query&prop=info&titles={}", enc(title)))
            .await;
        r["query"]["pages"][0]["pageid"].as_u64()
    };

    save(&mut alice, &token, "Project:Doomed", "Doomed.").await;
    let doomed = page_of(&mut alice, "Project:Doomed").await.expect("a page");
    restrict(&mut alice, format!("page/{doomed}"), "undelete").await;
    let mut batch = None;
    let mut made_item = String::new();
    for act in [
        "action=edit&title=Project:Made&text=Made.".to_string(),
        format!(
            "action=wbeditentity&new=item&data={}",
            enc(r#"{"labels":{"en":{"language":"en","value":"Made"}}}"#)
        ),
        "action=delete&title=Project:Doomed".to_string(),
    ] {
        let r = alice
            .api_post(&format!("{act}&batch=sweep&token={t}"))
            .await;
        assert!(r.get("error").is_none(), "{act}: {r}");
        batch = batch.or(r["batch"].as_u64());
        if let Some(id) = r["entity"]["id"].as_str() {
            made_item = id.to_string();
        }
    }
    let batch = batch.expect("the batch's job");
    close(&mut alice, &token, batch).await;
    let made = page_of(&mut alice, "Project:Made").await.expect("a page");
    restrict(&mut alice, format!("page/{made}"), "delete").await;
    restrict(&mut alice, format!("entity/{made_item}"), "delete").await;

    let refused =
        |what: &str, right: &str| format!("{what} is refused by a restriction of \"{right}\"");
    let revert = ask_revert(&mut warden, &csrf, batch).await;
    run_job(&app).await;
    assert_eq!(
        reverted(&mut alice, revert).await,
        (
            0,
            vec![
                refused("undeleting", "undelete"),
                refused("taking it back", "delete"),
                refused("taking it back", "delete"),
            ]
        ),
        "outside the group"
    );
    assert!(page_of(&mut anon, "Project:Made").await.is_some());
    assert_eq!(page_of(&mut anon, "Project:Doomed").await, None);

    // A Nuke of Bob: a page restricted, one whose talk page is, and one that is neither.
    for title in ["Project:Bobs", "Project:Talked", "Project:Plain"] {
        save(&mut bob, &bobs, title, "Spam.").await;
    }
    let bobs_page = page_of(&mut bob, "Project:Bobs").await.expect("a page");
    restrict(&mut alice, format!("page/{bobs_page}"), "delete").await;
    let talked = page_of(&mut bob, "Project:Talked").await.expect("a page");
    let r = alice
        .rest(
            "POST",
            "/thread",
            Some(
                json!({"target": {"kind": "page", "id": talked}, "subject": "On it",
                "text": "Words.", "token": token}),
            ),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let talk = page_of(&mut alice, "Project talk:Talked")
        .await
        .expect("a talk page");
    restrict(&mut alice, format!("page/{talk}"), "delete").await;
    let r = warden
        .rest(
            "POST",
            "/nuke",
            Some(json!({"target": "Bob", "deletetalk": true, "token": csrf})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let job = r.body["job"].as_u64().expect("a job");
    run_job(&app).await;
    let r = alice.rest("GET", &format!("/jobs/{job}"), None).await;
    let n = &r.body["counts"]["nuke"];
    let left: Vec<&str> = n["left"]
        .as_array()
        .unwrap_or_else(|| panic!("{}", r.body))
        .iter()
        .map(|l| l["reason"].as_str().unwrap())
        .collect();
    assert_eq!(n["deleted"], 1, "{}", r.body);
    assert_eq!(
        left,
        [
            refused("deleting it", "delete"),
            refused("deleting its talk page", "delete"),
        ],
        "{}",
        r.body
    );
    assert!(page_of(&mut anon, "Project:Bobs").await.is_some());
    assert!(page_of(&mut anon, "Project:Talked").await.is_some());
    assert_eq!(page_of(&mut anon, "Project:Plain").await, None);

    // One of the group takes the batch back.
    let revert = ask_revert(&mut alice, &token, batch).await;
    run_job(&app).await;
    assert_eq!(
        reverted(&mut warden, revert).await,
        (3, Vec::new()),
        "in the group"
    );
    assert_eq!(page_of(&mut anon, "Project:Made").await, None);
    assert!(page_of(&mut anon, "Project:Doomed").await.is_some());
}

/// 09 §3.4, §9.5 (0104 A27): a right held through a scoped group holds for a job on what the
/// group's `within` encloses, as it does for the same act made by itself: a revert deletes,
/// undeletes and hides there, and a Nuke deletes, and neither does outside it. Before, the
/// record's writer asked for the right everywhere, and refused it on the enclosed target
/// too; for an entity, `action=delete` was refused so as well.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn a_scoped_right_holds_for_a_job_where_it_holds_for_the_act() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (_database, app, mut alice, token, mut anon) = moderated("whoscoped").await;
    grant(&app, "Alice", "sysop").await;
    let t = enc(&token);
    let mut carol = account(&alice.router, "Carol", "carol-secret-1234").await;
    let mut bob = account(&alice.router, "Bob", "bob-secret-1234").await;
    let bobs = bob.csrf().await;
    // Project pages with their talk, and items: not templates.
    for (name, def) in [
        (
            "sweepers",
            json!({"permissions": ["ts-revertjob", "nuke"], "token": token}),
        ),
        (
            "keepers",
            json!({
                "permissions": ["delete", "undelete", "deleterevision", "deletedhistory"],
                "within": ["namespace:4", "namespace:5", "namespace:120"],
                "token": token,
            }),
        ),
    ] {
        let r = alice
            .rest("PUT", &format!("/group/{name}"), Some(def))
            .await;
        assert_eq!(r.status, StatusCode::OK, "{name}: {}", r.body);
        grant(&app, "Carol", name).await;
    }
    let carols = carol.csrf().await;
    let stands = async |c: &mut Client, title: &str| {
        let r = c
            .api(&format!("action=query&prop=info&titles={}", enc(title)))
            .await;
        let page = &r["query"]["pages"][0];
        page["missing"] != true && page["pageid"].is_u64()
    };

    // The acts by themselves: a page and an item inside, a page outside.
    save(&mut alice, &token, "Project:Hand", "By hand.").await;
    save(&mut alice, &token, "Template:Hand", "By hand.").await;
    let by_hand = item(&mut alice, "By hand", &t).await;
    for (title, refused) in [
        ("Project:Hand".to_string(), false),
        (format!("Item:{by_hand}"), false),
        ("Template:Hand".to_string(), true),
    ] {
        let r = carol
            .api_post(&format!(
                "action=delete&title={}&token={}",
                enc(&title),
                enc(&carols)
            ))
            .await;
        assert_eq!(r.get("error").is_some(), refused, "{title}: {r}");
    }

    // A batch that creates a page and an item inside and a page outside, posts in a thread
    // and deletes a page.
    save(&mut alice, &token, "Project:Doomed", "Doomed.").await;
    save(&mut alice, &token, "Project:Talked", "Talked.").await;
    let talked = alice
        .api("action=query&prop=info&titles=Project:Talked")
        .await["query"]["pages"][0]["pageid"]
        .as_u64()
        .expect("a page");
    let r = alice
        .rest(
            "POST",
            "/thread",
            Some(
                json!({"target": {"kind": "page", "id": talked}, "subject": "On it",
                "text": "First.", "token": token}),
            ),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let thread = r.body["thread"].as_u64().expect("a thread");
    let opening = r.body["revid"].as_u64().expect("its first post");
    let mut batch = None;
    for act in [
        "action=edit&title=Project:Made&text=Made.".to_string(),
        "action=edit&title=Template:Made&text=Made.".to_string(),
        format!(
            "action=wbeditentity&new=item&data={}",
            enc(r#"{"labels":{"en":{"language":"en","value":"Made"}}}"#)
        ),
        "action=delete&title=Project:Doomed".to_string(),
    ] {
        let r = alice
            .api_post(&format!("{act}&batch=sweep&token={t}"))
            .await;
        assert!(r.get("error").is_none(), "{act}: {r}");
        batch = batch.or(r["batch"].as_u64());
    }
    let r = alice
        .rest(
            "POST",
            &format!("/thread/{thread}/post"),
            Some(
                json!({"inReplyTo": opening, "text": "Second.", "batch": "sweep",
                "token": token}),
            ),
        )
        .await;
    assert!(r.status.is_success(), "{}", r.body);
    let batch = batch.expect("the batch's job");
    close(&mut alice, &token, batch).await;
    let revert = ask_revert(&mut carol, &carols, batch).await;
    run_job(&app).await;
    assert_eq!(
        reverted(&mut alice, revert).await,
        (
            4,
            vec!["taking it back needs the \"delete\" right".to_string()]
        )
    );
    assert!(!stands(&mut anon, "Project:Made").await);
    assert!(stands(&mut anon, "Template:Made").await);
    assert!(stands(&mut anon, "Project:Doomed").await);

    // A Nuke of Bob's pages.
    for title in ["Project:Bobs", "Template:Bobs"] {
        save(&mut bob, &bobs, title, "Spam.").await;
    }
    let r = carol
        .rest(
            "POST",
            "/nuke",
            Some(json!({"target": "Bob", "token": carols})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let job = r.body["job"].as_u64().expect("a job");
    run_job(&app).await;
    let r = alice.rest("GET", &format!("/jobs/{job}"), None).await;
    let n = &r.body["counts"]["nuke"];
    assert_eq!(n["deleted"], 1, "{}", r.body);
    assert_eq!(
        n["left"][0]["reason"], "deleting it needs the \"delete\" right",
        "{}",
        r.body
    );
    assert!(!stands(&mut anon, "Project:Bobs").await);
    assert!(stands(&mut anon, "Template:Bobs").await);
}
