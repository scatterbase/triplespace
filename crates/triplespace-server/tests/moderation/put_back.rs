//! No act puts back a text that is hidden or erased (0126 §2, A67; 09 §6.3, §6.7): not a
//! rollback, a job's revert, an import onto the page, an edit that adds to the text or a
//! file's revert, whoever asks, and not in the window between the act's reading the text
//! and its writing it.

use super::erasure::{
    drain, erase, labels_of, mirror_dump, mirror_sync, rebuilds_alike, record_of,
};
use super::moves::{ask, moderated, move_page, save, text_of_revision};
use super::*;

/// What the hidden texts of these tests say, in a word no other text has.
const LIBEL: &str = "zz9putback";

/// The instance of [`moderated`], with Bob, an editor, and his token.
pub(super) async fn with_bob(name: &str) -> (String, App, Client, String, Client, String, Client) {
    let (database, app, alice, token, anon) = moderated(name).await;
    let mut bob = account(&alice.router, "Bob", "bob-secret-1234").await;
    let bobs = bob.csrf().await;
    (database, app, alice, token, bob, bobs, anon)
}

/// Another client of the same session, for a request that waits beside others.
pub(super) fn again(c: &Client) -> Client {
    Client {
        router: c.router.clone(),
        cookie: c.cookie.clone(),
    }
}

/// `action=rollback` of Bob's edits to `title`.
pub(super) async fn roll_back(c: &mut Client, title: &str) -> Value {
    let t = c.api("action=query&meta=tokens&type=rollback").await;
    let token = t["query"]["tokens"]["rollbacktoken"]
        .as_str()
        .unwrap_or_else(|| panic!("{t}"))
        .to_string();
    c.api_post(&format!(
        "action=rollback&title={}&user=Bob&token={}",
        enc(title),
        enc(&token)
    ))
    .await
}

/// The latest text of a page as `c` is shown it.
pub(super) async fn latest(c: &mut Client, title: &str) -> Option<String> {
    let r = c
        .api(&format!(
            "action=query&prop=revisions&titles={}&rvprop=content&rvslots=main&rvlimit=1",
            enc(title)
        ))
        .await;
    r["query"]["pages"][0]["revisions"][0]["slots"]["main"]["content"]
        .as_str()
        .map(str::to_string)
}

/// How many records of the tenant's log hold the libel.
async fn told(database: &str) -> i64 {
    let db = direct(database).await;
    db.query_one(
        "SELECT count(*) FROM log.record
         WHERE position(convert_to($1, 'UTF8') IN body) > 0",
        &[&LIBEL],
    )
    .await
    .unwrap()
    .get(0)
}

/// A connection of its own in a transaction that holds one of the tenant's partitions, as
/// another write to it does: what writes there waits until [`Holder::release`].
struct Holder(tokio_postgres::Client);

impl Holder {
    async fn of(database: &str, partition: &str) -> Self {
        let db = direct(database).await;
        db.batch_execute("BEGIN").await.unwrap();
        db.execute(
            "SELECT 1 FROM log.partition WHERE tenant = $1 AND name = $2 FOR UPDATE",
            &[&TENANT, &partition],
        )
        .await
        .unwrap();
        Self(db)
    }

    async fn release(self) {
        self.0.batch_execute("COMMIT").await.unwrap();
    }
}

/// Long enough for a request just sent to have read what it reads and to wait.
async fn pause() {
    tokio::time::sleep(std::time::Duration::from_millis(700)).await;
}

/// Runs the one job that waits.
pub(super) async fn run_job(app: &App) {
    let ran = triplespace_api_ingest::jobs::run_once(
        app.store(),
        app.pipeline(),
        &triplespace_api_ingest::jobs::Runner::new("runner test"),
        triplespace_cli::common::now,
    )
    .await
    .expect("the pass")
    .expect("a job waited");
    assert_eq!(ran.error, None);
}

/// Closes a batch and asks for its revert; the revert's job.
pub(super) async fn ask_revert(c: &mut Client, token: &str, batch: u64) -> u64 {
    for act in ["close", "revert"] {
        let r = c
            .rest(
                "POST",
                &format!("/jobs/{batch}/{act}"),
                Some(json!({"token": token})),
            )
            .await;
        // A batch that was closed before stays closed.
        assert!(
            r.status == StatusCode::OK || (act == "close" && r.status == StatusCode::CONFLICT),
            "{act}: {}",
            r.body
        );
        if act == "revert" {
            return r.body["job"]
                .as_u64()
                .unwrap_or_else(|| panic!("{}", r.body));
        }
    }
    unreachable!()
}

/// What a revert came to: how many records it took back, and the reasons of the rest.
pub(super) async fn reverted(c: &mut Client, revert: u64) -> (u64, Vec<String>) {
    let r = c.rest("GET", &format!("/jobs/{revert}"), None).await;
    let counts = &r.body["counts"];
    (
        counts["reverted"]
            .as_u64()
            .unwrap_or_else(|| panic!("{}", r.body)),
        counts["skipped"]
            .as_array()
            .unwrap_or_else(|| panic!("{}", r.body))
            .iter()
            .map(|s| s["reason"].as_str().unwrap().to_string())
            .collect(),
    )
}

/// 0126 §2 (A67); 09 §6.7: a rollback whose target's text is hidden is refused as
/// MediaWiki refuses it (`notvisiblerev`), whoever asks, one who reads the text among
/// them, and whether it is hidden on the revision rolled back to, suppressed, or, where
/// that revision is a move, on the record that holds its text or on the move. Nothing is
/// written. After a rebuild it is refused still; shown again, it is rolled back to.
#[tokio::test(flavor = "multi_thread")]
async fn a_rollback_to_a_hidden_text_is_refused() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, mut bob, bobs, mut anon) = with_bob("putbackroll").await;
    let mut carol = account(&alice.router, "Carol", "carol-secret-1234").await;
    grant(&app, "Carol", "sysop").await;

    let stay = save(&mut alice, &token, "Project:Stay", &format!("A {LIBEL}.")).await;
    save(&mut bob, &bobs, "Project:Stay", "Fixed.").await;
    let held = save(&mut alice, &token, "Project:Left", &format!("A {LIBEL}.")).await;
    let moved = move_page(&mut alice, &token, "Project:Left", "Project:Moved").await;
    save(&mut bob, &bobs, "Project:Moved", "Fixed.").await;
    let before = told(&database).await;
    assert_eq!(before, 2);

    let refused = async |alice: &mut Client, carol: &mut Client, title: &str, when: &str| {
        for c in [alice, carol] {
            let r = roll_back(c, title).await;
            assert_eq!(r["error"]["code"], "notvisiblerev", "{when}, {title}: {r}");
        }
        assert_eq!(told(&database).await, before, "{when}, {title}");
    };
    for (title, revid, suppress) in [
        ("Project:Stay", stay, "no"),
        ("Project:Stay", stay, "yes"),
        ("Project:Moved", held, "no"),
        ("Project:Moved", moved, "no"),
    ] {
        let r = alice
            .api_post(&format!(
                "action=revisiondelete&type=revision&ids={revid}&hide=content\
                 &suppress={suppress}&token={}",
                enc(&token)
            ))
            .await;
        assert_eq!(r["revisiondelete"]["items"][0]["status"], "Success", "{r}");
        refused(&mut alice, &mut carol, title, "live").await;
        assert_eq!(latest(&mut anon, title).await.as_deref(), Some("Fixed."));
        if title == "Project:Moved" {
            text_of_revision(&mut alice, &token, "show", revid).await;
        }
    }
    text_of_revision(&mut alice, &token, "hide", held).await;
    drain(&database).await;
    rebuilds_alike(&database).await;
    for title in ["Project:Stay", "Project:Moved"] {
        refused(&mut alice, &mut carol, title, "after a rebuild").await;
    }
    for (title, revid) in [("Project:Stay", stay), ("Project:Moved", held)] {
        text_of_revision(&mut alice, &token, "show", revid).await;
        let r = roll_back(&mut carol, title).await;
        assert_eq!(r["rollback"]["records"], 1, "{r}");
        assert_eq!(
            latest(&mut anon, title).await,
            Some(format!("A {LIBEL}.")),
            "{title}"
        );
    }
}

/// 0126 §2 (A67); 0104 §3; 09 §6.8: a job's revert leaves a page and an entity as they are
/// where what the job replaced is hidden, and lists each with the reason. An entity's
/// rollback is refused likewise. Shown again, they are taken back.
#[tokio::test(flavor = "multi_thread")]
async fn a_revert_to_a_hidden_state_is_skipped() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, mut bob, bobs, mut anon) =
        with_bob("putbackrevert").await;
    grant(&app, "Bob", "sysop").await;
    let (t, b) = (enc(&token), enc(&bobs));
    let page = save(&mut alice, &token, "Project:Swept", &format!("A {LIBEL}.")).await;
    let q = item(&mut alice, &format!("A {LIBEL}"), &t).await;
    let last = async |c: &mut Client| {
        let e = c.api(&format!("action=wbgetentities&ids={q}")).await;
        (
            e["entities"][&q]["lastrevid"].as_u64().unwrap(),
            e["entities"][&q]["labels"]["en"]["value"]
                .as_str()
                .unwrap()
                .to_string(),
        )
    };
    let (slander, _) = last(&mut alice).await;
    let r = bob
        .api_post(&format!(
            "action=edit&title=Project:Swept&text=Swept.&batch=sweep&token={b}"
        ))
        .await;
    let batch = r["batch"].as_u64().unwrap_or_else(|| panic!("{r}"));
    let r = bob
        .api_post(&format!(
            "action=wbsetlabel&id={q}&language=en&value=Swept&batch=sweep&token={b}"
        ))
        .await;
    assert_eq!(r["success"], 1, "{r}");
    let before = told(&database).await;
    assert_eq!(before, 2);
    for r in [page, slander] {
        text_of_revision(&mut alice, &token, "hide", r).await;
    }

    let revert = ask_revert(&mut bob, &bobs, batch).await;
    run_job(&app).await;
    let (back, left) = reverted(&mut bob, revert).await;
    assert_eq!(
        (back, left),
        (
            0,
            vec![
                "the previous state is hidden".to_string(),
                "the previous text is hidden".to_string()
            ]
        )
    );
    assert_eq!(told(&database).await, before);
    assert_eq!(
        latest(&mut anon, "Project:Swept").await.as_deref(),
        Some("Swept.")
    );
    assert_eq!(last(&mut anon).await.1, "Swept");
    // The entity's rollback, by one who reads what is hidden.
    let r = roll_back(&mut alice, &format!("Item:{q}")).await;
    assert_eq!(r["error"]["code"], "notvisiblerev", "{r}");
    assert_eq!(told(&database).await, before);

    for r in [page, slander] {
        text_of_revision(&mut alice, &token, "show", r).await;
    }
    let revert = ask_revert(&mut bob, &bobs, batch).await;
    run_job(&app).await;
    assert_eq!(reverted(&mut bob, revert).await, (2, Vec::new()));
    assert_eq!(
        latest(&mut anon, "Project:Swept").await,
        Some(format!("A {LIBEL}."))
    );
    assert_eq!(last(&mut anon).await.1, format!("A {LIBEL}"));
}

/// 0126 §2 (A77); 09 §6.7: a job's revert moves no page back to a title that is hidden:
/// where the job's move is hidden, which is what the log then keeps from everyone, or the
/// earlier move that gave the page that title. The page is listed with the reason, whoever
/// asks; shown, it is moved back. A page's first text says nothing of its title: hidden,
/// it holds no move back.
#[tokio::test(flavor = "multi_thread")]
async fn a_revert_moves_nothing_back_to_a_hidden_title() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, mut anon) = moderated("putbacktitle").await;
    grant(&app, "Alice", "sysop").await;
    let bad = format!("Project:A {LIBEL}");
    let mut hidden = Vec::new();
    // Made under the title, and moved to it before.
    save(&mut alice, &token, &bad, "One.").await;
    save(&mut alice, &token, "Project:Plain", "Two.").await;
    hidden.push(move_page(&mut alice, &token, "Project:Plain", &format!("{bad} too")).await);
    let first = save(&mut alice, &token, "Project:Third", "Three.").await;
    let mut batch = None;
    for (from, to) in [
        (bad.clone(), "Project:Good one"),
        (format!("{bad} too"), "Project:Good two"),
        ("Project:Third".to_string(), "Project:Good three"),
    ] {
        let r = alice
            .api_post(&format!(
                "action=move&from={}&to={}&noredirect=1&batch=mv&token={}",
                enc(&from),
                enc(to),
                enc(&token)
            ))
            .await;
        assert!(r["move"]["to"].is_string(), "{r}");
        batch = r["batch"].as_u64().or(batch);
    }
    let batch = batch.expect("the moves' batch");
    hidden.push(
        super::moves::history(&mut alice, "Project:Good one").await[1]["revid"]
            .as_u64()
            .unwrap(),
    );
    for r in hidden.iter().chain([&first]) {
        text_of_revision(&mut alice, &token, "hide", *r).await;
    }
    let titles = async |anon: &mut Client| {
        let r = anon
            .api("action=query&list=allpages&apnamespace=4&aplimit=50")
            .await;
        r["query"]["allpages"].to_string()
    };
    let revert = ask_revert(&mut alice, &token, batch).await;
    run_job(&app).await;
    assert_eq!(
        reverted(&mut alice, revert).await,
        (
            1,
            vec![
                "the previous title is hidden".to_string(),
                "the previous title is hidden".to_string()
            ]
        )
    );
    let listed = titles(&mut anon).await;
    assert!(!listed.contains(LIBEL), "{listed}");
    assert!(listed.contains("Third"), "{listed}");
    drain(&database).await;
    rebuilds_alike(&database).await;

    for r in &hidden {
        text_of_revision(&mut alice, &token, "show", *r).await;
    }
    let revert = ask_revert(&mut alice, &token, batch).await;
    run_job(&app).await;
    let (back, _) = reverted(&mut alice, revert).await;
    assert_eq!(back, 2);
    assert_eq!(titles(&mut anon).await.matches(LIBEL).count(), 2);
}

/// 0104 §3 (A25, A27); 0126 A77: a job's move left a redirect, and the page stays where it
/// is because the title it would go back to is hidden. The redirect stays too, and is
/// listed, so that the old title goes on leading to the page; before, it was deleted and
/// the move then left. Shown, the redirect goes and the page is back.
#[tokio::test(flavor = "multi_thread")]
async fn a_revert_keeps_the_redirect_of_a_move_it_leaves() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (_database, app, mut alice, token, mut anon) = moderated("putbackredirect").await;
    grant(&app, "Alice", "sysop").await;
    let bad = format!("Project:A {LIBEL}");
    save(&mut alice, &token, &bad, "One.").await;
    let r = alice
        .api_post(&format!(
            "action=move&from={}&to=Project:Good&batch=mv&token={}",
            enc(&bad),
            enc(&token)
        ))
        .await;
    assert!(r["move"]["to"].is_string(), "{r}");
    let batch = r["batch"].as_u64().expect("the move's batch");
    let moved = super::moves::history(&mut alice, "Project:Good").await[1]["revid"]
        .as_u64()
        .unwrap();
    let leads_to = async |c: &mut Client| {
        let r = c
            .api(&format!(
                "action=query&prop=info&redirects=1&titles={}",
                enc(&bad)
            ))
            .await;
        let page = &r["query"]["pages"][0];
        (page["missing"] != true).then(|| page["title"].as_str().unwrap().to_string())
    };
    let good = leads_to(&mut anon).await;
    assert!(good.as_ref().is_some_and(|t| t.ends_with(":Good")));

    text_of_revision(&mut alice, &token, "hide", moved).await;
    let revert = ask_revert(&mut alice, &token, batch).await;
    run_job(&app).await;
    let hidden = "the previous title is hidden";
    let (back, mut left) = reverted(&mut alice, revert).await;
    left.sort();
    assert_eq!(
        (back, left),
        (
            0,
            vec![
                format!("the move that left it is not taken back: {hidden}"),
                hidden.to_string(),
            ]
        )
    );
    assert_eq!(
        leads_to(&mut anon).await,
        good,
        "the old title leads to the page"
    );

    text_of_revision(&mut alice, &token, "show", moved).await;
    let revert = ask_revert(&mut alice, &token, batch).await;
    run_job(&app).await;
    assert_eq!(reverted(&mut alice, revert).await, (2, Vec::new()));
    assert!(
        leads_to(&mut anon)
            .await
            .is_some_and(|t| t.ends_with(LIBEL)),
        "the page is back"
    );
}

/// 0104 §3 (A22); 01 §5.3: a revert deletes an entity only where the job's own record
/// created it. Where what the entity was before the job is erased, the job is not what made
/// it: it is left as it is, and listed. Where the job's record is the first the wiki wrote
/// on an entity of a mirror, what was here before it is nothing, and the wiki's own
/// statements are taken back to that; the entity stays.
#[tokio::test(flavor = "multi_thread")]
async fn a_revert_deletes_only_what_the_job_created() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) =
        instance_mirroring("putbackcreated", None, vec!["internetdomains".into()]).await;
    mirror_sync(&database, "20261011", mirror_dump("Upstream", 71), true).await;
    app.work_until_idle(100_000).await.unwrap();
    grant(&app, "Alice", "suppress").await;
    let token = alice.csrf().await;
    let t = enc(&token);
    let older = item(&mut alice, &format!("A {LIBEL}"), &t).await;
    let first = alice
        .api(&format!("action=wbgetentities&ids={older}"))
        .await["entities"][&older]["lastrevid"]
        .as_u64()
        .unwrap();
    let data = enc(r#"{"labels":{"en":{"language":"en","value":"Made"}}}"#);
    let mut batch = None;
    let mut made = String::new();
    for act in [
        format!("action=wbsetlabel&id={older}&language=en&value=Swept"),
        "action=wbsetlabel&id=XDQ21&language=fr&value=Notre".to_string(),
        format!("action=wbeditentity&new=item&data={data}"),
    ] {
        let r = alice
            .api_post(&format!("{act}&batch=sweep&token={t}"))
            .await;
        assert_eq!(r["success"], 1, "{act}: {r}");
        batch = r["batch"].as_u64();
        if let Some(id) = r["entity"]["id"].as_str() {
            made = id.to_string();
        }
    }
    let record = record_of(&mut alice, first).await;
    let r = erase(
        &mut alice,
        record,
        json!({"parts": ["content"], "reason": "legal", "authority": "notice:4", "token": token}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    drain(&database).await;

    // One who does not read what is deleted.
    let mut anon = Client {
        router: alice.router.clone(),
        cookie: None,
    };
    let revert = ask_revert(&mut alice, &token, batch.expect("the batch's job")).await;
    run_job(&app).await;
    assert_eq!(
        reverted(&mut alice, revert).await,
        (2, vec!["the previous state is erased".to_string()])
    );
    assert_eq!(
        labels_of(&mut anon, &older).await,
        (Some("Swept".into()), None),
        "changed by the job, and there before it"
    );
    assert_eq!(
        labels_of(&mut anon, "XDQ21").await,
        (Some("Upstream".into()), None),
        "an entity of the mirror"
    );
    assert_eq!(
        labels_of(&mut anon, &made).await,
        (None, None),
        "made by the job"
    );
}

/// 0126 §2 (A67); 01 §5.1: a rollback and a job's revert that read a page's earlier text
/// and then wait for the partition do not write it back once it was erased or hidden
/// meanwhile: neither the log nor any table holds the erased text when they answer.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn what_waited_behind_an_erasure_or_a_hiding_puts_nothing_back() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, mut bob, bobs, mut anon) = with_bob("putbackrace").await;
    grant(&app, "Bob", "sysop").await;
    let b = enc(&bobs);
    let mut batches = Vec::new();
    let mut held = Vec::new();
    for n in 0..4 {
        let title = format!("Project:Race {n}");
        held.push(save(&mut alice, &token, &title, &format!("A {LIBEL} {n}.")).await);
        let r = bob
            .api_post(&format!(
                "action=edit&title={}&text=Fixed.&batch=race{n}&token={b}",
                enc(&title)
            ))
            .await;
        batches.push(r["batch"].as_u64().unwrap_or_else(|| panic!("{r}")));
    }
    // An entity, whose change set is hidden while its rollback waits.
    let q = item(&mut alice, &format!("A {LIBEL} 4"), &enc(&token)).await;
    let e = alice.api(&format!("action=wbgetentities&ids={q}")).await;
    let slander = e["entities"][&q]["lastrevid"].as_u64().unwrap();
    set_label(&mut bob, &bobs, &q, "Fixed").await;
    let mut left = told(&database).await;
    assert_eq!(left, 5);

    // The rollback, behind an erasure and then behind a hiding.
    let record = record_of(&mut alice, held[0]).await;
    let holder = Holder::of(&database, "pages").await;
    let (mut moderator, body) = (again(&alice), ask(&token));
    let erased = tokio::spawn(async move { erase(&mut moderator, record, body).await });
    pause().await;
    let mut patroller = again(&alice);
    let rolled = tokio::spawn(async move { roll_back(&mut patroller, "Project:Race 0").await });
    pause().await;
    assert!(!erased.is_finished() && !rolled.is_finished(), "both wait");
    holder.release().await;
    let r = erased.await.unwrap();
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = rolled.await.unwrap();
    assert_eq!(r["error"]["code"], "ts-rollback-nostate", "{r}");
    left -= 1;
    assert_eq!(
        told(&database).await,
        left,
        "the rollback behind an erasure"
    );

    for (partition, title, revid) in [
        ("pages", "Project:Race 1".to_string(), held[1]),
        ("local", format!("Item:{q}"), slander),
    ] {
        let holder = Holder::of(&database, partition).await;
        let mut patroller = again(&alice);
        let subject = title.clone();
        let rolled = tokio::spawn(async move { roll_back(&mut patroller, &subject).await });
        pause().await;
        text_of_revision(&mut alice, &token, "hide", revid).await;
        assert!(!rolled.is_finished(), "{title}: the rollback waits");
        holder.release().await;
        let r = rolled.await.unwrap();
        assert_eq!(r["error"]["code"], "notvisiblerev", "{title}: {r}");
        assert_eq!(told(&database).await, left, "{title}: behind a hiding");
    }

    // The revert of a job, behind each.
    let record = record_of(&mut alice, held[2]).await;
    let revert = ask_revert(&mut bob, &bobs, batches[2]).await;
    let holder = Holder::of(&database, "pages").await;
    let (mut moderator, body) = (again(&alice), ask(&token));
    let erased = tokio::spawn(async move { erase(&mut moderator, record, body).await });
    pause().await;
    let runner = app.clone();
    let ran = tokio::spawn(async move { run_job(&runner).await });
    pause().await;
    assert!(!erased.is_finished() && !ran.is_finished(), "both wait");
    holder.release().await;
    let r = erased.await.unwrap();
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    ran.await.unwrap();
    left -= 1;
    assert_eq!(told(&database).await, left, "the revert behind an erasure");
    assert_eq!(
        reverted(&mut bob, revert).await,
        (0, vec!["the previous text could not be read".to_string()])
    );

    let revert = ask_revert(&mut bob, &bobs, batches[3]).await;
    let holder = Holder::of(&database, "pages").await;
    let runner = app.clone();
    let ran = tokio::spawn(async move { run_job(&runner).await });
    pause().await;
    text_of_revision(&mut alice, &token, "hide", held[3]).await;
    assert!(!ran.is_finished(), "the revert waits");
    holder.release().await;
    ran.await.unwrap();
    assert_eq!(told(&database).await, left, "the revert behind a hiding");
    assert_eq!(
        reverted(&mut bob, revert).await,
        (0, vec!["the previous text is hidden".to_string()])
    );
    for n in 0..4 {
        assert_eq!(
            latest(&mut anon, &format!("Project:Race {n}"))
                .await
                .as_deref(),
            Some("Fixed."),
            "{n}"
        );
    }
    drain(&database).await;
    rebuilds_alike(&database).await;
}

/// 0126 §2 (A67): an edit that adds to a page's text (`appendtext`, `prependtext`) and
/// then waits does not write the text it read once that was hidden meanwhile, nor once
/// it was replaced and erased; and a file's revert does not put back a version whose
/// bytes were hidden while it waited.
#[tokio::test(flavor = "multi_thread")]
async fn an_addition_and_a_files_revert_put_no_hidden_text_back() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, mut bob, bobs, mut anon) = with_bob("putbackadd").await;
    let t = enc(&token);
    let held = save(&mut alice, &token, "Project:Added", &format!("A {LIBEL}.")).await;
    let holder = Holder::of(&database, "pages").await;
    let mut editor = again(&bob);
    let add = format!(
        "action=edit&title=Project:Added&appendtext=+More.&token={}",
        enc(&bobs)
    );
    let added = tokio::spawn(async move { editor.api_post(&add).await });
    pause().await;
    text_of_revision(&mut alice, &token, "hide", held).await;
    assert!(!added.is_finished(), "the addition waits");
    holder.release().await;
    let r = added.await.unwrap();
    assert_eq!(r["error"]["code"], "missingcontent-pageid", "{r}");
    assert_eq!(told(&database).await, 1);
    assert_eq!(latest(&mut anon, "Project:Added").await, None);
    // One that begins after the hiding is refused the same, and the whole text is taken.
    let r = bob
        .api_post(&format!(
            "action=edit&title=Project:Added&prependtext=First.&token={}",
            enc(&bobs)
        ))
        .await;
    assert_eq!(r["error"]["code"], "missingcontent-pageid", "{r}");
    save(&mut bob, &bobs, "Project:Added", "Fixed.").await;
    let r = bob
        .api_post(&format!(
            "action=edit&title=Project:Added&appendtext=+More.&token={}",
            enc(&bobs)
        ))
        .await;
    assert_eq!(r["edit"]["result"], "Success", "{r}");
    assert_eq!(
        latest(&mut anon, "Project:Added").await.as_deref(),
        Some("Fixed. More.")
    );

    // A file of two versions: the first is hidden while a revert to it waits.
    let files = std::env::temp_dir().join(format!("ts-putback-files-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&files);
    app.set_blobs(scatter_blob::BlobStore::filesystem(&files).unwrap());
    let mut versions = Vec::new();
    for fill in [71, 72] {
        let r = marker::upload(
            &mut alice,
            &token,
            "Put back.png",
            "a version",
            "",
            &marker::png(fill),
        )
        .await;
        assert_eq!(r["upload"]["result"], "Success", "{r}");
        versions.push(r["upload"]["imageinfo"]["sha256"].clone());
        // An archive name is the second of the version.
        tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    }
    let info = "action=query&prop=imageinfo&titles=File:Put+back.png\
                &iiprop=archivename|sha256|timestamp&iilimit=5";
    let r = alice.api(info).await;
    let listed = r["query"]["pages"][0]["imageinfo"].as_array().unwrap();
    assert_eq!(listed.len(), 2, "{r}");
    let archive = listed[1]["archivename"].as_str().unwrap().to_string();
    let holder = Holder::of(&database, "pages").await;
    let mut reverter = again(&alice);
    let back = format!(
        "action=filerevert&filename=Put+back.png&archivename={}&token={t}",
        enc(&archive)
    );
    let waited = tokio::spawn(async move { reverter.api_post(&back).await });
    pause().await;
    // No route hides an upload's bytes yet: this is what an ACL on its record writes.
    direct(&database)
        .await
        .execute(
            "UPDATE view.file_version SET visibility = 1 WHERE tenant = $1 AND \"offset\" =
               (SELECT min(\"offset\") FROM view.file_version WHERE tenant = $1)",
            &[&TENANT],
        )
        .await
        .unwrap();
    assert!(!waited.is_finished(), "the file's revert waits");
    holder.release().await;
    let r = waited.await.unwrap();
    assert_eq!(r["error"]["code"], "filerevert-badversion", "{r}");
    let r = alice.api(info).await;
    assert_eq!(
        r["query"]["pages"][0]["imageinfo"][0]["sha256"], versions[1],
        "{r}"
    );
    let _ = std::fs::remove_dir_all(&files);
}

/// 0126 §2 (A67); 0008 §9.4: an import of older revisions onto a page whose latest text is
/// hidden would write that text again as the page's newest, so the page is left out and
/// listed among the rejected lines, its history as it was; the rest of the file is
/// imported. One whose newest revision is newer than the page's needs no such edit and
/// is taken, and so is the same file once the text is shown, or no longer the latest.
#[tokio::test(flavor = "multi_thread")]
async fn an_import_puts_no_hidden_text_back() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, _app, mut alice, token, mut anon) = moderated("putbackimport").await;
    let held = save(&mut alice, &token, "Project:Merged", &format!("A {LIBEL}.")).await;
    let shown = save(&mut alice, &token, "Project:Shown", "Ours.").await;
    let old = "2005-01-01T00:00:00Z";
    let page = |title: &str, at: &str, text: &str| {
        export_page(&format!("Project:{title}"), 4, at, "Someone", None, text)
    };
    let older = export_of(&[
        page("Merged", old, "Long ago."),
        page("Shown", old, "Long ago."),
    ]);
    let revisions = async |c: &mut Client, title: &str| super::moves::history(c, title).await.len();

    // Hidden while the import waits, after it read the text, and then before it began.
    let holder = Holder::of(&database, "pages").await;
    let (mut importer, t, xml) = (again(&alice), token.clone(), older.clone());
    let waited = tokio::spawn(async move { import_file(&mut importer, &t, false, &xml).await });
    pause().await;
    text_of_revision(&mut alice, &token, "hide", held).await;
    assert!(!waited.is_finished(), "the import waits");
    holder.release().await;
    let r = waited.await.unwrap();
    let left_out = |r: &Value| {
        let rejects = r["job"]["rejects"].as_array().unwrap().clone();
        assert_eq!(rejects.len(), 1, "{r}");
        let reason = rejects[0]["reason"].as_str().unwrap().to_string();
        assert!(
            reason.starts_with("`Merged` (ns 4)") && reason.contains("hidden"),
            "{r}"
        );
    };
    left_out(&r);
    assert_eq!(r["import"].as_array().map(Vec::len), Some(1), "{r}");
    assert_eq!(told(&database).await, 1);
    // The author of both was minted for the page left out, whose unit of work took the
    // record with it: the page after it has one of its own (0008 §9.1).
    let unknown = direct(&database)
        .await
        .query(
            "SELECT DISTINCT a.actor_key FROM view.activity a
             WHERE a.tenant = $1 AND a.actor_key LIKE 'actor:%' AND NOT EXISTS
               (SELECT 1 FROM view.actor k WHERE k.tenant = a.tenant AND k.actor_key = a.actor_key)",
            &[&TENANT],
        )
        .await
        .unwrap();
    let unknown: Vec<String> = unknown.iter().map(|r| r.get(0)).collect();
    assert_eq!(unknown, Vec::<String>::new(), "authors with no record");
    assert_eq!(latest(&mut anon, "Project:Merged").await, None);
    assert_eq!(revisions(&mut anon, "Project:Merged").await, 1);
    assert_eq!(
        latest(&mut anon, "Project:Shown").await.as_deref(),
        Some("Ours.")
    );
    assert_eq!(revisions(&mut anon, "Project:Shown").await, 3);

    left_out(&import_file(&mut alice, &token, false, &older).await);
    assert_eq!(told(&database).await, 1);
    // The page may be moved since: the text is another record's, and as hidden.
    move_page(&mut alice, &token, "Project:Merged", "Project:Merged on").await;
    let onto_moved = export_of(&[page("Merged on", old, "Long ago.")]);
    let r = import_file(&mut alice, &token, false, &onto_moved).await;
    assert_eq!(r["job"]["rejects"].as_array().map(Vec::len), Some(1), "{r}");
    assert_eq!(told(&database).await, 1);

    // Shown, the older revisions go behind it, and it is the latest again.
    text_of_revision(&mut alice, &token, "show", held).await;
    let r = import_file(&mut alice, &token, false, &onto_moved).await;
    assert_eq!(r["job"]["rejects"], json!([]), "{r}");
    assert_eq!(
        latest(&mut anon, "Project:Merged on").await,
        Some(format!("A {LIBEL}."))
    );
    // Hidden, a newer revision takes its place.
    text_of_revision(&mut alice, &token, "hide", shown).await;
    let h = super::moves::history(&mut alice, "Project:Shown").await;
    text_of_revision(&mut alice, &token, "hide", h[2]["revid"].as_u64().unwrap()).await;
    let newer = export_of(&[page("Shown", "2100-01-01T00:00:00Z", "Far on.")]);
    let r = import_file(&mut alice, &token, false, &newer).await;
    assert_eq!(r["job"]["rejects"], json!([]), "{r}");
    assert_eq!(
        latest(&mut anon, "Project:Shown").await.as_deref(),
        Some("Far on.")
    );
}

/// 0008 §9.4 (0126 A67): an import onto a File: page that has an upload reads the page's
/// revisions and not its uploads, which are records under the same key and no text.
#[tokio::test(flavor = "multi_thread")]
async fn an_import_takes_a_file_page_that_has_uploads() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (_database, app, mut alice, token, mut anon) = moderated("putbackfile").await;
    let files = std::env::temp_dir().join(format!("ts-putfile-files-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&files);
    app.set_blobs(scatter_blob::BlobStore::filesystem(&files).unwrap());
    let r = marker::upload(
        &mut alice,
        &token,
        "Imported.png",
        "a version",
        "Ours.",
        &marker::png(81),
    )
    .await;
    assert_eq!(r["upload"]["result"], "Success", "{r}");
    let xml = |at: &str, text: &str| {
        export_of(&[export_page(
            "File:Imported.png",
            6,
            at,
            "Someone",
            None,
            text,
        )])
    };
    let r = import_file(
        &mut alice,
        &token,
        false,
        &xml("2005-01-01T00:00:00Z", "Long ago."),
    )
    .await;
    assert_eq!(r["job"]["rejects"], json!([]), "{r}");
    assert_eq!(
        latest(&mut anon, "File:Imported.png").await.as_deref(),
        Some("Ours.")
    );
    let r = import_file(
        &mut alice,
        &token,
        false,
        &xml("2100-01-01T00:00:00Z", "Far on."),
    )
    .await;
    assert_eq!(r["job"]["rejects"], json!([]), "{r}");
    assert_eq!(
        latest(&mut anon, "File:Imported.png").await.as_deref(),
        Some("Far on.")
    );
    // The file's bytes are the upload's still.
    let r = anon
        .api("action=query&prop=imageinfo&titles=File:Imported.png&iiprop=sha256")
        .await;
    assert_eq!(
        r["query"]["pages"][0]["imageinfo"].as_array().map(Vec::len),
        Some(1),
        "{r}"
    );
    let _ = std::fs::remove_dir_all(&files);
}

/// 0126 §2 (A67); 09 §4.3: an act that writes a target's restrictions over the ones it
/// read is refused, or made again, where others were written meanwhile: hiding two parts
/// of a revision at once leaves both hidden, and an undeletion lifts no restriction it
/// did not read.
#[tokio::test(flavor = "multi_thread")]
async fn a_restriction_written_meanwhile_is_not_written_over() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, mut anon) = moderated("putbackacl").await;
    // An entity is undeleted by a member of the deletion group.
    grant(&app, "Alice", "sysop").await;
    let t = enc(&token);
    let r = alice
        .api_post(&format!(
            "action=edit&title=Project:Parts&text=A+{LIBEL}.&summary=Told&token={t}"
        ))
        .await;
    let rev = r["edit"]["newrevid"]
        .as_u64()
        .unwrap_or_else(|| panic!("{r}"));
    save(&mut alice, &token, "Project:Parts", "Fixed.").await;
    let hide = |c: &Client, part: &'static str| {
        let (mut c, t) = (again(c), t.clone());
        tokio::spawn(async move {
            c.api_post(&format!(
                "action=revisiondelete&type=revision&ids={rev}&hide={part}&token={t}"
            ))
            .await
        })
    };
    let holder = Holder::of(&database, "log").await;
    let text = hide(&alice, "content");
    pause().await;
    let comment = hide(&alice, "comment");
    pause().await;
    assert!(!text.is_finished() && !comment.is_finished(), "both wait");
    holder.release().await;
    for r in [text.await.unwrap(), comment.await.unwrap()] {
        assert_eq!(r["revisiondelete"]["items"][0]["status"], "Success", "{r}");
    }
    let history = anon
        .api(
            "action=query&prop=revisions&titles=Project:Parts&rvprop=ids|content|comment\
             &rvslots=main&rvlimit=5&rvdir=newer",
        )
        .await;
    let first = &history["query"]["pages"][0]["revisions"][0];
    assert_eq!(first["texthidden"], true, "{history}");
    assert_eq!(first["commenthidden"], true, "{history}");

    // An entity made confidential while its deletion waits: the deletion, which read no
    // restriction, would leave the entity without its group once it is undeleted.
    let q = item(&mut alice, "Restricted", &t).await;
    let holder = Holder::of(&database, "log").await;
    let (mut c, path) = (again(&alice), format!("/acl/entity/{q}"));
    let body = json!({"restrictions": {"read": {"group": "owner"}}, "token": token});
    let restricted = tokio::spawn(async move { c.rest("PUT", &path, Some(body)).await });
    pause().await;
    let delete = format!("action=delete&title=Item:{q}&reason=x&token={t}");
    let (mut c, act) = (again(&alice), delete.clone());
    let deleted = tokio::spawn(async move { c.api_post(&act).await });
    pause().await;
    assert!(
        !restricted.is_finished() && !deleted.is_finished(),
        "both wait"
    );
    holder.release().await;
    let r = restricted.await.unwrap();
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = deleted.await.unwrap();
    assert_eq!(r["error"]["code"], "editconflict", "{r}");
    let r = alice.api_post(&delete).await;
    assert!(r.get("error").is_none(), "{r}");
    let r = alice
        .api_post(&format!("action=undelete&title=Item:{q}&token={t}"))
        .await;
    assert!(r.get("error").is_none(), "{r}");
    let seen = anon.api(&format!("action=wbgetentities&ids={q}")).await;
    assert!(seen["entities"][&q].get("missing").is_some(), "{seen}");
}

/// Sets (or, without a title, removes) an item's link to a page of `frwiki`, in the batch
/// where one is named; the batch's job.
async fn linked(c: &mut Client, t: &str, item: &str, title: Option<&str>, batch: &str) -> u64 {
    let title = title.map_or_else(String::new, |t| format!("&linktitle={}", enc(t)));
    let batch = if batch.is_empty() {
        String::new()
    } else {
        format!("&batch={batch}")
    };
    let r = c
        .api_post(&format!(
            "action=wbsetsitelink&id={item}&linksite=frwiki{title}{batch}&token={t}"
        ))
        .await;
    assert_eq!(r["success"], 1, "{r}");
    r["batch"].as_u64().unwrap_or_default()
}

/// 0104 §3; 06 §4.2 (0026 A14): a revert gives an item no page that another item has now:
/// the record is listed, with a reason that names neither. A batch that moved a page from
/// one item to another is taken back whole.
#[tokio::test(flavor = "multi_thread")]
async fn a_revert_takes_no_page_from_another_item() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, mut anon) = moderated("putbacklink").await;
    let t = enc(&token);
    let mut items = Vec::new();
    for label in ["One", "Two", "Three", "Four"] {
        items.push(item(&mut alice, label, &t).await);
    }
    let holder = async |c: &mut Client, title: &str| {
        let r = c
            .api(&format!(
                "action=wbgetentities&props=info&sites=frwiki&titles={}",
                enc(title)
            ))
            .await;
        r["entities"]
            .as_object()
            .and_then(|e| e.keys().next().cloned())
            .unwrap_or_else(|| panic!("{r}"))
    };

    // Let go in the batch, and taken by another since.
    linked(&mut alice, &t, &items[0], Some("Lune"), "").await;
    let gone = linked(&mut alice, &t, &items[0], None, "gone").await;
    linked(&mut alice, &t, &items[1], Some("Lune"), "").await;
    let revert = ask_revert(&mut alice, &token, gone).await;
    run_job(&app).await;
    assert_eq!(
        reverted(&mut alice, revert).await,
        (
            0,
            vec!["a page it was linked to is another item's now".to_string()]
        )
    );
    assert_eq!(holder(&mut anon, "Lune").await, items[1]);
    // Free again, it goes back.
    linked(&mut alice, &t, &items[1], None, "").await;
    let revert = ask_revert(&mut alice, &token, gone).await;
    run_job(&app).await;
    assert_eq!(reverted(&mut alice, revert).await, (1, Vec::new()));
    assert_eq!(holder(&mut anon, "Lune").await, items[0]);

    // Moved from one item to another in the batch.
    linked(&mut alice, &t, &items[2], Some("Soleil"), "").await;
    linked(&mut alice, &t, &items[2], None, "moved").await;
    let moved = linked(&mut alice, &t, &items[3], Some("Soleil"), "moved").await;
    assert_eq!(holder(&mut anon, "Soleil").await, items[3]);
    let revert = ask_revert(&mut alice, &token, moved).await;
    run_job(&app).await;
    assert_eq!(reverted(&mut alice, revert).await, (2, Vec::new()));
    assert_eq!(holder(&mut anon, "Soleil").await, items[2]);
    drain(&database).await;
    rebuilds_alike(&database).await;
}
