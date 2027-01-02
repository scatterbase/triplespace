//! What was hidden before an erasure took it whole stays hidden after it (09 §6.6, §9.2;
//! 0126 A83, A84): its records, the records of its erasures and their events, whatever made
//! it confidential, for as long as that stands; and what was public stays public. A page
//! that is gone has no row that says where it was, so its `erase` record does.

use std::collections::BTreeSet;

use base64::Engine as _;
use scatter_actors::ReadDecision;
use triplespace_cli::{log_bundle, rights};
use triplespace_projections::acl_read::{Held, Viewer, page_chain};
use triplespace_projections::erasure::Erase;
use triplespace_projections::gone::Stood;

use super::erasure::{drain, partition_named, rebuilds_alike, record_of};
use super::erasure_basis::{
    AUTHORITY, Old, asked, bytes_in, erased_as_before, erased_by, erased_by_takedown, erasing,
    says, under,
};
use super::erasure_copies::{bundle, directory_of, files_with, verified};
use super::marker::{LOADED, loaded_source, png, upload};
use super::moves::{move_page, save};
use super::waits::{again, crossed, goes, page_id};
use super::who_reads::{keep_files, signed, streamed};
use super::*;

/// What is erased: a page, a file, a thread or a redirect by its page ID, or an entity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum What {
    Page(u64),
    Entity(String),
}

/// What makes it confidential.
#[derive(Debug, Clone)]
enum By {
    /// Nothing: the thing anyone may read.
    Nothing,
    /// `PUT /acl/{target}`, and whether its talk page goes with it.
    Acl(String, bool),
    /// `POST /acl/set` with the thing in it.
    Set,
    /// A user whose name is hidden.
    Name(&'static str),
    /// The tenant's own, which the command line sets.
    Tenant,
    /// The graph's, which nothing writes yet: a row of `view.acl` ([`common::write_acl`]).
    Graph(&'static str),
}

/// One row of the table: a thing, and what hides it.
struct Row {
    name: &'static str,
    what: What,
    by: By,
    partition: u64,
    /// The offsets of its own records.
    own: Vec<u64>,
    /// The offsets of the `erase` records about it: of every comment by subject, of one by
    /// offset, and of the whole.
    erasures: Vec<u64>,
    /// The set that holds it, once it is made.
    set: Option<u64>,
}

pub(super) const ALL: [&str; 4] = ["content", "text", "comment", "attestation"];
const ALL_OF_AN_ENTITY: [&str; 3] = ["content", "comment", "attestation"];

impl Row {
    async fn of(db: &tokio_postgres::Client, name: &'static str, what: What, by: By) -> Self {
        let (graph, key, page) = match &what {
            What::Page(p) => ("pages", None, Some(p.cast_signed())),
            What::Entity(id) => ("local", Some(id.as_str()), None),
        };
        let partition = partition_named(db, graph).await;
        let own = db
            .query(
                "SELECT \"offset\" FROM log.record
                  WHERE partition = $1 AND (key = $2 OR page_id = $3) ORDER BY 1",
                &[&partition.cast_signed(), &key, &page],
            )
            .await
            .unwrap()
            .iter()
            .map(|r| r.get::<_, i64>(0).cast_unsigned())
            .collect::<Vec<_>>();
        assert!(!own.is_empty(), "{name}: it has records");
        Self {
            name,
            what,
            by,
            partition,
            own,
            erasures: vec![],
            set: None,
        }
    }

    /// The public reason of its erasures: a word nothing else says.
    fn word(&self) -> String {
        format!("zz{}zz", self.name.replace([' ', '\''], ""))
    }

    fn path(&self) -> String {
        match &self.what {
            What::Page(p) => format!("/page/{p}"),
            What::Entity(id) => format!("/entity/{id}"),
        }
    }

    async fn erase(&mut self, alice: &mut Client, token: &str, path: &str, parts: Value) {
        let mut body = asked(token, Some(parts));
        body["comment"] = json!(format!("{}{}.", self.word(), self.erasures.len()));
        // Bytes go for the law or for somebody's privacy alone (12 §5.2).
        body["reason"] = json!("privacy");
        let (_, at) = erased_by(alice, self.partition, path, body).await;
        self.erasures.push(at);
    }

    /// Its comments, by subject and then one of them by offset.
    async fn erase_comments(&mut self, alice: &mut Client, token: &str) {
        let one = format!("/record/{}/{}/erase", self.partition, self.own[0]);
        for path in [format!("{}/erase", self.path()), one] {
            self.erase(alice, token, &path, json!(["comment"])).await;
        }
    }

    async fn erase_whole(&mut self, alice: &mut Client, token: &str) {
        let parts = match &self.what {
            What::Page(_) => json!(ALL),
            What::Entity(_) => json!(ALL_OF_AN_ENTITY),
        };
        let path = format!("{}/erase", self.path());
        self.erase(alice, token, &path, parts).await;
    }

    async fn restrict(&mut self, alice: &mut Client, database: &str, token: &str) {
        let read = json!({"read": {"group": "board"}});
        let r = match &self.by {
            By::Nothing => return,
            By::Acl(target, talk) => {
                let mut body = json!({"restrictions": read, "token": token});
                if *talk {
                    body["talk"] = json!(true);
                }
                alice
                    .rest("PUT", &format!("/acl/{target}"), Some(body))
                    .await
            }
            By::Set => {
                let member = match &self.what {
                    What::Page(p) => json!({"kind": "page", "id": p}),
                    What::Entity(id) => json!({"kind": "entity", "id": id}),
                };
                let r = alice
                    .rest(
                        "POST",
                        "/acl/set",
                        Some(json!({"name": self.name, "restrictions": read,
                                    "members": [member], "token": token})),
                    )
                    .await;
                self.set = r.body["id"].as_u64();
                assert!(self.set.is_some(), "{}: {}", self.name, r.body);
                r
            }
            By::Name(name) => {
                hide_name(alice, token, name, true).await;
                return;
            }
            By::Tenant => {
                tenant_acl(database, Some(&read)).await;
                return;
            }
            By::Graph(graph) => {
                let (db, target) = (direct(database).await, format!("acl:graph:{graph}"));
                common::write_acl(&db, TENANT, &target, "board", "confidential", None).await;
                return;
            }
        };
        assert_eq!(r.status, StatusCode::OK, "{}: {}", self.name, r.body);
    }

    async fn lift(&mut self, alice: &mut Client, database: &str, token: &str) {
        let target = match &self.by {
            By::Nothing => return,
            By::Acl(target, _) => target.clone(),
            By::Set => format!("set/{}", self.set.take().expect("a set")),
            By::Name(name) => return hide_name(alice, token, name, false).await,
            By::Tenant => return tenant_acl(database, None).await,
            By::Graph(graph) => {
                let db = direct(database).await;
                return common::remove_acl(&db, TENANT, &format!("acl:graph:{graph}")).await;
            }
        };
        let r = alice
            .rest(
                "DELETE",
                &format!("/acl/{target}"),
                Some(json!({"token": token})),
            )
            .await;
        assert!(r.status.is_success(), "{}: {}", self.name, r.body);
    }

    /// What it tells `c`: each record of it or about it that is more than its leaf, and
    /// each list that shows an event of its erasures.
    async fn told(&self, c: &mut Client) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        for (whose, offsets) in [("own", &self.own), ("erase", &self.erasures)] {
            for offset in offsets {
                let path = format!("/record/{}/{offset}", self.partition);
                let r = c.rest("GET", &path, None).await;
                // A tenant nobody outside may read publishes no partition.
                if r.body["code"] == "partition-not-found" {
                    continue;
                }
                assert_eq!(r.status, StatusCode::OK, "{}: {}", self.name, r.body);
                if r.body["parts"].is_array() {
                    out.insert(format!("{whose} record {offset}"));
                } else {
                    let said = r.body.as_object().unwrap().iter();
                    let said: Vec<&str> = said
                        .filter(|(_, v)| !v.is_null())
                        .map(|(k, _)| k.as_str())
                        .collect();
                    assert_eq!(said, ["leaf", "offset", "partition"], "{}", self.name);
                }
            }
        }
        let changes = "action=query&list=recentchanges&rclimit=500&rctype=edit|new|log\
                       &rcprop=comment|ids|title|loginfo|user";
        let events = "action=query&list=logevents&lelimit=500\
                      &leprop=ids|title|type|user|comment|details";
        let activity = c.rest("GET", "/activity?limit=500", None).await;
        for (list, said) in [
            ("recentchanges", c.api(changes).await),
            ("logevents", c.api(events).await),
            ("activity", activity.body),
        ] {
            let said = said.to_string();
            for n in 0..self.erasures.len() {
                if said.contains(&format!("{}{n}.", self.word())) {
                    out.insert(format!("{n} in {list}"));
                }
            }
        }
        out
    }

    /// What it tells whoever may read all of it, of so many erasures as there are.
    fn everything(&self) -> BTreeSet<String> {
        let own = self.own.iter().map(|o| format!("own record {o}"));
        let erasures = self.erasures.iter().map(|o| format!("erase record {o}"));
        let lists = ["recentchanges", "logevents", "activity"];
        let events = 0..self.erasures.len();
        let lists = events.flat_map(|n| lists.map(|l| format!("{n} in {l}")));
        own.chain(erasures).chain(lists).collect()
    }

    async fn refused(&self, db: &tokio_postgres::Client) -> bool {
        self.what.refused(db).await
    }
}

impl What {
    /// Whether the chain refuses a reader with no account, which the lists must agree with
    /// (09 §9.2).
    pub(super) async fn refused(&self, db: &tokio_postgres::Client) -> bool {
        let at = scatter_actors::Timestamp(triplespace_api_action::edit::now_micros());
        let none = triplespace_accounts::identity::Auth::None;
        let who = triplespace_accounts::identity::resolve(db, TENANT, none)
            .await
            .unwrap()
            .effective;
        let v = Viewer::build(db, TENANT, &who, at).await.unwrap();
        let decision = match self {
            What::Page(p) => v.decide(&page_chain(db, TENANT, *p).await.unwrap()),
            What::Entity(id) => {
                let held = Held::read(db, TENANT, id).await.unwrap();
                v.entity(db, id, &held).await.unwrap()
            }
        };
        decision != ReadDecision::Readable
    }
}

/// Blocks an account with its name hidden, or blocks it again without.
pub(super) async fn hide_name(alice: &mut Client, token: &str, name: &str, hide: bool) {
    let r = alice
        .api_post(&format!(
            "action=block&user={name}&reblock=1&expiry=infinite{}&token={}",
            if hide { "&hidename=1" } else { "" },
            enc(token)
        ))
        .await;
    assert_eq!(r["block"]["user"], name, "{r}");
}

/// The command line's `acl set` or `acl unset` of the tenant.
async fn tenant_acl(database: &str, restrictions: Option<&Value>) {
    let at = rights::Tenant {
        database: database.to_string(),
        tenant: TENANT.into(),
        reason: String::new(),
        key_file: key_file(database),
    };
    let target = format!("tenant:{TENANT}");
    rights::run_acl(match restrictions {
        Some(r) => rights::AclCommand::Set {
            at,
            target,
            restrictions: r.to_string(),
        },
        None => rights::AclCommand::Unset { at, target },
    })
    .await
    .expect("the ACL");
}

pub(super) async fn a_page(alice: &mut Client, token: &str, title: &str) -> u64 {
    for text in ["First.", "Second."] {
        save(alice, token, title, &format!("{title}: {text}")).await;
    }
    page_id(alice, title).await
}

/// A thread on a target, and its talk page.
pub(super) async fn a_thread_on(alice: &mut Client, token: &str, target: Value) -> (u64, u64) {
    let r = alice
        .rest(
            "POST",
            "/thread",
            Some(
                json!({"target": target, "subject": "A subject", "text": "A post.",
                        "token": token}),
            ),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let thread = r.body["thread"].as_u64().unwrap();
    let read = alice.rest("GET", &format!("/thread/{thread}"), None).await;
    let talk = read.body["home"]["talk_page_id"].as_u64();
    (thread, talk.unwrap_or_else(|| panic!("{}", read.body)))
}

/// [`erasing`], on a server with no rate limits.
pub(super) async fn unhurried(name: &str) -> (String, App, Client, String, Client) {
    let (database, _, mut alice, token, mut anon) = erasing(name).await;
    let farm = triplespace_cli::common::farm_at(&database).await.unwrap();
    let app = unlimited(&database, farm);
    alice.router = router_with(app.clone(), triplespace_api_rest::routes());
    anon.router = alice.router.clone();
    (database, app, alice, token, anon)
}

pub(super) async fn a_board_group(app: &App, alice: &mut Client, token: &str) {
    let r = alice
        .rest(
            "PUT",
            "/group/board",
            Some(json!({"permissions": [], "token": token})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    grant(app, "Alice", "board").await;
}

/// Each thing there is to erase whole, by each thing that can make it confidential.
#[allow(clippy::too_many_lines)]
async fn table(alice: &mut Client, token: &str, db: &tokio_postgres::Client) -> Vec<Row> {
    let acl = |target: String| By::Acl(target, false);
    let on = |page: u64| json!({"kind": "page", "id": page});
    let mut rows = Vec::new();
    let mut add = async |name, what, by| rows.push(Row::of(db, name, what, by).await);

    let page = a_page(alice, token, "Help:Open").await;
    add("public page", What::Page(page), By::Nothing).await;
    let page = a_page(alice, token, "Help:Own").await;
    add("page by own", What::Page(page), acl(format!("page/{page}"))).await;
    let page = a_page(alice, token, "Help:InSet").await;
    add("page by set", What::Page(page), By::Set).await;
    let page = a_page(alice, token, "Project:Here").await;
    add(
        "page by namespace",
        What::Page(page),
        acl("namespace/4".into()),
    )
    .await;
    let parent = a_page(alice, token, "Help:Parent").await;
    let page = a_page(alice, token, "Help:Parent/Child").await;
    let by = acl(format!("page/{parent}"));
    add("page by parent", What::Page(page), by).await;
    let page = a_page(alice, token, "User:Carol/Notes").await;
    add("page by user", What::Page(page), By::Name("Carol")).await;
    let page = a_page(alice, token, "Help:InTenant").await;
    add("page by tenant", What::Page(page), By::Tenant).await;
    let page = a_page(alice, token, "Help:InPages").await;
    add("page by graph", What::Page(page), By::Graph("pages")).await;

    save(alice, token, "Project:From", "#REDIRECT [[Project:Here]]").await;
    let page = page_id(alice, "Project:From").await;
    let by = acl("namespace/4".into());
    add("redirect by namespace", What::Page(page), by).await;

    for (n, name, title, by) in [
        (1, "public file", "Open.png", None),
        (2, "file by own", "Own.png", Some(None)),
        (
            3,
            "file by namespace",
            "Here.png",
            Some(Some("namespace/6")),
        ),
    ] {
        let r = upload(alice, token, title, "ordinary", "A file.", &png(n)).await;
        assert_eq!(r["upload"]["result"], "Success", "{r}");
        let page = page_id(alice, &format!("File:{title}")).await;
        let by = by.map_or(By::Nothing, |target: Option<&str>| {
            acl(target.map_or_else(|| format!("page/{page}"), str::to_owned))
        });
        add(name, What::Page(page), by).await;
    }

    let subject = a_page(alice, token, "Help:Discussed").await;
    let (thread, talk) = a_thread_on(alice, token, on(subject)).await;
    let _stays = a_thread_on(alice, token, on(subject)).await;
    add("public thread", What::Page(thread), By::Nothing).await;
    let (thread, _) = a_thread_on(alice, token, on(subject)).await;
    add(
        "thread by own",
        What::Page(thread),
        acl(format!("page/{thread}")),
    )
    .await;
    let (thread, _) = a_thread_on(alice, token, on(subject)).await;
    add(
        "thread by home",
        What::Page(thread),
        acl(format!("page/{talk}")),
    )
    .await;
    // The only thread of a talk page takes the talk page with it.
    let subject = a_page(alice, token, "Help:Taken").await;
    let (thread, _) = a_thread_on(alice, token, on(subject)).await;
    let by = By::Acl(format!("page/{subject}"), true);
    add("thread by subject", What::Page(thread), by).await;
    let subject = a_page(alice, token, "Project:Discussed").await;
    let (thread, _) = a_thread_on(alice, token, on(subject)).await;
    add(
        "thread by homes namespace",
        What::Page(thread),
        acl("namespace/5".into()),
    )
    .await;
    let subject = a_page(alice, token, "Help:Numbered").await;
    let (thread, _) = a_thread_on(alice, token, on(subject)).await;
    add(
        "thread by namespace",
        What::Page(thread),
        acl("namespace/214".into()),
    )
    .await;
    let who = json!({"kind": "actor", "name": "Dave"});
    let (thread, _) = a_thread_on(alice, token, who).await;
    add("thread by user", What::Page(thread), By::Name("Dave")).await;

    for (name, label, by) in [
        ("public item", "open", Some(By::Nothing)),
        ("item by own", "own", None),
        ("item by set", "set", Some(By::Set)),
        (
            "item by namespace",
            "here",
            Some(acl("namespace/120".into())),
        ),
        ("item by graph", "graph", Some(By::Graph("local"))),
    ] {
        let id = item(alice, label, &enc(token)).await;
        let by = by.unwrap_or_else(|| acl(format!("entity/{id}")));
        add(name, What::Entity(id), by).await;
    }
    rows
}

/// 09 §6.6; 0126 §2 (A83, A84); 01 §5.1; 0006 §7: for each thing there is and each thing that
/// can make it confidential, a reader with no account is given the leaf alone of its
/// records and of its `erase` records and is shown no event of them, before it is erased
/// whole, once it is, and after a rebuild; and whoever may read it is given them all. The
/// restriction is asked as it stands: lifted once the thing is gone it opens what is left,
/// and put back it closes it. The erasure of what anyone could read is there for anyone.
/// The bundle anyone may have withholds the same, and `verify` accounts for it; and an
/// instance that is restored from a backup says what this one does.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn what_was_hidden_stays_hidden_once_it_is_erased() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, mut anon) = unhurried("gone").await;
    let db = direct(&database).await;
    let blobs = keep_files(&app, &database);
    a_board_group(&app, &mut alice, &token).await;
    for name in ["Carol", "Dave"] {
        account(&alice.router, name, &format!("{name}-password-1234")).await;
    }
    let mut rows = table(&mut alice, &token, &db).await;
    let settle = async || app.work_until_idle(100_000).await.unwrap();
    let nothing = BTreeSet::new();
    let mut wrong: Vec<String> = Vec::new();
    for row in &mut rows {
        let public = matches!(row.by, By::Nothing);
        row.erase_comments(&mut alice, &token).await;
        row.restrict(&mut alice, &database, &token).await;
        for erased in [false, true] {
            if erased {
                row.erase_whole(&mut alice, &token).await;
            }
            settle().await;
            let told = row.told(&mut anon).await;
            let expected = if public {
                row.everything()
            } else {
                nothing.clone()
            };
            if told != expected {
                wrong.push(format!("{}, erased {erased}: {told:?}", row.name));
            }
            assert_eq!(row.refused(&db).await, !public, "{}: {erased}", row.name);
            let all = row.told(&mut alice).await;
            assert_eq!(all, row.everything(), "{}: {erased}", row.name);
            // Who may ask why is told why, and not where the thing stood.
            let last = row.erasures[row.erasures.len() - 1];
            let path = format!("/record/{}/{last}", row.partition);
            let answer = alice.rest("GET", &path, None).await;
            let basis = &answer.body["parts"][3];
            let why = json!({"reason": "privacy", "authority": AUTHORITY});
            assert_eq!(basis["value"], why, "{}: {erased}", row.name);
            // Nor by the record's own bytes, which then hold nothing of the basis but its
            // leaf: they are the same record still.
            let bytes = bytes_in(&answer);
            let stood = bytes.windows(5).any(|w| w == b"stood");
            assert!(!stood, "{}: {erased}: in `record`", row.name);
            assert_eq!(says(&bytes), !erased, "{}: {erased}", row.name);
            let record = scatter_log::record::Record::decode(&bytes).unwrap();
            let leaf = json!(base64::engine::general_purpose::STANDARD.encode(record.leaf()));
            assert_eq!(answer.body["leaf"], leaf, "{}: {erased}", row.name);
        }
        row.lift(&mut alice, &database, &token).await;
        settle().await;
        let told = row.told(&mut anon).await;
        assert_eq!(told, row.everything(), "{}, lifted", row.name);
        assert!(!row.refused(&db).await, "{}, lifted", row.name);
        row.restrict(&mut alice, &database, &token).await;
        settle().await;
        let told = row.told(&mut anon).await;
        let expected = if public {
            row.everything()
        } else {
            nothing.clone()
        };
        assert_eq!(told, expected, "{}, put back", row.name);
        // Out of the way of the rows after it, which it would hide.
        row.lift(&mut alice, &database, &token).await;
    }
    assert!(wrong.is_empty(), "shown to anyone:\n{}", wrong.join("\n"));

    // All of them at once, but the tenant's and the graphs', which would hide the rest. The
    // namespaces' reach what was public too, which a restriction hides that comes later.
    let public = |row: &Row| matches!(row.name, "public page" | "page by tenant" | "page by graph");
    for row in &mut rows {
        if !matches!(row.by, By::Tenant | By::Graph(_)) {
            row.restrict(&mut alice, &database, &token).await;
        }
    }
    drain(&database).await;
    signed(&database).await;
    let check = async |c: &mut Client, when: &str| {
        for row in &rows {
            let told = row.told(c).await;
            let expected = if public(row) {
                row.everything()
            } else {
                nothing.clone()
            };
            assert_eq!(told, expected, "{}: {when}", row.name);
        }
    };
    check(&mut anon, "together").await;
    let stream = json!(streamed(&mut anon).await).to_string();
    for row in &rows {
        assert_eq!(stream.contains(&row.word()), public(row), "{}", row.name);
    }

    let dir = directory_of("gone");
    let export = bundle(&database, log_bundle::Scope::Export, dir.join("export")).await;
    let counted = verified(&export).await;
    assert!(counted.erased > 0 && counted.withheld > 0, "{counted:?}");
    assert_eq!(counted.unaccounted, 0, "{counted:?}");
    let opened = scatter_integrity::bundle::Bundle::open(&export).unwrap();
    for row in &rows {
        let held = !files_with(&export, &row.word()).is_empty();
        assert_eq!(held, public(row), "{}: in the export", row.name);
        for offset in row.own.iter().chain(&row.erasures) {
            let listed = opened.withheld().get(&row.partition);
            let listed = listed.and_then(|l| l.get(offset));
            let leaf = listed == Some(&None);
            assert_eq!(leaf, !public(row), "{}: {offset} in the export", row.name);
        }
    }

    rebuilds_alike(&database).await;
    check(&mut anon, "after a rebuild").await;

    let backup = bundle(&database, log_bundle::Scope::Backup, dir.join("backup")).await;
    let restored = fresh_database("gone_restored").await;
    triplespace_cli::restore::restore(&triplespace_cli::restore::Restore {
        database: restored.clone(),
        bundle: backup,
        shares: vec![],
        without_private: true,
        blob_dir: None,
        without_blobs: false,
        accept_lost: false,
    })
    .await
    .expect("the restore");
    drain(&restored).await;
    let views = common::views(&database, TENANT).await;
    common::alike(&views, &common::views(&restored, TENANT).await);
    for made in [dir, blobs] {
        let _ = std::fs::remove_dir_all(made);
    }
}

/// Whether `c` is given more of a record than its leaf.
async fn read_by(c: &mut Client, at: (u64, u64)) -> bool {
    let r = c
        .rest("GET", &format!("/record/{}/{}", at.0, at.1), None)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    r.body["parts"].is_array()
}

/// Sets a target's `read` to the group, or takes its ACL away.
pub(super) async fn board_only(alice: &mut Client, token: &str, target: &str, on: bool) {
    let path = format!("/acl/{target}");
    let r = if on {
        let body = json!({"restrictions": {"read": {"group": "board"}}, "token": token});
        alice.rest("PUT", &path, Some(body)).await
    } else {
        let body = json!({"token": token});
        alice.rest("DELETE", &path, Some(body)).await
    };
    assert!(r.status.is_success(), "{target}: {}", r.body);
}

/// 09 §4.4, §6.6 (0126 A83): a page encloses its subpages, and a board its threads, when it
/// is gone as when it stood. Erasing a confidential page whole opens neither those that
/// stand nor what is written there after; lifting its ACL, which its ID still has, does, and
/// so does moving a subpage out from under it.
#[tokio::test(flavor = "multi_thread")]
async fn what_an_erased_page_enclosed_stays_closed() {
    const SUB: &str = "Help:Above/Below";
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, mut anon) = unhurried("goneabove").await;
    a_board_group(&app, &mut alice, &token).await;
    let above = a_page(&mut alice, &token, "Help:Above").await;
    let below = a_page(&mut alice, &token, SUB).await;
    save(&mut alice, &token, "Board:Closed", "{}").await;
    let board = page_id(&mut alice, "Board:Closed").await;
    let on = json!({"kind": "page", "id": board});
    let (thread, _) = a_thread_on(&mut alice, &token, on).await;
    for page in [above, board] {
        board_only(&mut alice, &token, &format!("page/{page}"), true).await;
    }
    let seen = async |c: &mut Client, title: &str| {
        let sub = format!("action=query&prop=info&titles={}", enc(title));
        let sub = c.api(&sub).await["query"]["pages"][0]["missing"].is_null();
        let listed = "action=query&list=allpages&apnamespace=12&aplimit=500";
        let listed = c.api(listed).await.to_string().contains(title);
        let r = c.rest("GET", &format!("/thread/{thread}"), None).await;
        (sub, listed, r.status == StatusCode::OK)
    };
    let (none, all) = ((false, false, false), (true, true, true));
    assert_eq!(seen(&mut anon, SUB).await, none, "before");
    let pages = partition_named(&direct(&database).await, "pages").await;
    for page in [above, board] {
        let path = format!("/page/{page}/erase");
        erased_by(&mut alice, pages, &path, asked(&token, Some(json!(ALL)))).await;
    }
    drain(&database).await;
    assert_eq!(seen(&mut anon, SUB).await, none, "once they are gone");
    assert_eq!(seen(&mut alice, SUB).await, all, "the group");
    // What is written there after it.
    let later = save(&mut alice, &token, SUB, "Written after.").await;
    let later = record_of(&mut alice, later).await;
    drain(&database).await;
    assert!(!read_by(&mut anon, later).await);
    rebuilds_alike(&database).await;
    assert_eq!(seen(&mut anon, SUB).await, none, "after a rebuild");
    for (on, expected) in [(false, all), (true, none)] {
        for page in [above, board] {
            board_only(&mut alice, &token, &format!("page/{page}"), on).await;
        }
        assert_eq!(seen(&mut anon, SUB).await, expected, "restricted {on}");
        assert_eq!(read_by(&mut anon, later).await, !on);
    }
    move_page(&mut alice, &token, SUB, "Help:Elsewhere").await;
    drain(&database).await;
    assert_eq!(below, page_id(&mut alice, "Help:Elsewhere").await);
    let moved = seen(&mut anon, "Help:Elsewhere").await;
    assert_eq!(moved, (true, true, false), "under nothing now");
}

/// 09 §4.4, §6.6 (0126 A83): where talk pages have subpages, the restriction of a page that
/// takes its talk page closes the talk pages below that one too. The erasure of the last
/// thread takes the talk page, and what was below it stays closed by the same restriction.
#[tokio::test(flavor = "multi_thread")]
async fn what_an_erased_talk_page_enclosed_answers_to_its_subject_still() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, mut anon) = unhurried("gonetalk").await;
    a_board_group(&app, &mut alice, &token).await;
    let mut pages = Vec::new();
    for title in ["Query:Above", "Query:Above/Below"] {
        save(&mut alice, &token, title, "SELECT * WHERE { ?s ?p ?o }").await;
        pages.push(page_id(&mut alice, title).await);
    }
    let on = |id: u64| json!({"kind": "page", "id": id});
    let (first, _) = a_thread_on(&mut alice, &token, on(pages[0])).await;
    let (second, talk) = a_thread_on(&mut alice, &token, on(pages[1])).await;
    let path = format!("/acl/page/{}", pages[0]);
    let body =
        json!({"restrictions": {"read": {"group": "board"}}, "talk": true, "token": token.clone()});
    let r = alice.rest("PUT", &path, Some(body)).await;
    assert!(r.status.is_success(), "{}", r.body);
    let seen = async |c: &mut Client| {
        let thread = c.rest("GET", &format!("/thread/{second}"), None).await;
        let history = c.rest("GET", &format!("/page/{talk}/history"), None).await;
        let listed = c.rest("GET", "/activity?limit=500", None).await;
        assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
        (
            thread.status == StatusCode::OK,
            history.status == StatusCode::OK,
            listed.body.to_string().contains(&format!("\"{second}\"")),
        )
    };
    let (none, all) = ((false, false, false), (true, true, true));
    assert_eq!(seen(&mut anon).await, none, "before");
    assert_eq!(seen(&mut alice).await, all, "the group");
    let log = partition_named(&direct(&database).await, "pages").await;
    let erase = format!("/page/{first}/erase");
    erased_by(&mut alice, log, &erase, asked(&token, Some(json!(ALL)))).await;
    drain(&database).await;
    assert_eq!(seen(&mut anon).await, none, "once the talk page is gone");
    assert_eq!(seen(&mut alice).await, all, "the group");
    rebuilds_alike(&database).await;
    assert_eq!(seen(&mut anon).await, none, "after a rebuild");
    let body = json!({"token": token});
    let r = alice.rest("DELETE", &path, Some(body)).await;
    assert!(r.status.is_success(), "{}", r.body);
    assert_eq!(seen(&mut anon).await, all, "lifted");
}

/// Where the `erase` record at `at` says each thing stood that it took whole.
async fn said(db: &tokio_postgres::Client, at: (u64, u64)) -> Vec<Stood> {
    let slot = scatter_log_postgres::log::read(db, at.0, at.1)
        .await
        .unwrap();
    let erase = Erase::read(slot.record().expect("a record")).unwrap();
    erase.expect("an erase record").stood
}

/// Erases a page whole, past the route's question whether it is there.
async fn erased_once_more(app: &App, page: u64) -> u64 {
    use scatter_projection::Backend as _;
    use triplespace_api_ingest::erasure::{Asked, Subject, erase_subject};
    let store = app.store();
    let mut cx = store.begin().await.unwrap();
    let asked = Asked {
        parts: None,
        reason: "privacy".into(),
        authority: AUTHORITY.into(),
        comment: None,
        actor: "local:1",
        now: triplespace_api_action::edit::now_micros(),
    };
    let subject = Subject::Page(page);
    let erased = erase_subject(store, app.pipeline(), &mut cx, TENANT, &subject, &asked)
        .await
        .unwrap();
    store.commit(cx).await.unwrap();
    erased.offset
}

/// Which of `pages` `anon` is shown, by what each page says, by the lists of their
/// namespaces and by each one's chain, which must agree.
async fn shown<'a>(
    db: &tokio_postgres::Client,
    anon: &mut Client,
    pages: &[(u64, &'a str)],
) -> BTreeSet<&'a str> {
    let ids: Vec<String> = pages.iter().map(|(id, _)| id.to_string()).collect();
    let query = format!("action=query&prop=info&pageids={}", enc(&ids.join("|")));
    let asked = anon.api(&query).await;
    let mut listed = BTreeSet::new();
    for ns in [4, 12] {
        let list = format!("action=query&list=allpages&apnamespace={ns}&aplimit=500");
        let list = anon.api(&list).await;
        let list = list["query"]["allpages"].as_array().unwrap().iter();
        listed.extend(list.map(|p| p["pageid"].as_u64().unwrap()));
    }
    let asked = asked["query"]["pages"].as_array().unwrap().iter();
    let found: BTreeSet<u64> = asked
        .filter(|p| p["missing"].is_null())
        .map(|p| p["pageid"].as_u64().unwrap())
        .collect();
    let of = |ids: &BTreeSet<u64>| -> BTreeSet<&'a str> {
        let held = pages.iter().filter(|(id, _)| ids.contains(id));
        held.map(|(_, name)| *name).collect()
    };
    let names = of(&found);
    assert_eq!(names, of(&listed), "the page and the lists");
    let mut by_chain = BTreeSet::new();
    for (id, _) in pages {
        if !What::Page(*id).refused(db).await {
            by_chain.insert(*id);
        }
    }
    assert_eq!(names, of(&by_chain), "the page and its chain");
    names
}

/// 09 §4.4, §6.6 (0126 A83, A84): a page moved after the page above it was erased is out
/// from under that one for good, wherever it goes and back to its old title too; so is a
/// subpage that is moved along, with the page between them or with the page above both. One
/// that was not moved stays under it, whatever became of the page between. It is so as
/// each is moved, once the page that is gone is erased again, where the `erase` record
/// is projected after the moves, and after a rebuild.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn a_subpage_moved_from_under_an_erased_page_is_out_for_good() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, mut anon) = unhurried("gonemoved").await;
    a_board_group(&app, &mut alice, &token).await;
    let db = direct(&database).await;
    let partition = partition_named(&db, "pages").await;
    save(&mut alice, &token, "Help:Other", "Another parent.").await;
    let mut pages = Vec::new();
    for title in [
        "Help:Above",
        "Help:Above/Below",
        "Help:Above/Stays",
        "Help:Above/Carried",
        "Help:Above/Carried/Low",
        "Help:Above/Alone",
        "Help:Above/Alone/Low",
        "Help:Top",
        "Help:Top/Mid",
        "Help:Top/Mid/Low",
    ] {
        save(&mut alice, &token, title, "A text.").await;
        pages.push((page_id(&mut alice, title).await, title));
    }
    let id = |title: &str| pages.iter().find(|(_, t)| *t == title).unwrap().0;
    let erased = async |alice: &mut Client, page: u64| {
        let path = format!("/page/{page}/erase");
        let body = asked(&token, Some(json!(ALL)));
        erased_by(alice, partition, &path, body).await
    };
    let (above, mid) = (id("Help:Above"), id("Help:Top/Mid"));
    let mut expected = BTreeSet::from(["Help:Top"]);
    for page in [above, mid] {
        board_only(&mut alice, &token, &format!("page/{page}"), true).await;
    }
    assert_eq!(shown(&db, &mut anon, &pages).await, expected, "before");
    let first = erased(&mut alice, above).await;
    erased(&mut alice, mid).await;
    drain(&database).await;
    assert_eq!(shown(&db, &mut anon, &pages).await, expected, "once erased");
    let under_it = pages[2..7].iter().chain(&pages[1..2]).map(|(id, _)| *id);
    let under_it: BTreeSet<u64> = under_it.collect();
    assert_eq!(said(&db, first).await[0].encloses, under_it);

    for (from, to, subpages, out) in [
        (
            "Help:Above/Below",
            "Help:Other/Below",
            false,
            vec!["Help:Above/Below"],
        ),
        ("Help:Other/Below", "Project:Other/Below", false, vec![]),
        ("Project:Other/Below", "Help:Flat", false, vec![]),
        ("Help:Flat", "Help:Above/Below", false, vec![]),
        (
            "Help:Above/Carried",
            "Help:Other/Carried",
            true,
            vec!["Help:Above/Carried", "Help:Above/Carried/Low"],
        ),
        (
            "Help:Above/Alone",
            "Help:Other/Alone",
            false,
            vec!["Help:Above/Alone"],
        ),
        ("Help:Top", "Help:Other/Top", true, vec!["Help:Top/Mid/Low"]),
    ] {
        let with = if subpages { "&movesubpages=1" } else { "" };
        let form = format!("{}{with}&noredirect=1", goes(from, to, &token));
        let r = alice.api_post(&form).await;
        assert!(r["move"]["to"].is_string(), "{r}");
        expected.extend(out);
        drain(&database).await;
        assert_eq!(
            shown(&db, &mut anon, &pages).await,
            expected,
            "{from} to {to}"
        );
    }

    // Erased again, by a request that waited for the first and found its page before that:
    // the record says what the page encloses by now.
    let again = (partition, erased_once_more(&app, above).await);
    drain(&database).await;
    let left = BTreeSet::from([id("Help:Above/Stays"), id("Help:Above/Alone/Low")]);
    assert_eq!(said(&db, again).await[0].encloses, left);
    assert_eq!(
        shown(&db, &mut anon, &pages).await,
        expected,
        "erased again"
    );

    // The `erase` records projected after every move.
    let views = common::views(&database, TENANT).await;
    db.execute("DELETE FROM view.gone WHERE tenant = $1", &[&TENANT])
        .await
        .unwrap();
    let behind = db
        .execute(
            "UPDATE ops.projection_state SET applied_offset = 0
              WHERE projection = 'moderation' AND partition = $1",
            &[&partition.cast_signed()],
        )
        .await
        .unwrap();
    assert_eq!(behind, 1);
    let log = scatter_log_postgres::PgLog::new(direct(&database).await);
    scatter_projection::Pipeline::new()
        .with(triplespace_projections::moderation::ModerationProjection)
        .unwrap()
        .catch_up(app.store(), &log, partition, 500)
        .await
        .unwrap();
    common::alike(&views, &common::views(&database, TENANT).await);
    assert_eq!(shown(&db, &mut anon, &pages).await, expected, "caught up");
    rebuilds_alike(&database).await;
    assert_eq!(
        shown(&db, &mut anon, &pages).await,
        expected,
        "after a rebuild"
    );

    // What is erased next was under the page that is gone where it had not been moved.
    for (title, parents) in [
        ("Help:Above/Stays", BTreeSet::from([above])),
        ("Help:Above/Below", BTreeSet::new()),
    ] {
        let at = erased(&mut alice, id(title)).await;
        assert_eq!(said(&db, at).await[0].pages, parents, "{title}");
    }
}

/// 09 §3.2, §6.6 (0016 A60; 0126 A84): who may change the ACL of a page because they hold
/// `protect` in its namespace, or of a thread in its home's or its subject's, a page's or an
/// item's, may once it is erased whole, and nobody else may. Of the talk page of an older
/// erasure no record says in which talk namespace it was. It is held to be in each, which
/// hides it, and that gives nobody a right.
#[tokio::test(flavor = "multi_thread")]
async fn a_right_in_a_namespace_holds_over_what_was_erased_in_it() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, _) = unhurried("gonescope").await;
    let db = direct(&database).await;
    let pages = partition_named(&db, "pages").await;
    let mut helpers = Vec::new();
    for (name, group, ns) in [
        ("Bob", "helpers", 12),
        ("Carol", "talkers", 13),
        ("Dave", "curators", 120),
    ] {
        let mut c = account(&alice.router, name, "a-password-1234").await;
        let within = [format!("namespace:{ns}")];
        let body = json!({"permissions": ["protect"], "within": within, "token": token});
        let r = alice
            .rest("PUT", &format!("/group/{group}"), Some(body))
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        grant(&app, name, group).await;
        let own = c.csrf().await;
        helpers.push((c, own));
    }
    let help = a_page(&mut alice, &token, "Help:Scoped").await;
    let project = a_page(&mut alice, &token, "Project:Scoped").await;
    let (thread, _) = a_thread_on(&mut alice, &token, json!({"kind": "page", "id": help})).await;
    let item = item(&mut alice, "Scoped", &enc(&token)).await;
    let of = "SELECT page_id FROM view.entity WHERE id = $1";
    let item: i64 = db.query_one(of, &[&item]).await.unwrap().get(0);
    let target = json!({"kind": "page", "id": item});
    let (about_item, _) = a_thread_on(&mut alice, &token, target).await;
    let before = a_page(&mut alice, &token, "Help:Before").await;
    let (_, guessed) = a_thread_on(&mut alice, &token, json!({"kind": "page", "id": before})).await;
    let mut check = async |when: &str, rights: &[(u64, [bool; 3])]| {
        for &(page, may) in rights {
            for ((c, token), may) in helpers.iter_mut().zip(may) {
                let path = format!("/acl/page/{page}");
                let limit = json!({"edit": {"group": "user"}});
                let body = json!({"restrictions": limit, "token": token});
                let r = c.rest("PUT", &path, Some(body)).await;
                let expected = if may {
                    StatusCode::OK
                } else {
                    StatusCode::FORBIDDEN
                };
                assert_eq!(r.status, expected, "{when}: {page}: {}", r.body);
            }
        }
    };
    check(
        "standing",
        &[
            (help, [true, false, false]),
            (project, [false, false, false]),
            (thread, [true, true, false]),
            (about_item, [false, false, true]),
            (guessed, [false, true, false]),
        ],
    )
    .await;
    let old = Row::of(&db, "before", What::Page(before), By::Nothing).await;
    for page in [thread, about_item, help, project] {
        let body = asked(&token, Some(json!(ALL)));
        erased_by(&mut alice, pages, &format!("/page/{page}/erase"), body).await;
    }
    let old = Old {
        partition: pages,
        offsets: &old.own,
        key: None,
        parts: &ALL,
        page_id: Some(before),
    };
    erased_as_before(&database, &app, old).await;
    drain(&database).await;
    check(
        "erased",
        &[
            (help, [true, false, false]),
            (project, [false, false, false]),
            (thread, [true, true, false]),
            (about_item, [false, false, true]),
            (guessed, [false, false, false]),
        ],
    )
    .await;
}

/// 01 §5.1; 09 §6.6 (0126 A83, A84): a move and an erasure that meet, of the page that is
/// moved or of the page above it, leave an `erase` record that says where the page stood
/// when it was erased. A move that came first is in it; one that came second is not: of
/// the page itself it is refused, and a subpage is out from under the page by it.
#[tokio::test(flavor = "multi_thread")]
async fn an_erasure_says_where_a_page_stood_whichever_of_it_and_a_move_came_first() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, mut anon) = unhurried("gonemeets").await;
    a_board_group(&app, &mut alice, &token).await;
    let db = direct(&database).await;
    let pages = partition_named(&db, "pages").await;
    save(&mut alice, &token, "Project:New", "Where they go.").await;
    let new = page_id(&mut alice, "Project:New").await;
    for (n, (moves_first, itself)) in [(true, true), (false, true), (true, false), (false, false)]
        .into_iter()
        .enumerate()
    {
        let case = format!("the move first: {moves_first}, of the page itself: {itself}");
        let (old, from) = (format!("Help:Old {n}"), format!("Help:Old {n}/Page"));
        let to = format!("Project:New/Page {n}");
        let mut ids = Vec::new();
        for title in [&old, &from] {
            save(&mut alice, &token, title, "A text.").await;
            ids.push(page_id(&mut alice, title).await);
        }
        let (above, page) = (ids[0], ids[1]);
        board_only(&mut alice, &token, &format!("page/{above}"), true).await;
        let target = if itself { page } else { above };
        let (mut c, form) = (again(&alice), goes(&enc(&from), &enc(&to), &token));
        let form = form + "&noredirect=1";
        let refused = itself && !moves_first;
        let moving = async move {
            let r = c.api_post(&form).await;
            if refused {
                assert_eq!(r["error"]["code"], "editconflict", "{r}");
            } else {
                assert!(r["move"]["to"].is_string(), "{r}");
            }
        };
        let (mut c, body) = (again(&alice), asked(&token, Some(json!(ALL))));
        let erasing = async move {
            erased_by(&mut c, pages, &format!("/page/{target}/erase"), body).await;
        };
        // The first of the two has the partition when it comes to the row, and the second
        // waits for the partition.
        let row = |id: u64| {
            format!(
                "SELECT 1 FROM view.page WHERE tenant = '{TENANT}' AND page_id = {id} FOR UPDATE"
            )
        };
        if moves_first {
            crossed(&database, row(page), moving, erasing).await;
        } else {
            crossed(&database, row(target), erasing, moving).await;
        }
        drain(&database).await;
        let last = async |what: &str, of: u64| -> Option<u64> {
            db.query_one(
                "SELECT max(\"offset\") FROM log.record
                  WHERE partition = $1 AND payload_type = $2 AND page_id = $3",
                &[&pages.cast_signed(), &what, &of.cast_signed()],
            )
            .await
            .unwrap()
            .get::<_, Option<i64>>(0)
            .map(i64::cast_unsigned)
        };
        let at = last("scatter:v0/erase", target).await.expect("an erasure");
        let moved = last("scatter:v0/page", page).await.expect("a page");
        assert_eq!(moved > at, !moves_first && !itself, "{case}");
        let stood = said(&db, (pages, at)).await.remove(0);
        if itself {
            let (ns, parent) = if moves_first { (4, new) } else { (12, above) };
            assert_eq!(stood.namespaces, [ns].into(), "{case}");
            assert_eq!(stood.pages, [parent].into(), "{case}");
            let hidden = !read_by(&mut anon, (pages, moved)).await;
            assert_eq!(hidden, !moves_first, "{case}: what the old parent hides");
        } else {
            let under = (!moves_first).then_some(page).into_iter().collect();
            assert_eq!(stood.encloses, under, "{case}");
            assert!(read_by(&mut anon, (pages, moved)).await, "{case}");
        }
    }
    rebuilds_alike(&database).await;
}

/// 09 §6.6, §9.2 (0126 A83, A84); 01 §5.4: a takedown leaves what the tenant wrote about a
/// source's item, and its own records. They answer to the source's graph, to the type the
/// item was of and to its own ACL, as they did before.
#[tokio::test(flavor = "multi_thread")]
async fn an_item_taken_down_answers_to_its_source_still() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, mut anon) = unhurried("gonesource").await;
    a_board_group(&app, &mut alice, &token).await;
    loaded_source(&database).await;
    let db = direct(&database).await;
    for label in ["Le premier", "Le second"] {
        let data = json!({"labels": {"fr": {"language": "fr", "value": label}}});
        let r = alice
            .api_post(&format!(
                "action=wbeditentity&id={LOADED}&data={}&token={}",
                enc(&data.to_string()),
                enc(&token)
            ))
            .await;
        assert_eq!(r["success"], 1, "{r}");
    }
    drain(&database).await;
    let source = partition_named(&db, "source/lb").await;
    let local = partition_named(&db, "local").await;
    let mut records = Vec::new();
    for partition in [source, local] {
        for offset in under(&db, partition, LOADED).await {
            records.push((partition, offset));
        }
    }
    assert!(records.len() >= 3, "{records:?}");
    let graph = "acl:graph:source/lb";
    for erased in [false, true] {
        if erased {
            let r = alice
                .rest(
                    "POST",
                    &format!("/entity/{LOADED}/mirror/erase"),
                    Some(asked(&token, None)),
                )
                .await;
            assert_eq!(r.status, StatusCode::OK, "{}", r.body);
            for wrote in ["erase", "hold"] {
                let offset = r.body[wrote]["offset"].as_u64();
                records.push((source, offset.unwrap_or_else(|| panic!("{}", r.body))));
            }
            drain(&database).await;
        }
        for rebuilt in [false, true] {
            if rebuilt {
                common::rebuild(&database).await;
                drain(&database).await;
            }
            let entity = format!("entity/{LOADED}");
            for target in [graph, "namespace/120", &entity] {
                for on in [true, false] {
                    if target == graph && on {
                        common::write_acl(&db, TENANT, graph, "board", "confidential", None).await;
                    } else if target == graph {
                        common::remove_acl(&db, TENANT, graph).await;
                    } else {
                        board_only(&mut alice, &token, target, on).await;
                    }
                    let mut shown = Vec::new();
                    for &at in &records {
                        let path = format!("/record/{}/{}", at.0, at.1);
                        let r = anon.rest("GET", &path, None).await;
                        if r.body["parts"].is_array() {
                            shown.push(at);
                        }
                    }
                    let expected = if on { vec![] } else { records.clone() };
                    let when = format!("{target} {on}, erased {erased}, rebuilt {rebuilt}");
                    assert_eq!(shown, expected, "{when}");
                    let listed = anon.rest("GET", "/activity?limit=500", None).await.body;
                    let listed = listed.to_string().contains(LOADED);
                    assert_eq!(listed, !on, "{when}");
                }
            }
        }
    }
    // The copy anyone may have withholds them all, and is accounted for.
    board_only(&mut alice, &token, "namespace/120", true).await;
    drain(&database).await;
    signed(&database).await;
    let dir = directory_of("gonesource");
    let export = bundle(&database, log_bundle::Scope::Export, dir.join("export")).await;
    assert_eq!(verified(&export).await.unaccounted, 0);
    let opened = scatter_integrity::bundle::Bundle::open(&export).unwrap();
    for (partition, offset) in records {
        let listed = opened
            .withheld()
            .get(&partition)
            .and_then(|l| l.get(&offset));
        assert_eq!(listed, Some(&None), "{partition}:{offset}");
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// 09 §6.6 (0126 A83): an `erase` record from before it said where a thing stood. What the
/// log still tells is used: a thread's own namespace, an entity's graph and the namespace
/// of its type, and for an ID its own ACL and a set. A page's namespace is in no record
/// that is left, so a restriction on it does not hide the page's, and nothing pretends
/// that it does; an ACL set on the page's ID hides them. Migration `0107_gone` gives an
/// instance that erased before it the rows a rebuild derives, and gives the events of
/// erasures by offset, and of the hiding of a file's version, what their record is about.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn an_older_erasure_is_hidden_by_what_the_log_still_tells() {
    // The second gives the table the column that it has now (0126 A85).
    const MIGRATIONS: [&str; 2] = ["0107_gone", "0112_talk_untitled"];
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, mut anon) = unhurried("gonebefore").await;
    let blobs = keep_files(&app, &database);
    a_board_group(&app, &mut alice, &token).await;
    loaded_source(&database).await;
    let db = direct(&database).await;
    let page = a_page(&mut alice, &token, "Project:Before").await;
    let subject = a_page(&mut alice, &token, "Help:Before").await;
    let on = json!({"kind": "page", "id": subject});
    let (thread, _) = a_thread_on(&mut alice, &token, on).await;
    let item = item(&mut alice, "before", &enc(&token)).await;
    let r = upload(
        &mut alice,
        &token,
        "Before.png",
        "ordinary",
        "A file.",
        &png(4),
    )
    .await;
    assert_eq!(r["upload"]["result"], "Success", "{r}");
    let file = page_id(&mut alice, "File:Before.png").await;
    drain(&database).await;

    let mut rows = Vec::new();
    for (name, what) in [
        ("page", What::Page(page)),
        ("thread", What::Page(thread)),
        ("item", What::Entity(item.clone())),
    ] {
        let mut row = Row::of(&db, name, what, By::Nothing).await;
        let old = Old {
            partition: row.partition,
            offsets: &row.own,
            key: (name == "item").then_some(item.as_str()),
            parts: if name == "item" {
                &ALL_OF_AN_ENTITY
            } else {
                &ALL
            },
            page_id: match row.what {
                What::Page(p) => Some(p),
                What::Entity(_) => None,
            },
        };
        let (_, at) = erased_as_before(&database, &app, old).await;
        row.erasures.push(at);
        rows.push(row);
    }
    // By offset, a comment of a page that stands; and a file's version, hidden.
    let standing = Row::of(&db, "subject", What::Page(subject), By::Nothing).await;
    let old = Old {
        partition: standing.partition,
        offsets: &standing.own[..1],
        key: None,
        parts: &["comment"],
        page_id: None,
    };
    erased_as_before(&database, &app, old).await;
    let version = alice
        .api("action=query&titles=File:Before.png&prop=revisions&rvprop=ids&rvlimit=1")
        .await;
    let version = version["query"]["pages"][0]["revisions"][0]["revid"].clone();
    let r = alice
        .api_post(&format!(
            "action=revisiondelete&type=revision&ids={version}&hide=comment&token={}",
            enc(&token)
        ))
        .await;
    assert_eq!(r["revisiondelete"]["status"], "Success", "{r}");
    erased_by_takedown(&mut alice, &token, LOADED).await;
    db.execute(
        "UPDATE view.gone SET entity_type = NULL WHERE id = $1",
        &[&LOADED],
    )
    .await
    .unwrap();
    drain(&database).await;

    let told = async |anon: &mut Client| {
        let mut out = Vec::new();
        for row in &rows {
            let mut n = 0;
            for &offset in row.own.iter().chain(&row.erasures) {
                n += usize::from(read_by(anon, (row.partition, offset)).await);
            }
            assert!(n == 0 || n == row.own.len() + 1, "{}: {n}", row.name);
            if n > 0 {
                out.push(row.name);
            }
        }
        out
    };
    let check = async |alice: &mut Client, anon: &mut Client| {
        for (target, shown) in [
            // Not known, and not guessed.
            ("namespace/4".to_string(), vec!["page", "thread", "item"]),
            (format!("page/{page}"), vec!["thread", "item"]),
            ("namespace/214".to_string(), vec!["page", "item"]),
            ("namespace/120".to_string(), vec!["page", "thread"]),
            (format!("entity/{item}"), vec!["page", "thread"]),
        ] {
            board_only(alice, &token, &target, true).await;
            assert_eq!(told(anon).await, shown, "{target}");
            board_only(alice, &token, &target, false).await;
            assert_eq!(told(anon).await, ["page", "thread", "item"], "{target}");
        }
    };
    check(&mut alice, &mut anon).await;

    // The instance as it was before the migration, which is then run.
    drain(&database).await;
    let written = common::views(&database, TENANT).await;
    let gone = async || -> i64 {
        db.query_one("SELECT count(*) FROM view.gone", &[])
            .await
            .unwrap()
            .get(0)
    };
    assert_eq!(gone().await, 4);
    db.execute("DROP TABLE view.gone", &[]).await.unwrap();
    let untold = db
        .execute(
            "UPDATE view.activity SET params = params - 'of'
              WHERE target_kind = 5 AND params -> 'of' ->> 'id' = ANY($1)",
            &[&[subject.to_string(), file.to_string()].as_slice()],
        )
        .await
        .unwrap();
    assert_eq!(untold, 2, "an erasure's event and a hiding's");
    for _ in 0..2 {
        let ran = "DELETE FROM ops.migration WHERE name = ANY($1)";
        db.execute(ran, &[&MIGRATIONS.as_slice()]).await.unwrap();
        let mut client = direct(&database).await;
        let applied = triplespace_db::migrator()
            .apply(&mut client)
            .await
            .expect("the migration");
        let ours = MIGRATIONS.map(|m| ("triplespace-db".to_string(), m.to_string()));
        assert_eq!(applied.applied, ours);
        common::alike(&written, &common::views(&database, TENANT).await);
    }
    check(&mut alice, &mut anon).await;
    let _ = std::fs::remove_dir_all(blobs);
}
