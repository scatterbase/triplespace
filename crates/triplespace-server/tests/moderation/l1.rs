//! The `e:` key and L1's consumer of the purge queue (03 §9.4, §9.6 step 2, §12.1; 0119
//! §4, A5): an entity read once is kept in Valkey at its versions and served from there,
//! as it would be served composed; a write moves its version and so its key; a purge of
//! its tag deletes every key of it; a server that finds another composing it waits for
//! the entry the other writes (0119 §6, A6). Needs `TRIPLESPACE_TEST_VALKEY_URL` beside the
//! database; vacuous without it.

use super::*;
use triplespace_cache::L1;

/// L1 on `app`, at the database's cache epoch as the server takes it at start, with the
/// purge consumer's position made at the queue's end; `None` without a test Valkey.
pub(super) async fn with_l1(app: &App, database: &str) -> Option<L1> {
    let url = std::env::var("TRIPLESPACE_TEST_VALKEY_URL").ok()?;
    let l1 = L1::new(&triplespace_cache::settings::Checked {
        url,
        password: None,
        ca: None,
        timeout: triplespace_cache::settings::DEFAULT_TIMEOUT,
        failures: vec![],
    })
    .unwrap();
    assert!(l1.probe().await, "the test Valkey answers");
    // With L1 on, the day's count of accounts made from an address is Valkey's
    // (`rl:createaccount:{tenant}:{address}`; 07 §6.2), under no cache epoch: every test
    // instance has this tenant and this address, so the tests would share one count of
    // six, and those run after the sixth account would be refused theirs.
    marker::set_setting(database, "account.creation_limit", "10000").await;
    let db = direct(database).await;
    l1.set_epoch(triplespace_cache::epoch::read(&db).await.unwrap());
    assert!(app.set_l1(l1.clone()));
    triplespace_api_action::l1_purge::pass(app.pool(), &l1)
        .await
        .unwrap();
    Some(l1)
}

/// The `e:` key `id` is kept under now.
pub(super) async fn e_key(l1: &L1, database: &str, id: &str) -> triplespace_cache::Key {
    let (versions, vis) = versions_of(database, id).await;
    let id = scatter_wikibase_model::id::EntityId::parse(id).unwrap();
    triplespace_api_action::entity_cache::key_of(l1.epoch(), TENANT, &id, &versions, vis).unwrap()
}

/// The `d:` key a record of `id`'s history is kept under now.
async fn d_key(l1: &L1, database: &str, id: &str, record: (u64, u64)) -> triplespace_cache::Key {
    let (versions, vis) = versions_of(database, id).await;
    let id = scatter_wikibase_model::id::EntityId::parse(id).unwrap();
    triplespace_api_action::entity_cache::record_key(
        l1.epoch(),
        TENANT,
        record,
        &id,
        &versions,
        vis,
    )
}

/// `id`'s rows' versions on the tenant, and the tenant's visibility epoch.
async fn versions_of(
    database: &str,
    id: &str,
) -> (Vec<triplespace_projections::read::Version>, i64) {
    let db = direct(database).await;
    let versions = triplespace_projections::read::versions(&db, TENANT, &[id.to_string()])
        .await
        .unwrap();
    let vis: i64 = db
        .query_opt(
            "SELECT epoch FROM ops.visibility_epoch WHERE tenant = $1",
            &[&TENANT],
        )
        .await
        .unwrap()
        .map_or(0, |r| r.get(0));
    (versions[id].clone(), vis)
}

/// Every key of L1 under the instance's cache epoch that holds one of `markers`, in any
/// case, in its name or in the value kept under it, with the markers it holds: the keys
/// by family, as `l1.e`, `l1.th`, the way a table's column is named by the search of the
/// stores (0126 §3; 03 §9.11 step 3). The epoch is the database's own, taken from the
/// clock when it was made (03 §9.4), so a test that shares its Valkey with others reads
/// its own instance's keys alone, its tenant's and the shared ones.
///
/// A suggestion list's key is searched by its value alone: its name holds the text its
/// reader asked for (`sug:{lang}:{kinds}:{q}`, 03 §12.1) and nothing that is stored, so a
/// probe that asks for a marker would otherwise be found as holding it.
///
/// A value the search cannot read is not one that holds nothing, so this panics rather
/// than pass over it: where Valkey stops answering, and where a key is still there after
/// [`L1::get`] twice found nothing under it, which is a value stored in a form the
/// reader does not decode. Only a key that is gone when looked for again, purged or
/// expired between the scan and the read, holds nothing.
pub(super) async fn held_in_l1(
    l1: &L1,
    markers: &[&str],
) -> std::collections::BTreeMap<String, std::collections::BTreeSet<String>> {
    let under = format!("c{}:*", l1.epoch());
    let keys = l1
        .keys_matching(&under)
        .await
        .expect("the test Valkey answers a scan");
    let mut out: std::collections::BTreeMap<String, std::collections::BTreeSet<String>> =
        std::collections::BTreeMap::new();
    for key in keys {
        let name = key.as_str().to_lowercase();
        let mut value = l1.get(&key).await;
        if value.is_none() {
            assert!(
                l1.probe().await,
                "the test Valkey stopped answering while L1 was searched, at {}",
                key.as_str()
            );
            let still = l1
                .keys_matching(&triplespace_cache::key::escape(key.as_str()))
                .await
                .expect("the test Valkey answers a scan");
            if !still.is_empty() {
                value = l1.get(&key).await;
                assert!(
                    value.is_some(),
                    "L1 keeps a value under {} that does not decode, so the search cannot \
                     say what it holds",
                    key.as_str()
                );
            }
        }
        let value = value
            .map(|v| String::from_utf8_lossy(&v).to_lowercase())
            .unwrap_or_default();
        let family = key.as_str().split(':').nth(2).unwrap_or_default();
        for m in markers {
            let lower = m.to_lowercase();
            if (family != "sug" && name.contains(&lower)) || value.contains(&lower) {
                out.entry(format!("l1.{family}"))
                    .or_default()
                    .insert((*m).to_string());
            }
        }
    }
    out
}

/// Runs L1's purge consumer until the queue is consumed.
pub(super) async fn purge_l1(app: &App, l1: &L1) {
    while triplespace_api_action::l1_purge::pass(app.pool(), l1)
        .await
        .unwrap()
        > 0
    {}
}

#[tokio::test(flavor = "multi_thread")]
async fn an_entity_is_served_from_l1_at_its_versions() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("l1entity").await;
    let Some(l1) = with_l1(&app, &database).await else {
        eprintln!("TRIPLESPACE_TEST_VALKEY_URL is not set; skipping");
        return;
    };
    let t = alice.csrf().await;
    let q = item(&mut alice, "Cached item", &enc(&t)).await;
    let read = format!("action=wbgetentities&ids={q}");

    // 03 §12.1: read once, the entity is kept under its key; read again, it is served
    // from there as it was served composed.
    let first = alice.api(&read).await;
    let k = e_key(&l1, &database, &q).await;
    let kept = l1.get(&k).await.expect("kept under its key");
    let second = alice.api(&read).await;
    assert_eq!(first["entities"], second["entities"]);

    // What is served is what the key holds.
    let mut composed: triplespace_api_action::entity_json::Composed =
        serde_json::from_slice(&kept).unwrap();
    composed.lastrevid = Some(987_654);
    assert!(
        l1.set(
            &k,
            &serde_json::to_vec(&composed).unwrap(),
            std::time::Duration::from_mins(1)
        )
        .await
    );
    let served = alice.api(&read).await;
    assert_eq!(served["entities"][&q]["lastrevid"], 987_654, "{served}");

    // 03 §9.3: a write moves the version, and with it the key: the entry is never found
    // again.
    let edit = alice
        .api_post(&format!(
            "action=wbsetdescription&id={q}&language=en&value=Changed&token={}",
            enc(&t)
        ))
        .await;
    assert!(edit.get("error").is_none(), "{edit}");
    let after = alice.api(&read).await;
    assert_ne!(after["entities"][&q]["lastrevid"], 987_654, "{after}");
    assert_eq!(
        after["entities"][&q]["descriptions"]["en"]["value"], "Changed",
        "{after}"
    );
    let moved = e_key(&l1, &database, &q).await;
    assert_ne!(moved, k);
    assert!(l1.get(&moved).await.is_some());

    // 03 §9.6 step 2: a purge of the entity's tag deletes every key of it, under every
    // version, and leaves another entity's.
    let other = item(&mut alice, "Other item", &enc(&t)).await;
    alice
        .api(&format!("action=wbgetentities&ids={other}"))
        .await;
    let other_key = e_key(&l1, &database, &other).await;
    assert!(l1.get(&other_key).await.is_some());
    let db = direct(&database).await;
    db.execute(
        "INSERT INTO ops.purge (tenant, tag, reason) VALUES ($1, $2, 'erase')",
        &[&TENANT, &format!("entity:{q}")],
    )
    .await
    .unwrap();
    purge_l1(&app, &l1).await;
    assert!(l1.get(&k).await.is_none());
    assert!(l1.get(&moved).await.is_none());
    assert!(l1.get(&other_key).await.is_some());
}

// 03 §9.4: a read that misses while another server holds the lock on composing the entry
// waits for the entry that server writes, and serves it, rather than compose the entity
// itself.
#[tokio::test(flavor = "multi_thread")]
async fn a_read_waits_for_the_server_composing_it() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("l1lock").await;
    let Some(l1) = with_l1(&app, &database).await else {
        eprintln!("TRIPLESPACE_TEST_VALKEY_URL is not set; skipping");
        return;
    };
    let t = alice.csrf().await;
    let q = item(&mut alice, "Locked item", &enc(&t)).await;
    let read = format!("action=wbgetentities&ids={q}");

    // The entry as another server would write it, told apart by its revision.
    alice.api(&read).await;
    let k = e_key(&l1, &database, &q).await;
    let mut composed: triplespace_api_action::entity_json::Composed =
        serde_json::from_slice(&l1.get(&k).await.expect("kept")).unwrap();
    composed.lastrevid = Some(424_242);
    l1.unlink(std::slice::from_ref(&k)).await.unwrap();

    // Another server holds the lock: the read waits.
    let lock_key = triplespace_cache::state::lock(&k);
    let held = l1
        .lock(&lock_key, std::time::Duration::from_mins(1))
        .await
        .unwrap()
        .expect("the lock is free");
    let reader = tokio::spawn(async move { alice.api(&read).await });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(
        !reader.is_finished(),
        "the read waits while the lock is held"
    );

    // The holder writes its entry and lets go: the read serves it.
    assert!(
        l1.set(
            &k,
            &serde_json::to_vec(&composed).unwrap(),
            std::time::Duration::from_mins(1)
        )
        .await
    );
    l1.unlock(held).await;
    let served = reader.await.unwrap();
    assert_eq!(served["entities"][&q]["lastrevid"], 424_242, "{served}");
}

/// The one key of L1 matching `pattern`.
async fn only_key(l1: &L1, pattern: &str) -> triplespace_cache::Key {
    let found = l1.keys_matching(pattern).await.unwrap();
    assert_eq!(found.len(), 1, "{pattern}: {found:?}");
    found[0].clone()
}

/// Changes the JSON kept under `key` with `f`.
async fn tamper(l1: &L1, key: &triplespace_cache::Key, f: impl FnOnce(&mut Value)) {
    let mut v: Value = serde_json::from_slice(&l1.get(key).await.expect("kept")).unwrap();
    f(&mut v);
    assert!(
        l1.set(
            key,
            &serde_json::to_vec(&v).unwrap(),
            std::time::Duration::from_mins(1)
        )
        .await
    );
}

/// `d:` (03 §12.1; 0119 A9): a change's diff is kept once per record and served from
/// there, and its author is hidden after the cache, so an `actor` ACL, which moves no key,
/// hides the author of a diff already kept.
#[tokio::test(flavor = "multi_thread")]
async fn a_diff_is_kept_per_record_and_its_author_hidden_after() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("l1diff").await;
    let Some(l1) = with_l1(&app, &database).await else {
        eprintln!("TRIPLESPACE_TEST_VALKEY_URL is not set; skipping");
        return;
    };
    let mut anon = Client {
        router: alice.router.clone(),
        cookie: None,
    };
    let t = alice.csrf().await;
    let q = item(&mut alice, "Diffed item", &enc(&t)).await;
    let db = direct(&database).await;
    let row = db
        .query_one(
            "SELECT partition, \"offset\", actor_key FROM view.activity
             WHERE tenant = $1 AND target_id = $2 ORDER BY \"offset\" DESC LIMIT 1",
            &[&TENANT, &q],
        )
        .await
        .unwrap();
    let (partition, offset, actor): (i64, i64, String) = (row.get(0), row.get(1), row.get(2));
    let partition = scatter_log_postgres::ids::partition_from_db(partition);
    let path = format!("/entity/{q}/changes/{partition}/{offset}");
    let first = anon.rest("GET", &path, None).await;
    assert_eq!(first.status, StatusCode::OK, "{}", first.body);
    assert_eq!(first.body["revision"]["actor"]["key"], actor.as_str());
    let e = l1.epoch();
    let key = only_key(&l1, &format!("c{e}:{TENANT}:d:{partition}:{offset}:*")).await;
    tamper(&l1, &key, |v| v["kept"] = json!(true)).await;
    assert_eq!(anon.rest("GET", &path, None).await.body["kept"], true);

    // The author's name hidden by the suppression group: the key is the same, and what it
    // holds is served without the author.
    common::write_acl(
        &db,
        TENANT,
        &format!("acl:actor:{actor}"),
        "suppress",
        "moderation",
        None,
    )
    .await;
    let hidden = anon.rest("GET", &path, None).await.body;
    assert_eq!(hidden["kept"], true, "{hidden}");
    assert_eq!(hidden["revision"]["actor"], Value::Null, "{hidden}");
    assert_eq!(hidden["revision"]["userhidden"], true, "{hidden}");

    // 03 §9.6 step 2: a purge of the record's tag deletes its `d:` keys.
    db.execute(
        "INSERT INTO ops.purge (tenant, tag, reason) VALUES ($1, $2, 'erase')",
        &[&TENANT, &format!("record:{partition}:{offset}")],
    )
    .await
    .unwrap();
    purge_l1(&app, &l1).await;
    assert!(
        l1.keys_matching(&format!("c{e}:{TENANT}:d:{partition}:{offset}:*"))
            .await
            .unwrap()
            .is_empty()
    );
}

/// `d:` (03 §12.1; 0119 A10; 0118 §1): a change kept for one entity is never served under
/// another's URL. Two local entities share their generations, so before the key named the
/// entity, `/entity/{Q2}/changes/{P}/{O}` with `(P, O)` a record of Q1 found Q1's entry and
/// served Q1's change, publicly and tagged as Q2's, even once Q1 was restricted.
#[tokio::test(flavor = "multi_thread")]
async fn a_diff_is_served_only_under_its_own_entity() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("l1diffid").await;
    let Some(l1) = with_l1(&app, &database).await else {
        eprintln!("TRIPLESPACE_TEST_VALKEY_URL is not set; skipping");
        return;
    };
    let mut anon = Client {
        router: alice.router.clone(),
        cookie: None,
    };
    let t = alice.csrf().await;
    let q1 = item(&mut alice, "Confidential item", &enc(&t)).await;
    let q2 = item(&mut alice, "Public item", &enc(&t)).await;
    let db = direct(&database).await;
    let row = db
        .query_one(
            "SELECT partition, \"offset\" FROM view.activity
             WHERE tenant = $1 AND target_id = $2 ORDER BY \"offset\" DESC LIMIT 1",
            &[&TENANT, &q1],
        )
        .await
        .unwrap();
    let partition = scatter_log_postgres::ids::partition_from_db(row.get(0));
    let offset: i64 = row.get(1);

    // Q1's change, read while Q1 is public, is kept under a key naming Q1.
    let own = anon
        .rest(
            "GET",
            &format!("/entity/{q1}/changes/{partition}/{offset}"),
            None,
        )
        .await;
    assert_eq!(own.status, StatusCode::OK, "{}", own.body);
    assert_eq!(own.body["entity"], q1.as_str());
    let e = l1.epoch();
    let key = only_key(&l1, &format!("c{e}:{TENANT}:d:{partition}:{offset}:*")).await;
    assert!(key.contains(&format!(":{q1}:")), "{key}");

    // Q1 restricted to the board: Q1's change is refused, and asked for under Q2, which
    // the reader may read, it is not found rather than served from Q1's entry.
    common::write_acl(
        &db,
        TENANT,
        &format!("acl:entity:{q1}"),
        "board",
        "confidential",
        None,
    )
    .await;
    let refused = anon
        .rest(
            "GET",
            &format!("/entity/{q1}/changes/{partition}/{offset}"),
            None,
        )
        .await;
    assert_ne!(refused.status, StatusCode::OK, "{}", refused.body);
    let other = anon
        .rest(
            "GET",
            &format!("/entity/{q2}/changes/{partition}/{offset}"),
            None,
        )
        .await;
    assert_eq!(other.status, StatusCode::NOT_FOUND, "{}", other.body);
    assert_ne!(other.body["entity"], q1.as_str(), "{}", other.body);

    // Nor does an entry written under Q2's key by anything else get served as Q2's change:
    // the body is checked against the entity asked about.
    let record = (partition, u64::try_from(offset).unwrap());
    let q2_key = d_key(&l1, &database, &q2, record).await;
    let kept = l1.get(&key).await.expect("Q1's entry is kept");
    assert!(
        l1.set(&q2_key, &kept, std::time::Duration::from_mins(1))
            .await
    );
    let forged = anon
        .rest(
            "GET",
            &format!("/entity/{q2}/changes/{partition}/{offset}"),
            None,
        )
        .await;
    assert_eq!(forged.status, StatusCode::NOT_FOUND, "{}", forged.body);
}

/// What L1 keeps of a thread and of its talk page's listing, and the generations of the two
/// pages that their keys name, before a restriction is written.
struct KeptThread {
    thread: u64,
    talk: u64,
    keys: Vec<triplespace_cache::Key>,
    generations: [i32; 2],
}

impl KeptThread {
    /// The entries L1 holds now, of which each family has one at least.
    async fn now(l1: &L1, db: &tokio_postgres::Client, thread: u64, talk: u64) -> Self {
        let mut keys = Vec::new();
        for kept in [format!("th:{thread}"), format!("tp:{talk}")] {
            let of = l1
                .keys_matching(&format!("c{}:{TENANT}:{kept}:*", l1.epoch()))
                .await
                .unwrap();
            assert!(!of.is_empty(), "L1 keeps no `{kept}`");
            keys.extend(of);
        }
        Self {
            thread,
            talk,
            keys,
            generations: Self::generations(db, thread, talk).await,
        }
    }

    async fn generations(db: &tokio_postgres::Client, thread: u64, talk: u64) -> [i32; 2] {
        let mut out = [0; 2];
        for (g, page) in out.iter_mut().zip([thread, talk]) {
            *g = db
                .query_one(
                    "SELECT generation FROM view.page WHERE tenant = $1 AND page_id = $2",
                    &[&TENANT, &i64::try_from(page).unwrap()],
                )
                .await
                .unwrap()
                .get(0);
        }
        out
    }

    /// Fails unless the restriction that has just answered moved both generations, so that
    /// no read asks for an entry from before it, and its purge, once the worker and L1's
    /// consumer have run, deleted every one of them (03 §9.6 steps 1 and 2).
    async fn lapsed(
        self,
        app: &App,
        database: &str,
        l1: &L1,
        db: &tokio_postgres::Client,
        what: &str,
    ) {
        let now = Self::generations(db, self.thread, self.talk).await;
        for ((page, before), now) in ["thread", "talk page"]
            .iter()
            .zip(self.generations)
            .zip(now)
        {
            assert!(now > before, "{what}: the {page}'s generation stayed {now}");
        }
        super::erasure::drain(database).await;
        purge_l1(app, l1).await;
        for k in &self.keys {
            assert!(l1.get(k).await.is_none(), "{what}: the purge left {k}");
        }
    }
}

/// `th:` and `tp:` (03 §9.4, §12.1; 0119 A9): a thread and its talk page's listing are kept
/// for their visibility set and served from there to every reader who satisfies it; a
/// reply moves both keys; a post whose text a `record` ACL hides from the set's reader is
/// answered to each reader for itself, the entry holding only that it is; a thread
/// restricted to a group is kept under that group's segment, and served to no one
/// outside it. The keys are their families' builders' (0127 §3).
///
/// The restrictions are written through the routes that serve them, and each of the three,
/// a post hidden, the talk page restricted and that restriction lifted, moves the
/// generations of the thread and of its talk page and has the entries from before it
/// deleted (03 §9.6; [`KeptThread::lapsed`]).
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn a_thread_and_its_listing_are_kept_for_their_visibility_set() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("l1thread").await;
    let Some(l1) = with_l1(&app, &database).await else {
        eprintln!("TRIPLESPACE_TEST_VALKEY_URL is not set; skipping");
        return;
    };
    let mut anon = Client {
        router: alice.router.clone(),
        cookie: None,
    };
    grant(&app, "Alice", "board").await;
    let at = alice.csrf().await;
    let t = enc(&at);
    let r = alice
        .api_post(&format!(
            "action=edit&title=Project:Porch&text=Open.&token={t}"
        ))
        .await;
    let page = r["edit"]["pageid"].as_u64().expect("a page");
    let r = alice
        .rest(
            "POST",
            "/thread",
            Some(
                json!({"target": {"kind": "page", "id": page}, "subject": "Kept subject",
                "text": "First post.", "token": at}),
            ),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let thread = r.body["thread"].as_u64().unwrap();
    let first_post = r.body["revid"].as_u64().unwrap();
    let e = l1.epoch();

    // Read once by anyone, the thread is kept for the empty set; read again, by a reader
    // in more groups too, it is served from there.
    let read = anon.rest("GET", &format!("/thread/{thread}"), None).await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.body);
    let talk = read.body["home"]["talk_page_id"].as_u64().unwrap();
    let th = only_key(&l1, &format!("c{e}:{TENANT}:th:{thread}:*")).await;
    assert!(th.contains(":-"), "the public form's segment: {th}");
    tamper(&l1, &th, |v| v["subject"] = json!("From L1")).await;
    for who in [&mut anon, &mut alice] {
        let got = who
            .rest("GET", &format!("/thread/{thread}"), None)
            .await
            .body;
        assert_eq!(got["subject"], "From L1", "{got}");
    }
    let listing = format!("/page/{talk}/threads");
    let got = anon.rest("GET", &listing, None).await;
    assert_eq!(got.status, StatusCode::OK, "{}", got.body);
    assert_eq!(got.body["threads"][0]["id"], thread, "{}", got.body);
    let tp = only_key(&l1, &format!("c{e}:{TENANT}:tp:{talk}:*")).await;
    tamper(&l1, &tp, |v| v[0]["subject"] = json!("Listed from L1")).await;
    let got = alice.rest("GET", &listing, None).await.body;
    assert_eq!(got["threads"][0]["subject"], "Listed from L1", "{got}");

    // A reply moves the thread's revision and the page's listing version, so both are
    // read afresh under new keys.
    let r = alice
        .rest(
            "POST",
            &format!("/thread/{thread}/post"),
            Some(json!({"inReplyTo": first_post, "text": "A reply.", "token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let reply = r.body["revid"].as_u64().unwrap();
    let got = anon
        .rest("GET", &format!("/thread/{thread}"), None)
        .await
        .body;
    assert_eq!(got["subject"], "Kept subject", "{got}");
    let got = anon.rest("GET", &listing, None).await.body;
    assert_eq!(got["threads"][0]["subject"], "Kept subject", "{got}");
    assert_eq!(got["threads"][0]["posts"], 2, "{got}");

    // The reply's text hidden from all but administrators: the set's reader is refused it,
    // so the entry says only that, and each reader is answered for itself.
    let db = direct(&database).await;
    let before = KeptThread::now(&l1, &db, thread, talk).await;
    let r = alice
        .api_post(&format!(
            "action=revisiondelete&type=revision&ids={reply}&hide=content&reason=test&token={t}"
        ))
        .await;
    assert_eq!(
        r["revisiondelete"]["items"][0]["texthidden"], true,
        "the reply's text is hidden: {r}"
    );
    before
        .lapsed(&app, &database, &l1, &db, "a post hidden")
        .await;
    let note = |body: &Value| {
        body["posts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == reply)
            .cloned()
            .unwrap()
    };
    let seen = anon
        .rest("GET", &format!("/thread/{thread}"), None)
        .await
        .body;
    assert_eq!(note(&seen)["content"], Value::Null, "{seen}");
    let seen = alice
        .rest("GET", &format!("/thread/{thread}"), None)
        .await
        .body;
    assert_eq!(
        note(&seen)["content"],
        "A reply.",
        "an administrator sees it: {seen}"
    );
    let kept = l1
        .keys_matching(&format!("c{e}:{TENANT}:th:{thread}:*"))
        .await
        .unwrap();
    let mut inexact = false;
    for k in &kept {
        inexact |= l1.get(k).await.as_deref() == Some(b"null".as_slice());
    }
    assert!(inexact, "{kept:?}");

    // The talk page restricted to the board: the listing is kept under the board's
    // segment, served to the board and to no one else.
    let got = anon.rest("GET", &listing, None).await;
    assert_eq!(got.status, StatusCode::OK, "{}", got.body);
    let before = KeptThread::now(&l1, &db, thread, talk).await;
    let acl = format!("/acl/page/{talk}");
    let r = alice
        .rest(
            "PUT",
            &acl,
            Some(json!({"restrictions": {"read": {"group": "board"}}, "token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    before
        .lapsed(&app, &database, &l1, &db, "the talk page restricted")
        .await;
    let got = alice.rest("GET", &listing, None).await;
    assert_eq!(got.status, StatusCode::OK, "{}", got.body);
    let restricted = l1
        .keys_matching(&format!("c{e}:{TENANT}:tp:{talk}:*:v*"))
        .await
        .unwrap();
    assert_eq!(restricted.len(), 1, "{restricted:?}");
    assert_eq!(
        anon.rest("GET", &listing, None).await.status,
        StatusCode::NOT_FOUND
    );

    // The restriction lifted: what was kept for the board goes, and everyone reads the
    // listing again.
    let got = alice.rest("GET", &format!("/thread/{thread}"), None).await;
    assert_eq!(got.status, StatusCode::OK, "{}", got.body);
    let before = KeptThread::now(&l1, &db, thread, talk).await;
    let r = alice.rest("DELETE", &acl, Some(json!({"token": at}))).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    before
        .lapsed(&app, &database, &l1, &db, "the restriction lifted")
        .await;
    let got = anon.rest("GET", &listing, None).await;
    assert_eq!(got.status, StatusCode::OK, "{}", got.body);
    assert_eq!(got.body["threads"][0]["id"], thread, "{}", got.body);
}
