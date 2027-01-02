//! A talk page outlives the thread that began it (14 §1.3; 09 §6.6; 01 §5.3; 0126 A86). It
//! has the title its page had when that thread was begun, and does not follow the page to
//! another; and no record but that thread's tells when that was. So whoever could not read
//! the other threads there cannot once that one is erased, as they stand, rebuilt and
//! restored, and whoever could still can.

use std::collections::BTreeSet;

use triplespace_cli::log_bundle;
use triplespace_projections::erasure::{Erase, Targets};
use triplespace_projections::gone::Stood;

use super::erasure::{drain, partition_named, rebuilds_alike};
use super::erasure_basis::{AUTHORITY, Old, REASON, asked, erased_as, erased_by};
use super::erasure_copies::{bundle, directory_of};
use super::gone::{ALL, a_thread_on};
use super::gone_talk::{By, Wiki, ns};
use super::*;

impl Wiki {
    /// Begins a thread that is to be erased, and gives it and its talk page.
    async fn first(&mut self, target: Value) -> (u64, u64) {
        a_thread_on(&mut self.alice, &self.token, target).await
    }

    /// A page with a thread that is to be erased, and both.
    async fn first_on(&mut self, title: &str) -> (u64, u64) {
        let page = self.page(title).await;
        (page, self.first(on(page)).await.0)
    }

    /// A page with a thread that is to be erased, which then is moved.
    async fn first_before(&mut self, title: &str, to: &str) -> (u64, u64) {
        let made = self.first_on(title).await;
        self.moves(title, to).await;
        made
    }

    /// Erases a thread whole by an `erase` record that does not say which talk pages its
    /// records named, as one from before 0126 A86.
    async fn erase_thread_as_before(&self, thread: u64) {
        let partition = partition_named(&self.db, "pages").await;
        let key = thread.to_string();
        let records = scatter_log_postgres::log::read_by_key(&self.db, partition, &key);
        let records = records.await.unwrap();
        let mut stood = Stood::of_thread(&self.db, TENANT, thread, &records)
            .await
            .unwrap();
        stood[0].talks = None;
        let offsets: Vec<u64> = records.iter().map(|(offset, _)| *offset).collect();
        let erase = Erase {
            targets: Targets::Offsets(offsets.clone()),
            parts: Some(ALL.map(String::from).to_vec()),
            reason: REASON.into(),
            authority: AUTHORITY.into(),
            stood,
        };
        let old = Old {
            partition,
            offsets: &offsets,
            key: None,
            parts: &ALL,
            page_id: Some(thread),
        };
        erased_as(&self.database, &self.app, old, |public, attestation| {
            erase.body(public, attestation).unwrap()
        })
        .await;
    }

    /// Fails unless an instance restored from a backup of this one has the same views.
    async fn restores_alike(&self, name: &str) {
        drain(&self.database).await;
        super::who_reads::signed(&self.database).await;
        let dir = directory_of(name);
        let backup = bundle(
            &self.database,
            log_bundle::Scope::Backup,
            dir.join("backup"),
        )
        .await;
        let restored = fresh_database(&format!("{name}_restored")).await;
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
        let views = common::views(&self.database, TENANT).await;
        common::alike(&views, &common::views(&restored, TENANT).await);
        let _ = std::fs::remove_dir_all(dir);
    }
}

const MIGRATION: &str = "0114_talk_begun";

fn on(page: u64) -> Value {
    json!({"kind": "page", "id": page})
}

/// 09 §4.4, §6.6; 01 §5.3; 0126 §2 (A86): what hides a discussion hides it still once the
/// first one on its talk page is erased, though the page they are about has been moved since
/// that one was begun: the namespace of the talk page, a talk page above it, the user whose
/// it was, its own ACL and its page's. Nothing else comes to hide it. So it is where a
/// thread was first on a talk page by being moved there or listed there, where the second
/// was erased too, where the page came back, and where the talk page has another's title to
/// wait for.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn what_hides_a_discussion_hides_it_once_the_first_there_is_erased() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let mut w = Wiki::new("firstthread").await;
    let mut firsts = Vec::new();
    for (name, title, to) in [
        ("help", "Help:A", "Project:A"),
        ("user", "User:Bob/Notes", "Help:Notes"),
        ("over", "Query:Over", "Query:Away"),
        ("gone", "Help:K", "Project:K"),
        ("cut", "Help:L", "Project:L"),
    ] {
        let (page, first) = w.first_before(title, to).await;
        firsts.push(first);
        w.begin(name, page).await;
    }
    w.on_page("up", "Query:Up").await;
    let (page, first) = w.first_before("Query:Up/Down", "Query:Off").await;
    firsts.push(first);
    w.begin("down", page).await;
    w.on_page("low", "Query:Over/Low").await;

    let (page, first) = w.first_before("Help:B", "Project:B").await;
    firsts.extend([first, w.first(on(page)).await.0]);
    w.moves("Project:B", "User:Bob/B").await;
    w.begin("twice", page).await;
    let (page, first) = w.first_before("Help:C", "Project:C").await;
    firsts.push(first);
    w.begin("back", page).await;
    w.moves("Project:C", "Help:C").await;

    // One that was begun on one page and moved to another, where it was the first.
    let to = w.page("Project:F").await;
    let (page, first) = w.first_on("Help:E").await;
    firsts.push(first);
    w.post(
        &format!("/thread/{first}/move"),
        json!({"target": on(to), "keep": false}),
    )
    .await;
    w.moves("Help:E", "Project:E").await;
    w.moves("Project:F", "Help:F").await;
    w.begin("joined", to).await;
    w.begin("left", page).await;
    // One that another page lists, by its `create` or since.
    let lists = w.page("Help:J").await;
    let home = w.page("Help:I").await;
    let r = w
        .alice
        .rest(
            "POST",
            "/thread",
            Some(
                json!({"target": on(home), "also": [on(lists)], "subject": "Two",
                        "text": "A post.", "token": w.token}),
            ),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    firsts.push(r.body["thread"].as_u64().unwrap());
    let listed = w.page("Help:H").await;
    w.post(
        &format!("/thread/{}/attach", firsts.last().unwrap()),
        json!({"target": on(listed)}),
    )
    .await;
    w.moves("Help:J", "Project:J").await;
    w.moves("Help:H", "Project:H").await;
    w.begin("also", lists).await;
    w.begin("listed", listed).await;

    // One whose first thread was moved away and is listed there still, and a user's, whose
    // name was another when it was begun.
    let (page, first) = w.first_on("Help:M").await;
    firsts.push(first);
    w.post(
        &format!("/thread/{first}/move"),
        json!({"target": on(to), "keep": true}),
    )
    .await;
    w.moves("Help:M", "Project:M").await;
    w.begin("kept", page).await;
    account(&w.alice.router, "Dora", "Dora-password-7").await;
    let first = w.first(json!({"kind": "actor", "name": "Dora"})).await.0;
    firsts.push(first);
    let renamed = format!(
        "action=renameuser&user=Dora&newuser=Dorothy&token={}",
        enc(&w.token)
    );
    let r = w.alice.api_post(&renamed).await;
    assert!(r.get("error").is_none(), "{r}");
    w.talk("hers", json!({"kind": "actor", "name": "Dorothy"}), 0)
        .await;

    let id = item(&mut w.alice, "discussed", &enc(&w.token)).await;
    let about = "SELECT page_id FROM view.entity WHERE tenant = $1 AND id = $2";
    let about: i64 = w.db.query_one(about, &[&TENANT, &id]).await.unwrap().get(0);
    let about = about.cast_unsigned();
    firsts.push(w.first(on(about)).await.0);
    w.begin("item", about).await;

    // One of which an erasure takes the text and the summary, and not the thread.
    let (page, partly) = w.first_before("Help:O", "Project:O").await;
    w.begin("partly", page).await;

    w.on_page("onto", "Help:N").await;
    w.moves("Help:N", "Project:N").await;
    let (page, first) = w.first_before("Help:N", "User:Carol/N").await;
    firsts.push(first);
    w.begin("waits", page).await;
    let r = w
        .alice
        .api_post(&format!(
            "action=delete&pageid={}&token={}",
            w.of("cut").home,
            enc(&w.token)
        ))
        .await;
    assert!(r["delete"]["logid"].is_number(), "{r}");
    drain(&w.database).await;

    let by: Vec<(By, &[&str])> = vec![
        (By::Nothing, &["cut"]),
        (
            ns(13),
            &[
                "cut", "help", "twice", "back", "left", "also", "listed", "kept", "partly", "gone",
                "onto", "waits",
            ],
        ),
        (ns(5), &["cut", "joined"]),
        (ns(3), &["cut", "user", "hers"]),
        (ns(125), &["cut", "up", "down", "over", "low"]),
        (ns(121), &["cut", "item"]),
        (By::Name("Bob"), &["cut", "user"]),
        (By::Name("Dorothy"), &["cut", "hers"]),
        (By::Home("help"), &["cut", "help"]),
        (By::Home("over"), &["cut", "over", "low"]),
        (By::Subject("over"), &["cut", "over", "low"]),
        (By::Home("up"), &["cut", "up", "down"]),
        (By::Subject("up"), &["cut", "up", "down"]),
        (By::Home("waits"), &["cut", "waits"]),
        (By::Subject("joined"), &["cut", "joined"]),
    ];
    w.check("before", &by).await;
    for first in firsts {
        w.erase_thread(first).await;
    }
    let log = partition_named(&w.db, "pages").await;
    let body = asked(&w.token, Some(json!(["text", "comment"])));
    erased_by(&mut w.alice, log, &format!("/page/{partly}/erase"), body).await;
    drain(&w.database).await;
    w.check("erased", &by).await;
    for (name, titled) in [
        ("help", Some((13, "A"))),
        ("twice", Some((13, "B"))),
        ("back", Some((13, "C"))),
        ("joined", Some((5, "F"))),
        ("listed", Some((13, "H"))),
        ("kept", Some((13, "M"))),
        ("partly", Some((13, "O"))),
        ("hers", Some((3, "Dora"))),
        ("onto", Some((13, "N"))),
        ("waits", None),
    ] {
        let titled = titled.map(|(ns, title)| (ns, title.to_string()));
        assert_eq!(w.titled(name).await, titled, "{name}");
    }
    rebuilds_alike(&w.database).await;
    w.check("rebuilt", &by).await;
    w.restores_alike("firstthread").await;

    // The page goes too, and the one talk page that another waited for.
    let gone = w.of("gone").about;
    w.erase(gone).await;
    w.erase_thread(w.of("onto").thread).await;
    w.talks.retain(|t| t.name != "onto");
    let by: Vec<(By, Vec<&str>)> = by
        .into_iter()
        .map(|(by, hidden)| {
            let left = hidden.iter().copied().filter(|name| *name != "onto");
            (by, left.collect())
        })
        .collect();
    let by: Vec<(By, &[&str])> = by.iter().map(|(b, h)| (b.clone(), h.as_slice())).collect();
    drain(&w.database).await;
    let waited = Some((13, "N".to_string()));
    assert_eq!(w.titled("waits").await, waited);
    w.check("erased more", &by).await;
    rebuilds_alike(&w.database).await;
    assert_eq!(w.titled("waits").await, waited);
    w.check("rebuilt again", &by).await;
    w.restores_alike("firstthread2").await;
}

/// 01 §5.3; 14 §1.3; 0126 §2 (A86): the `erase` records from before they said which talk
/// pages a thread's records named. Where its page had one title while the talk page can have
/// been begun, a rebuild has the talk page there. Where it had more, the talk page is hidden
/// with the talk namespace of each, and not otherwise. Migration `0114_talk_begun` makes the
/// views of an instance that runs on say the same, and of one that was rebuilt by a version
/// that had each talk page where its page was when the next thread was begun.
#[tokio::test(flavor = "multi_thread")]
async fn a_talk_page_is_found_by_an_erasure_that_does_not_say_what_it_took() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let mut w = Wiki::new("firstthreadold").await;
    let mut firsts = Vec::new();
    let (page, first) = w.first_before("Help:A", "Project:A").await;
    firsts.push(first);
    w.begin("one", page).await;
    // The first was attached to another page after its own had been moved: any of its records
    // can have begun the talk page.
    let aside = w.page("Help:Aside").await;
    let (page, first) = w.first_before("Help:B", "Project:B").await;
    firsts.push(first);
    w.post(
        &format!("/thread/{first}/attach"),
        json!({"target": on(aside)}),
    )
    .await;
    w.begin("either", page).await;
    let (page, first) = w.first_before("User:Bob/C", "Query:C").await;
    firsts.push(first);
    w.post(
        &format!("/thread/{first}/attach"),
        json!({"target": on(aside)}),
    )
    .await;
    w.begin("his", page).await;
    w.on_page("below", "Query:C/Below").await;
    // Another page has the title since, and a talk page that waits for it.
    let (page, first) = w.first_before("Help:D", "Project:D").await;
    firsts.push(first);
    w.on_page("waits", "Help:D").await;
    w.begin("holds", page).await;
    w.on_page("public", "Help:Public").await;
    for first in firsts {
        w.erase_thread_as_before(first).await;
    }

    let by: Vec<(By, &[&str])> = vec![
        (By::Nothing, &[]),
        (ns(13), &["one", "either", "waits", "holds", "public"]),
        (ns(5), &["either"]),
        (ns(3), &["his"]),
        (ns(125), &["his", "below"]),
        (By::Name("Bob"), &["his"]),
        (By::Home("his"), &["his", "below"]),
        (By::Subject("his"), &["his", "below"]),
    ];
    let titles = [
        ("one", Some("A")),
        ("either", None),
        ("his", None),
        ("waits", None),
        ("holds", Some("D")),
    ];
    w.migrated_by(MIGRATION, "").await;
    for (name, title) in titles {
        let title = title.map(|t| (13, t.to_string()));
        assert_eq!(w.titled(name).await, title, "migrated: {name}");
    }
    w.check("migrated", &by).await;
    rebuilds_alike(&w.database).await;
    w.check("rebuilt", &by).await;

    // As the version before rebuilt it.
    let (one, either, his) = (w.of("one").home, w.of("either").home, w.of("his").home);
    let (holds, waits) = (w.of("holds").home, w.of("waits").home);
    w.migrated_by(
        MIGRATION,
        &format!(
            "UPDATE view.page SET ns = 5 WHERE page_id IN ({one}, {holds});
             INSERT INTO view.page (tenant, page_id, ns, title, content_model, latest_offset,
                                    latest_revid, latest_at, revisions, reserved)
             SELECT '{TENANT}', l.talk_page_id, n.ns, n.title, 'triplespace-talk',
                    l.latest_offset, l.latest_revid, l.latest_at, 0, false
               FROM view.talk_page_thread l
               JOIN (VALUES ({either}, 5, 'B'), ({his}, 125, 'C'), ({waits}, 13, 'D'))
                 AS n (talk, ns, title) ON n.talk = l.talk_page_id;
             DELETE FROM view.gone WHERE id IN ('{either}', '{his}', '{waits}');"
        ),
    )
    .await;
    for (name, title) in titles {
        let title = title.map(|t| (13, t.to_string()));
        assert_eq!(w.titled(name).await, title, "migrated again: {name}");
    }
    w.check("migrated after a rebuild", &by).await;
    rebuilds_alike(&w.database).await;
    w.restores_alike("firstthreadold").await;
}

/// 09 §4.4, §6.2; 01 §5.3; 0023 A35, A36; 0126 §2 (A86): a deletion that took the talk page of
/// a page or an entity holds for the threads there once the first of them is erased, before
/// the deletion or after it, and where the page has been moved; and the talk page comes back
/// by its own undeletion, and stays as its subject does.
#[tokio::test(flavor = "multi_thread")]
async fn what_a_deletion_took_stays_deleted_once_the_first_thread_there_is_erased() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let mut w = Wiki::new("firstthreadgone").await;
    let (before, page) = w.first_before("Help:A", "Project:A").await;
    w.begin("page", before).await;
    let (after, later_page) = w.first_before("Help:B", "Project:B").await;
    w.begin("later page", after).await;
    let mut items = Vec::new();
    for name in ["item", "later item"] {
        let id = item(&mut w.alice, name, &enc(&w.token)).await;
        let about = "SELECT page_id FROM view.entity WHERE tenant = $1 AND id = $2";
        let row = w.db.query_one(about, &[&TENANT, &id]).await.unwrap();
        let about = row.get::<_, i64>(0).cast_unsigned();
        let first = w.first(on(about)).await.0;
        w.begin(name, about).await;
        items.push((id, first));
    }
    let all: BTreeSet<&str> = w.talks.iter().map(|t| t.name).collect();
    assert_eq!(w.shown().await, all);

    w.erase_thread(page).await;
    w.erase_thread(items[0].1).await;
    let subjects = [
        "Project:A".to_string(),
        "Project:B".to_string(),
        format!("Item:{}", items[0].0),
        format!("Item:{}", items[1].0),
    ];
    let token = enc(&w.token);
    for title in &subjects {
        let form = format!(
            "action=delete&title={}&deletetalk=1&token={token}",
            enc(title)
        );
        let r = w.alice.api_post(&form).await;
        assert!(r["delete"]["logid"].is_number(), "{r}");
    }
    w.erase_thread(later_page).await;
    w.erase_thread(items[1].1).await;
    let none = BTreeSet::new();
    drain(&w.database).await;
    assert_eq!(w.shown().await, none, "deleted");
    rebuilds_alike(&w.database).await;
    assert_eq!(w.shown().await, none, "deleted and rebuilt");
    w.restores_alike("firstthreadgone").await;

    // The talk pages come back, each at the title its page had when it was begun, and what
    // they are about stays deleted.
    for title in [
        "Help talk:A".to_string(),
        "Help talk:B".to_string(),
        format!("Item talk:{}", items[0].0),
        format!("Item talk:{}", items[1].0),
    ] {
        let form = format!("action=undelete&title={}&token={token}", enc(&title));
        let r = w.alice.api_post(&form).await;
        assert_eq!(r["undelete"]["revisions"], 1, "{title}: {r}");
    }
    drain(&w.database).await;
    assert_eq!(w.shown().await, all, "undeleted");
    for title in &subjects[..2] {
        let r = w
            .anon
            .api(&format!("action=query&titles={}", enc(title)))
            .await;
        let pages = r["query"]["pages"].to_string();
        assert!(pages.contains("missing"), "{r}");
    }
    rebuilds_alike(&w.database).await;
    assert_eq!(w.shown().await, all, "undeleted and rebuilt");
}
