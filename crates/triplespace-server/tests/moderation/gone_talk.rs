//! A discussion outlives the page it is about (09 §4.4, §6.6; 0126 A85). The talk page is
//! named by that page, so an erasure of the page whole takes the name of it too, and no
//! record is left that a rebuild could take it from. Whoever could not read a discussion
//! before cannot after, as it is and rebuilt, and whoever could still can.

use std::collections::BTreeSet;

use triplespace_projections::erasure::{Erase, Targets};
use triplespace_projections::gone::Stood;

use super::battery::{purge_mark, queued_since};
use super::erasure::{drain, partition_named, rebuilds_alike};
use super::erasure_basis::{AUTHORITY, Old, REASON, asked, erased_as, erased_as_before, erased_by};
use super::gone::{
    ALL, What, a_board_group, a_page, a_thread_on, board_only, hide_name, unhurried,
};
use super::marker::{png, upload};
use super::moves::{move_page, save};
use super::waits::page_id;
use super::who_reads::keep_files;
use super::*;

const MIGRATION: &str = "0112_talk_untitled";

/// A discussion, its talk page or board, and the page or entity it was begun on.
#[derive(Debug, Clone)]
pub(super) struct Talk {
    pub(super) name: &'static str,
    pub(super) thread: u64,
    pub(super) home: u64,
    pub(super) about: u64,
}

/// A wiki with a discussion on each kind of thing there is to erase.
pub(super) struct Wiki {
    pub(super) database: String,
    pub(super) app: App,
    pub(super) alice: Client,
    pub(super) token: String,
    pub(super) anon: Client,
    pub(super) db: tokio_postgres::Client,
    pub(super) talks: Vec<Talk>,
    /// The entity ID of what the discussion `item` is about.
    item: String,
}

/// What is written in the title of each page that is erased, and nowhere else.
const TITLED: &str = "Zzgonetitle";

impl Wiki {
    pub(super) async fn new(name: &str) -> Self {
        let (database, app, mut alice, token, anon) = unhurried(name).await;
        a_board_group(&app, &mut alice, &token).await;
        for name in ["Bob", "Carol"] {
            account(&alice.router, name, &format!("{name}-password-7")).await;
        }
        let db = direct(&database).await;
        Self {
            database,
            app,
            alice,
            token,
            anon,
            db,
            talks: Vec::new(),
            item: String::new(),
        }
    }

    pub(super) async fn talk(&mut self, name: &'static str, target: Value, about: u64) {
        let (thread, home) = a_thread_on(&mut self.alice, &self.token, target).await;
        self.talks.push(Talk {
            name,
            thread,
            home,
            about,
        });
    }

    /// A page that no discussion is about yet.
    pub(super) async fn page(&mut self, title: &str) -> u64 {
        if title.starts_with("Query:") || title.starts_with("Board:") {
            save(&mut self.alice, &self.token, title, "{}").await;
            page_id(&mut self.alice, title).await
        } else {
            a_page(&mut self.alice, &self.token, title).await
        }
    }

    pub(super) async fn begin(&mut self, name: &'static str, about: u64) {
        self.talk(name, json!({"kind": "page", "id": about}), about)
            .await;
    }

    pub(super) async fn on_page(&mut self, name: &'static str, title: &str) {
        let about = self.page(title).await;
        self.begin(name, about).await;
    }

    pub(super) async fn moves(&mut self, from: &str, to: &str) {
        move_page(&mut self.alice, &self.token, from, to).await;
    }

    /// The title of the talk page a discussion is on, if it has one.
    pub(super) async fn titled(&self, name: &str) -> Option<(i32, String)> {
        let of = "SELECT ns, title FROM view.page WHERE tenant = $1 AND page_id = $2";
        let home = self.of(name).home.cast_signed();
        let row = self.db.query_opt(of, &[&TENANT, &home]).await.unwrap();
        row.map(|r| (r.get(0), r.get(1)))
    }

    pub(super) fn of(&self, name: &str) -> Talk {
        let found = self.talks.iter().find(|t| t.name == name);
        found.unwrap_or_else(|| panic!("no talk {name}")).clone()
    }

    pub(super) async fn post(&mut self, path: &str, mut body: Value) {
        let thread = path.split('/').nth(2).unwrap();
        let at = format!("/thread/{thread}");
        body["base"] = self.alice.rest("GET", &at, None).await.body["base"].clone();
        body["token"] = json!(self.token);
        let r = self.alice.rest("POST", path, Some(body)).await;
        assert!(r.status.is_success(), "{path}: {}", r.body);
    }

    /// Erases a page whole.
    pub(super) async fn erase(&mut self, page: u64) {
        let log = partition_named(&self.db, "pages").await;
        let body = asked(&self.token, Some(json!(ALL)));
        erased_by(&mut self.alice, log, &format!("/page/{page}/erase"), body).await;
    }

    /// Erases a thread whole.
    pub(super) async fn erase_thread(&mut self, thread: u64) {
        let of = "SELECT DISTINCT partition FROM log.record WHERE page_id = $1";
        let row = self.db.query_one(of, &[&thread.cast_signed()]).await;
        let log = row.unwrap().get::<_, i64>(0).cast_unsigned();
        let body = asked(&self.token, Some(json!(ALL)));
        erased_by(&mut self.alice, log, &format!("/page/{thread}/erase"), body).await;
    }

    /// What a discussion says of its home.
    async fn home(&mut self, thread: u64) -> Value {
        let path = format!("/thread/{thread}");
        self.anon.rest("GET", &path, None).await.body["home"].clone()
    }

    /// The offsets of a page's records.
    async fn records(&self, page: u64) -> (u64, Vec<u64>) {
        let log = partition_named(&self.db, "pages").await;
        let of = "SELECT \"offset\" FROM log.record WHERE partition = $1 AND page_id = $2
                   AND payload_type IN ('scatter:v0/page', 'scatter:v0/upload') ORDER BY 1";
        let rows = self
            .db
            .query(of, &[&log.cast_signed(), &page.cast_signed()])
            .await
            .unwrap();
        let offsets = rows.iter().map(|r| r.get::<_, i64>(0).cast_unsigned());
        (log, offsets.collect())
    }

    /// Erases a page whole by an `erase` record from before it said where the talk page
    /// stood (0126 A83), or, without `said`, from before it said where the page did.
    async fn erase_as_before(&self, page: u64, said: bool) {
        let (partition, offsets) = self.records(page).await;
        let old = Old {
            partition,
            offsets: &offsets,
            key: None,
            parts: &ALL,
            page_id: Some(page),
        };
        if !said {
            erased_as_before(&self.database, &self.app, old).await;
            return;
        }
        let erase = Erase {
            targets: Targets::Offsets(offsets.clone()),
            parts: Some(ALL.map(String::from).to_vec()),
            reason: REASON.into(),
            authority: AUTHORITY.into(),
            stood: Stood::of_page(&self.db, TENANT, page)
                .await
                .unwrap()
                .into_iter()
                .collect(),
        };
        erased_as(&self.database, &self.app, old, |public, attestation| {
            erase.body(public, attestation).unwrap()
        })
        .await;
    }

    /// The discussions a reader with no account is shown: by what each one says, by the
    /// lists and by its chain, which must agree.
    pub(super) async fn shown(&mut self) -> BTreeSet<&'static str> {
        let changes = "action=query&list=recentchanges&rclimit=500&rctype=edit|new&rcprop=ids";
        let changes = self.anon.api(changes).await;
        let listed: BTreeSet<u64> = changes["query"]["recentchanges"]
            .as_array()
            .unwrap_or_else(|| panic!("{changes}"))
            .iter()
            .filter_map(|c| c["pageid"].as_u64())
            .collect();
        let activity = self.anon.rest("GET", "/activity?limit=500", None).await;
        assert_eq!(activity.status, StatusCode::OK, "{}", activity.body);
        let activity = activity.body.to_string();
        let mut out = BTreeSet::new();
        for t in &self.talks {
            let r = self
                .anon
                .rest("GET", &format!("/thread/{}", t.thread), None)
                .await;
            let read = r.status == StatusCode::OK;
            let withheld = [StatusCode::NOT_FOUND, StatusCode::GONE].contains(&r.status);
            assert!(read || withheld, "{}: {}", r.status, r.body);
            assert_eq!(listed.contains(&t.thread), read, "{}: changes", t.name);
            let fed = activity.contains(&format!("\"{}\"", t.thread));
            assert_eq!(fed, read, "{}: activity", t.name);
            let refused = What::Page(t.thread).refused(&self.db).await;
            assert_eq!(!refused, read, "{}: its chain", t.name);
            if read {
                out.insert(t.name);
            }
        }
        out
    }

    /// What a discussion is about, as its ACL names it.
    fn subject(&self, name: &str) -> String {
        match name {
            "item" => format!("entity/{}", self.item),
            _ => format!("page/{}", self.of(name).about),
        }
    }

    async fn restrict(&mut self, by: &By, on: bool) {
        let target = match by {
            By::Nothing => return,
            By::Name(name) => return hide_name(&mut self.alice, &self.token, name, on).await,
            By::Acl(target) => target.clone(),
            By::Home(name) => format!("page/{}", self.of(name).home),
            By::Subject(name) if on => {
                let path = format!("/acl/{}", self.subject(name));
                let body = json!({"restrictions": {"read": {"group": "board"}}, "talk": true,
                                  "token": self.token});
                let r = self.alice.rest("PUT", &path, Some(body)).await;
                assert!(r.status.is_success(), "{}", r.body);
                return;
            }
            By::Subject(name) => self.subject(name),
        };
        board_only(&mut self.alice, &self.token, &target, on).await;
    }

    /// Fails unless each restriction leaves out the discussions it names here and no other.
    pub(super) async fn check(&mut self, when: &str, by: &[(By, &[&str])]) {
        for (by, hidden) in by {
            self.restrict(by, true).await;
            let shown = self.shown().await;
            let every: BTreeSet<&str> = self.talks.iter().map(|t| t.name).collect();
            let left_out: BTreeSet<&str> = every.difference(&shown).copied().collect();
            let hidden: BTreeSet<&str> = hidden.iter().copied().collect();
            assert_eq!(left_out, hidden, "{when}: {by:?}");
            self.restrict(by, false).await;
        }
    }

    /// Runs the migration on the instance as `sql` makes it, which is as it was before it.
    async fn migrate(&self, sql: &str) {
        self.migrated_by(MIGRATION, sql).await;
    }

    /// The same of another migration.
    pub(super) async fn migrated_by(&self, migration: &str, sql: &str) {
        drain(&self.database).await;
        self.db.batch_execute(sql).await.unwrap();
        // Twice, since it may run again.
        for _ in 0..2 {
            let ran = "DELETE FROM ops.migration WHERE name = $1";
            self.db.execute(ran, &[&migration]).await.unwrap();
            let mut client = direct(&self.database).await;
            let applied = triplespace_db::migrator().apply(&mut client).await;
            let ours = ("triplespace-db".to_string(), migration.to_string());
            assert_eq!(applied.expect("the migration").applied, [ours]);
        }
        triplespace_projections::common::bump_l0_epoch(&self.db, TENANT)
            .await
            .unwrap();
    }
}

/// What restricts a discussion.
#[derive(Debug, Clone)]
pub(super) enum By {
    Nothing,
    /// `PUT /acl/{target}`.
    Acl(String),
    /// The talk page or board of a discussion, by its own ACL.
    Home(&'static str),
    /// What a discussion is about, by an ACL that takes its talk page.
    Subject(&'static str),
    /// A user whose name is hidden.
    Name(&'static str),
}

pub(super) fn ns(n: i32) -> By {
    By::Acl(format!("namespace/{n}"))
}

/// A discussion on each kind of thing, and what each restriction hides of them.
async fn on_everything(w: &mut Wiki) -> Vec<(By, &'static [&'static str])> {
    w.on_page("public", "Help:Public").await;
    let public = w.of("public").about;
    w.on_page("page", &format!("Help:{TITLED} page")).await;
    w.on_page("above", &format!("Query:{TITLED}")).await;
    w.on_page("below", &format!("Query:{TITLED}/Below")).await;
    let moved = format!("Help:{TITLED} moved");
    w.on_page("moved", &moved).await;
    let to = format!("Project:{TITLED} moved");
    move_page(&mut w.alice, &w.token, &moved, &to).await;
    w.on_page("user", "User:Bob").await;
    w.on_page("note", "User:Bob/Notes").await;
    // Its title is the user's, whose page has it.
    w.talk("account", json!({"kind": "actor", "name": "Bob"}), 0)
        .await;
    w.on_page("board", &format!("Board:{TITLED}")).await;
    let id = item(&mut w.alice, "discussed", &enc(&w.token)).await;
    let about = "SELECT page_id FROM view.entity WHERE tenant = $1 AND id = $2";
    let about: i64 = w.db.query_one(about, &[&TENANT, &id]).await.unwrap().get(0);
    let about = about.cast_unsigned();
    w.item = id;
    w.talk("item", json!({"kind": "page", "id": about}), about)
        .await;
    // One begun here and moved to another page, and one that another page lists too.
    let on = json!({"kind": "page", "id": public});
    w.on_page("away", &format!("Project:{TITLED} away")).await;
    let path = format!("/thread/{}/move", w.of("away").thread);
    w.post(&path, json!({"target": on})).await;
    w.on_page("listed", &format!("Project:{TITLED} listed"))
        .await;
    let path = format!("/thread/{}/attach", w.of("listed").thread);
    w.post(&path, json!({"target": on})).await;
    // One whose talk page is deleted, and one whose talk page has not got its title.
    w.on_page("cut", &format!("Help:{TITLED} cut")).await;
    let r = w
        .alice
        .api_post(&format!(
            "action=delete&pageid={}&token={}",
            w.of("cut").home,
            enc(&w.token)
        ))
        .await;
    assert!(r["delete"]["logid"].is_number(), "{r}");
    let about = a_page(&mut w.alice, &w.token, "Help:Held").await;
    let r = w
        .alice
        .api_post(&format!(
            "action=protect&title={}&protections=create=sysop&token={}",
            enc("Help talk:Held"),
            enc(&w.token)
        ))
        .await;
    assert!(r["protect"]["title"].is_string(), "{r}");
    w.talk("held", json!({"kind": "page", "id": about}), about)
        .await;
    drain(&w.database).await;
    vec![
        (By::Nothing, &["cut"]),
        (ns(13), &["cut", "public", "page", "moved", "away", "held"]),
        (ns(5), &["cut", "listed"]),
        (ns(3), &["cut", "user", "note", "account"]),
        (ns(125), &["cut", "above", "below"]),
        (ns(121), &["cut", "item"]),
        (ns(310), &["cut", "board"]),
        (By::Home("page"), &["cut", "page"]),
        (By::Home("above"), &["cut", "above", "below"]),
        (By::Home("below"), &["cut", "below"]),
        (By::Home("board"), &["cut", "board"]),
        (By::Subject("above"), &["cut", "above", "below"]),
        (By::Subject("listed"), &["cut", "listed"]),
        (By::Subject("public"), &["cut", "public", "away"]),
        (By::Subject("item"), &["cut", "item"]),
        (By::Name("Bob"), &["cut", "user", "note", "account"]),
    ]
}

/// Erases whole everything a discussion of `w` is about but the one page that is public.
async fn erase_everything(w: &mut Wiki) {
    for t in w.talks.clone() {
        match t.name {
            "public" | "account" => {}
            "item" => {
                let id = w.item.clone();
                let log = partition_named(&w.db, "local").await;
                let parts = json!(["content", "comment", "attestation"]);
                let body = asked(&w.token, Some(parts));
                erased_by(&mut w.alice, log, &format!("/entity/{id}/erase"), body).await;
            }
            _ => w.erase(t.about).await,
        }
    }
    drain(&w.database).await;
}

/// 09 §4.4, §6.6, §9.2; 0126 §2 (A85); 01 §5.3: each restriction that reaches a discussion
/// hides it from a reader it keeps out, in every answer and list, before what the discussion
/// is about is erased whole, once it is, and after a rebuild; and no other discussion. The
/// restriction is asked as it stands: each is put in force and lifted again at each time.
/// The title of the talk page was the page's and is held nowhere once that is gone, so the
/// talk page answers to no title, and its discussions to their own. An item's talk page has
/// its ID for a title and keeps it.
#[tokio::test(flavor = "multi_thread")]
async fn a_discussion_is_hidden_as_before_once_what_it_is_about_is_erased() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let mut w = Wiki::new("gonediscussed").await;
    let by = on_everything(&mut w).await;
    w.check("before", &by).await;
    common::held_first(&w.database, &[TITLED]).await;

    erase_everything(&mut w).await;
    let titled = common::held_at(&w.database, &[TITLED]).await;
    assert_eq!(titled.len(), 0, "{titled:?}");
    w.check("erased", &by).await;
    for rebuilt in [false, true] {
        if rebuilt {
            rebuilds_alike(&w.database).await;
            w.check("rebuilt", &by).await;
        }
        let page = w.of("page");
        let home = w.home(page.thread).await;
        assert_eq!(home["talk_page_id"], page.home, "{home}");
        assert!(home["talk_page"].is_null(), "{home}");
        let item = w.of("item");
        let home = w.home(item.thread).await;
        assert_eq!(home["talk_page"]["ns"], 121, "{home}");
        // What was begun there can still be answered.
        let path = format!("/thread/{}", page.thread);
        let read = w.alice.rest("GET", &path, None).await;
        let first = read.body["posts"][0]["id"].clone();
        let path = format!("/thread/{}/post", page.thread);
        w.post(&path, json!({"text": "An answer.", "inReplyTo": first}))
            .await;
        drain(&w.database).await;
    }
}

/// 03 §10.5; 0127 §3 (A14); 0126 A85: a restriction on a talk page makes stale what a proxy
/// holds of the discussions under it, those too that are on a talk page whose page is gone.
#[tokio::test(flavor = "multi_thread")]
async fn a_restriction_reaches_the_kept_answers_of_what_was_under_it() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let mut w = Wiki::new("gonekept").await;
    w.on_page("above", "Query:Kept").await;
    w.on_page("below", "Query:Kept/Below").await;
    // The one below first, so that the one above encloses none that stands.
    for name in ["below", "above"] {
        let since = purge_mark(&w.db).await;
        w.erase(w.of(name).about).await;
        // Its discussion says where it is, by the title that went.
        let queued = queued_since(&w.db, since).await;
        let tag = format!("page:{}", w.of(name).thread);
        assert!(queued.contains(&tag), "{name}: no {tag} in {queued:?}");
    }
    drain(&w.database).await;
    for rebuilt in [false, true] {
        if rebuilt {
            rebuilds_alike(&w.database).await;
        }
        for by in [By::Home("above"), By::Subject("above")] {
            for on in [true, false] {
                let since = purge_mark(&w.db).await;
                w.restrict(&by, on).await;
                let queued = queued_since(&w.db, since).await;
                let tag = format!("page:{}", w.of("below").thread);
                assert!(queued.contains(&tag), "{by:?} {on}: no {tag} in {queued:?}");
            }
        }
    }
}

/// 09 §6.6; 01 §5.3; 0126 §2 (A85): talk pages are begun and get their titles after others
/// have lost theirs, and each answers then to what is above it, as one does where both have a
/// title. One that waited for its title is under the talk page that had lost its own before;
/// one begun on a page that is under one that is gone is under the talk page of that too, until
/// the page is moved; and one begun above another that has no title is over it. What a rebuild
/// writes is the same.
#[tokio::test(flavor = "multi_thread")]
async fn what_is_begun_or_named_later_answers_to_what_is_above_it() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let mut w = Wiki::new("gonelater").await;
    w.on_page("above", "Query:X").await;
    // The second waits for the title that the first has, whose page is at another now.
    w.on_page("first", "Query:X/B").await;
    w.moves("Query:X/B", "Query:Went").await;
    w.on_page("second", "Query:X/B").await;
    let [since, left, stays] = [
        w.page("Query:X/C").await,
        w.page("Query:X/D").await,
        w.page("Query:X/E").await,
    ];
    w.on_page("under", "Query:V/W").await;
    let over = w.page("Query:V").await;
    w.on_page("low", "Query:P/Q").await;
    let high = w.page("Query:P").await;
    w.on_page("holds", "Query:Z/B").await;
    w.moves("Query:Z/B", "Query:Held").await;
    w.on_page("waits", "Query:Z/B").await;
    // One that waits for a title that its own page has no longer either.
    w.on_page("old", "Help:Y").await;
    w.moves("Help:Y", "Help:Elsewhere").await;
    w.on_page("new", "Help:Y").await;
    w.moves("Help:Y", "Project:W").await;

    for name in ["above", "first", "under", "low", "old"] {
        w.erase(w.of(name).about).await;
    }
    assert_eq!(w.titled("second").await, Some((125, "X/B".into())));
    assert_eq!(w.titled("new").await, Some((13, "Y".into())));
    w.moves("Query:X/D", "Query:Left").await;
    w.moves("Query:P", "Query:R").await;
    for (name, about) in [
        ("since", since),
        ("left", left),
        ("stays", stays),
        ("over", over),
        ("high", high),
    ] {
        w.begin(name, about).await;
    }
    w.moves("Query:X/E", "Query:Stayed").await;
    w.on_page("later", "Query:Z").await;
    drain(&w.database).await;
    let by: Vec<(By, &[&str])> = vec![
        (By::Nothing, &[]),
        (
            By::Home("above"),
            &["above", "first", "second", "since", "stays"],
        ),
        (
            By::Subject("above"),
            &["above", "first", "second", "since", "stays"],
        ),
        (By::Home("over"), &["over", "under"]),
        (By::Subject("over"), &["over", "under"]),
        (By::Home("high"), &["high"]),
        (By::Home("later"), &["later", "holds", "waits"]),
        (By::Subject("later"), &["later", "holds", "waits"]),
        (ns(13), &["old", "new"]),
        (ns(5), &[]),
    ];
    w.check("begun", &by).await;
    rebuilds_alike(&w.database).await;
    w.check("rebuilt", &by).await;
    // A rebuild does not know where any of these stood until it comes to the record that took
    // it.
    for name in ["since", "stays", "over", "high", "second", "later", "new"] {
        w.erase(w.of(name).about).await;
    }
    drain(&w.database).await;
    w.check("erased", &by).await;
    rebuilds_alike(&w.database).await;
    w.check("erased and rebuilt", &by).await;
    // The last discussion of a talk page that waits takes it along.
    w.erase(w.of("waits").thread).await;
    drain(&w.database).await;
    rebuilds_alike(&w.database).await;
}

/// 09 §6.6; 0126 §2 (A85): an `erase` record from before it said where the talk page stood.
/// Where it says where the page did, and the page was never moved, its talk page was in the
/// talk namespace of that. Of any other the log does not say where the talk page was, so what
/// hides any namespace it can have been in hides its discussions. In one that has subpages no
/// such record tells what was above it or below it: it answers to each talk page there, and
/// each there that is a subpage to it, whenever they were begun. Nothing else hides them, and
/// where nothing is restricted they are read as before.
#[tokio::test(flavor = "multi_thread")]
async fn an_older_erasure_leaves_a_discussion_no_more_open_than_it_was() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let mut w = Wiki::new("gonetalkbefore").await;
    let blobs = keep_files(&w.app, &w.database);
    w.on_page("stands", "Query:Stands").await;
    w.on_page("below", "Query:Stands/Below").await;
    w.on_page("other", "Query:Other").await;
    w.on_page("help", "Help:Here").await;
    w.on_page("project", "Project:Here").await;
    w.on_page("bob", "User:Bob").await;
    w.on_page("moved", "Help:Went").await;
    move_page(&mut w.alice, &w.token, "Help:Went", "Project:Went").await;
    w.on_page("board", "Board:Here").await;
    w.on_page("untold", "Help:Untold").await;
    w.on_page("nested", "Query:Gone").await;
    w.on_page("orphan", "Query:Gone/Left").await;
    w.on_page("old board", "Board:Untold").await;
    w.on_page("upper", "Query:Upper").await;
    w.on_page("strayed", "Query:Upper/Down").await;
    w.moves("Query:Upper/Down", "Query:Off").await;
    let since = w.page("Query:Upper/Since").await;
    w.on_page("deep", "Query:Deep/Below").await;
    // An upload's record has no text, as a move's has none, and is none.
    let (comment, text) = ("ordinary", "A file.");
    let r = upload(&mut w.alice, &w.token, "Old.png", comment, text, &png(5)).await;
    assert_eq!(r["upload"]["result"], "Success", "{r}");
    let file = page_id(&mut w.alice, "File:Old.png").await;
    w.begin("file", file).await;
    drain(&w.database).await;
    for name in [
        "below", "other", "help", "project", "bob", "moved", "board", "upper", "deep", "file",
    ] {
        w.erase_as_before(w.of(name).about, true).await;
    }
    for name in ["untold", "nested", "old board"] {
        w.erase_as_before(w.of(name).about, false).await;
    }
    w.begin("since", since).await;
    w.on_page("later", "Query:Deep").await;
    drain(&w.database).await;
    // Where a talk page was in Query talk, for all a record tells, and those that stand there
    // under a title.
    let unplaced = [
        "below", "other", "moved", "untold", "nested", "upper", "deep",
    ];
    let and = |more: &[&'static str]| [&unplaced[..], more].concat();
    let by: Vec<(By, Vec<&str>)> = vec![
        (By::Nothing, vec![]),
        (ns(13), vec!["help", "moved", "untold", "nested"]),
        (ns(5), vec!["project", "moved", "untold", "nested"]),
        (ns(7), vec!["file", "moved", "untold", "nested"]),
        (ns(3), vec!["bob", "moved", "untold", "nested"]),
        (
            ns(125),
            and(&["stands", "orphan", "strayed", "since", "later"]),
        ),
        // Of no kind of page that these were.
        (ns(121), vec![]),
        (ns(310), vec!["board", "old board"]),
        (By::Name("Bob"), vec!["bob"]),
        (By::Name("Carol"), vec![]),
        (By::Home("stands"), and(&["stands"])),
        (By::Home("help"), vec!["help"]),
        (By::Home("later"), and(&["later"])),
        (By::Home("upper"), and(&["orphan", "strayed", "since"])),
        (By::Home("nested"), and(&["orphan", "strayed", "since"])),
        (By::Subject("moved"), and(&["orphan", "strayed", "since"])),
        (By::Home("orphan"), and(&["orphan"])),
    ];
    let by: Vec<(By, &[&str])> = by.iter().map(|(b, h)| (b.clone(), h.as_slice())).collect();
    w.check("erased", &by).await;
    rebuilds_alike(&w.database).await;
    w.check("rebuilt", &by).await;
    // An instance that was rebuilt before this knew nothing of these talk pages.
    w.migrate(
        "DELETE FROM view.gone g USING view.talk_page k
          WHERE k.tenant = g.tenant AND k.page_id::text = g.id AND k.target_id <> g.id;
         UPDATE view.gone g SET namespaces = '{}' FROM view.talk_page k
          WHERE k.tenant = g.tenant AND k.page_id::text = g.id AND k.target_id = g.id
            AND g.erase_offset IS NULL;
         ALTER TABLE view.gone DROP COLUMN deleted, DROP COLUMN waits;",
    )
    .await;
    w.check("migrated", &by).await;
    let _ = std::fs::remove_dir_all(blobs);
}

/// 09 §6.6; 0126 §2 (A85): migration `0112_talk_untitled`. An instance that was not rebuilt
/// since has each talk page's row still, with the title of the page that is gone: the
/// namespace is taken from it, and the title goes. One that was rebuilt has lost it, and the
/// title of an entity's talk page too, which it gets back.
#[tokio::test(flavor = "multi_thread")]
async fn a_migration_says_where_the_talk_pages_of_what_was_erased_stood() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let mut w = Wiki::new("gonetalkmigrated").await;
    let by = on_everything(&mut w).await;
    w.db.batch_execute(
        "CREATE SCHEMA kept;
         CREATE TABLE kept.page AS SELECT p.* FROM view.page p JOIN view.talk_page k
           USING (tenant, page_id) WHERE p.content_model = 'triplespace-talk';",
    )
    .await
    .unwrap();
    erase_everything(&mut w).await;
    let places = async |db: &tokio_postgres::Client| -> Vec<String> {
        // What was above one in Query talk and below it is not written.
        let rows = "SELECT (to_jsonb(g) - 'erase_offset' - CASE WHEN g.namespaces = '{125}'
                            THEN '{pages,subjects,encloses}'::text[] ELSE '{}' END)::text
                    FROM view.gone g
                    UNION ALL
                    SELECT p.page_id || ' is ' || p.ns || ':' || p.title FROM view.page p
                    WHERE p.content_model = 'triplespace-talk' ORDER BY 1";
        let rows = db.query(rows, &[]).await.unwrap();
        rows.iter().map(|r| r.get(0)).collect()
    };
    let written = places(&w.db).await;
    let untold = "DELETE FROM view.gone g USING view.talk_page k
                   WHERE k.tenant = g.tenant AND k.page_id::text = g.id AND k.target_id <> g.id;
                  ALTER TABLE view.gone DROP COLUMN deleted, DROP COLUMN waits;";
    w.migrate(&format!(
        "DELETE FROM view.page WHERE content_model = 'triplespace-talk'
           AND page_id NOT IN (SELECT page_id FROM kept.page);
         INSERT INTO view.page SELECT * FROM kept.page ON CONFLICT DO NOTHING; {untold}"
    ))
    .await;
    assert_eq!(places(&w.db).await, written);
    let titled = common::held_at(&w.database, &[TITLED]).await;
    assert_eq!(titled.len(), 0, "{titled:?}");
    // The one above may have been below any other, for all that is told of it.
    let by: Vec<(By, Vec<&str>)> = by
        .into_iter()
        .map(|(by, hidden)| {
            let more = matches!(by, By::Home("below")).then_some("above");
            (by, hidden.iter().copied().chain(more).collect())
        })
        .collect();
    let now: Vec<(By, &[&str])> = by.iter().map(|(b, h)| (b.clone(), h.as_slice())).collect();
    w.check("migrated", &now).await;

    let item = w.of("item").home;
    w.migrate(&format!(
        "DELETE FROM view.page WHERE page_id = {item}; {untold}"
    ))
    .await;
    // What was moved may have been begun on anywhere, and the rest is as it was.
    let by: Vec<(By, Vec<&str>)> = by
        .into_iter()
        .map(|(by, hidden)| {
            let anywhere = matches!(&by, By::Acl(t) if t != "namespace/121" && t != "namespace/310")
                || matches!(by, By::Home("above" | "below") | By::Subject("above"));
            let more = (anywhere && !hidden.contains(&"moved")).then_some("moved");
            (by, hidden.iter().copied().chain(more).collect())
        })
        .collect();
    let by: Vec<(By, &[&str])> = by.iter().map(|(b, h)| (b.clone(), h.as_slice())).collect();
    w.check("migrated after a rebuild", &by).await;
    let home = w.home(w.of("item").thread).await;
    assert_eq!(home["talk_page"]["ns"], 121, "{home}");
}

/// 01 §5.3; 0126 §2 (A85): migration `0112_talk_untitled`, of a talk page that waits for its
/// title. It waits for the one its page had when it was begun, and gets no other: where the
/// page was moved since, or the user renamed, it stays without one, and where it can be is not
/// known.
#[tokio::test(flavor = "multi_thread")]
async fn a_migration_gives_a_talk_page_no_title_it_never_had() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let mut w = Wiki::new("gonewaiting").await;
    w.on_page("above", "Query:N").await;
    w.on_page("gone", "Query:Deep").await;
    w.on_page("first", "Query:N/B").await;
    w.moves("Query:N/B", "Query:Went").await;
    w.on_page("waits", "Query:N/B").await;
    for (first, second, title, to) in [
        ("holds", "moved", "Help:Y", "Project:W"),
        ("held", "kept", "Help:V", ""),
    ] {
        w.on_page(first, title).await;
        w.moves(title, &format!("{title} elsewhere")).await;
        w.on_page(second, title).await;
        if !to.is_empty() {
            w.moves(title, to).await;
        }
    }
    w.on_page("theirs", "User:Bob").await;
    w.talk("bob", json!({"kind": "actor", "name": "Bob"}), 0)
        .await;
    let to = format!(
        "action=renameuser&user=Bob&newuser=Robert&token={}",
        enc(&w.token)
    );
    let r = w.alice.api_post(&to).await;
    assert!(r.get("error").is_none(), "{r}");
    w.on_page("freed", "User:Robert").await;
    w.erase_as_before(w.of("gone").about, true).await;
    let (held, freed) = (w.of("held"), w.of("freed"));
    w.db.batch_execute(&format!(
        "CREATE SCHEMA kept;
         CREATE TABLE kept.page AS SELECT * FROM view.page WHERE page_id IN ({}, {});",
        held.home, freed.home
    ))
    .await
    .unwrap();
    w.erase_as_before(held.about, true).await;
    w.erase_as_before(freed.about, true).await;
    w.migrate(&format!(
        "DELETE FROM view.gone g USING view.talk_page k
          WHERE k.tenant = g.tenant AND k.page_id::text = g.id AND k.target_id <> g.id;
         ALTER TABLE view.gone DROP COLUMN deleted, DROP COLUMN waits;
         DELETE FROM view.page WHERE page_id = {};
         INSERT INTO view.page SELECT * FROM kept.page;",
        w.of("kept").home
    ))
    .await;
    assert_eq!(w.titled("held").await, None);
    assert_eq!(w.titled("kept").await, Some((13, "V".into())));
    assert_eq!(w.titled("moved").await, None);
    assert_eq!(w.titled("bob").await, None);
    let by: Vec<(By, &[&str])> = vec![
        (By::Nothing, &[]),
        (ns(13), &["holds", "moved", "held", "kept"]),
        (ns(5), &["moved"]),
        (ns(3), &["theirs", "bob", "freed", "moved"]),
        (
            By::Home("above"),
            &["above", "gone", "first", "waits", "moved"],
        ),
        (By::Home("gone"), &["gone", "first", "waits", "moved"]),
        (By::Home("waits"), &["gone", "waits", "moved"]),
    ];
    w.check("migrated", &by).await;
    // A rebuild comes to know where the one is that the migration does not, and not where the
    // one was that had its title still.
    common::rebuild(&w.database).await;
    assert_eq!(w.titled("kept").await, Some((13, "V".into())));
    assert_eq!(w.titled("moved").await, None);
    assert_eq!(w.titled("bob").await, None);
    let by: Vec<(By, &[&str])> = vec![
        (By::Nothing, &[]),
        (ns(13), &["holds", "moved", "held", "kept"]),
        (ns(5), &["held"]),
        (ns(3), &["theirs", "bob", "freed", "held"]),
        (
            By::Home("above"),
            &["above", "gone", "first", "waits", "held"],
        ),
        (By::Home("gone"), &["gone", "first", "waits", "held"]),
        (By::Home("waits"), &["gone", "waits", "held"]),
    ];
    w.check("rebuilt", &by).await;
}

/// 14 §2; 09 §5.3, §6.6 (0126 A85): a discussion is listed on a page beside its own, and that
/// listing names the page. Whoever might not know of it before the page was erased may not
/// after, as it is and rebuilt; whoever might still may.
#[tokio::test(flavor = "multi_thread")]
async fn a_listing_is_left_out_as_before_once_its_page_is_erased() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let mut w = Wiki::new("gonelisting").await;
    w.on_page("open", "Help:Open").await;
    let thread = w.of("open").thread;
    let carols = w.page("User:Carol").await;
    let to = json!({"target": {"kind": "page", "id": carols}});
    w.post(&format!("/thread/{thread}/attach"), to).await;
    for when in ["live", "erased", "rebuilt"] {
        match when {
            "erased" => w.erase(carols).await,
            "rebuilt" => rebuilds_alike(&w.database).await,
            _ => {}
        }
        for (by, listed) in [(ns(3), 0), (By::Nothing, 1)] {
            w.restrict(&by, true).await;
            let r = w.anon.rest("GET", &format!("/thread/{thread}"), None).await;
            assert_eq!(r.status, StatusCode::OK, "{when}, {by:?}: {}", r.body);
            let listings = r.body["listings"].as_array().unwrap();
            assert_eq!(listings.len(), listed, "{when}, {by:?}: {}", r.body);
            w.restrict(&by, false).await;
        }
    }
}

/// 09 §5.2 (0126 A85): a talk page that was deleted is deleted still in a rebuild, where the
/// thread that began it was erased since and its row comes with a later one.
#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_talk_page_is_deleted_still_without_its_first_thread() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let mut w = Wiki::new("gonefirst").await;
    w.on_page("first", "Help:Deleted").await;
    let first = w.of("first");
    let form = format!(
        "action=delete&pageid={}&reason=r&token={}",
        first.home,
        enc(&w.token)
    );
    let r = w.alice.api_post(&form).await;
    assert!(r.get("error").is_none(), "{r}");
    w.begin("second", first.about).await;
    assert_eq!(w.of("second").home, first.home);
    w.erase_thread(first.thread).await;
    drain(&w.database).await;
    for when in ["live", "rebuilt"] {
        if when == "rebuilt" {
            common::rebuild(&w.database).await;
            drain(&w.database).await;
        }
        let of = "SELECT deleted FROM view.page WHERE page_id = $1";
        let row = w.db.query_one(of, &[&first.home.cast_signed()]).await;
        assert!(row.unwrap().get::<_, bool>(0), "{when}");
        let activity = w.anon.rest("GET", "/activity?limit=500", None).await.body;
        let second = format!("\"{}\"", w.of("second").thread);
        assert!(
            !activity.to_string().contains(&second),
            "{when}: {activity}"
        );
    }
}
