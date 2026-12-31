//! The erasure battery (0126 §3; 03 §9.11): a test erases or hides what it planted and
//! then looks everywhere. This module holds the four steps and the erasures; the hidings
//! are `hiding.rs`, which calls the same steps.
//!
//! **The fixtures and the reads are the marker test's** (09 §9.8 rule 4), planted with no
//! restriction on them ([`plant`], over [`marker::plant_open`]): an item with two change
//! sets, a page with two revisions and a subpage, a thread with a second account's
//! reply, an uploaded file, an item that is the same thing as a source's, an inverse
//! rule and the update stream, each text with a marker of its own. A test adds what it
//! alone needs: a job's import, a second account's tags, a block's reason, a setting.
//!
//! 1. **Fill** ([`fill`]). Every read of the marker test's generator, and one of the
//!    update stream from its horizon ([`STREAM_READ`]), is sent with no credential. Each
//!    answer's tags, its `Cache-Control` and the markers it held are kept ([`Filled`]).
//!    A marker no answer holds fails the test unless [`NOT_SERVED`] lists it. Where L1 is
//!    on, the markers some value of it now holds are held to [`IN_L1`], both ways: step 4's
//!    search of L1 can fail for those alone. That a marker is in some answer that carries
//!    its subject's tag, unless [`NOT_TAGGED`] lists it, is held apart from `fill`, by
//!    `the_open_fixtures_are_served_and_their_answers_tagged` alone. A marker is a text,
//!    and an answer can name what is gone by its ID and no text: the item an inverse rule
//!    projects the erased one's statement onto does, and so does the other member of its
//!    cluster. A test whose act takes such a statement asks for those two as well, and
//!    looks for the ID in what they answer ([`fill_withholding`]). Nowhere else is an ID
//!    looked for: another item's own statement, a page's link and the stream's patterns
//!    name an erased or hidden item by design (09 §9.8).
//! 2. **Erase**, through the erase route, one test for a comment, for a content and a
//!    text, for the subjects whole, for what a job wrote and for an attestation alone.
//! 3. **Search the stores** ([`seen_first`] before, [`gone`] after).
//!    Every column of every table of `view`, `private`, `log` and `ops` is read from
//!    `information_schema`, so a table added later is searched without anyone listing
//!    it. A search that finds nothing proves nothing, so each marker is looked for
//!    before the erasure too, and one in no column of `log`, or in none of `view` unless
//!    [`LOG_ONLY`] lists it, fails the test. What an erasure leaves for an erasure of
//!    its own, an imported author's name, is held to the one record that keeps it
//!    ([`records_holding`]).
//! 4. **Search the outputs** ([`outputs_gone`]). Every answer of step 1 that held a
//!    marker carried a tag the act queued, letter for letter. An erasure queues its
//!    tenant's tag too (0126 A54), which reaches the answers about another subject and
//!    those about no one subject; after a hiding that does not queue it, an answer about
//!    no one subject is held to its life ([`TENANT_WIDE_SECONDS`]) instead. The reads are sent
//!    again when the act answers and once the worker, L1's consumer, the purge hook and
//!    the blob worker have run; the stub purge address was then sent every tag queued.
//!    L1 is searched when its consumer has passed and before the second reads, which
//!    keep again what they compose ([`l1_held_to`]), and is held to one of two things
//!    ([`InL1`]): no value holds a marker; or, after a hiding of the whole tenant's
//!    answers, which deletes no key, what L1 keeps is printed and held to nothing
//!    ([`InL1::Unreachable`]).
//!
//! **Every list is checked both ways**, so each only shrinks, and an entry whose finding
//! no longer shows fails the test as an unlisted finding does:
//! - [`REACHED`] and [`OUT_OF_PATH`]: each output of `outputs.toml` is read by named
//!   operations or named as out of the reads' path with what stands for it, held against
//!   the registry and `Output::may_hold_after`; [`REACHED_HOLDS_NONE`] names the reached
//!   outputs whose reads hold no marker of the fixtures, for which step 4 cannot fail.
//! - [`UNPURGED_KNOWN`]: answers no tag a deletion queued reaches, which draw a deleted
//!   item's label as a label source: a ceiling the registry names (0126 A53). An erasure
//!   and a confidential restriction leave none (0126 A53, A54).
//!
//! No list excuses a marker found: in a column after an erasure, or in an answer after an
//! erasure or a hiding.
//!
//! An erasure is allowed no wait: every read answers without what was erased as soon as
//! the erasure does, a suggestion list that L1 kept among them (0126 A56), and an `ETag`
//! from before it answers `304` in no process (0126 A55).
//!
//! Not looked for: an attestation's actor key, which the actor's own rows hold as well,
//! so it is no marker; the comparison with a rebuild covers it
//! (`an_erased_attestation_is_in_no_store`; `erasure.rs`).
//!
//! **Without a test Valkey the L1 half is skipped**, with a line saying so, and the rest
//! runs: which markers L1 holds after step 1, and what it holds after its purge, are
//! asserted only where `TRIPLESPACE_TEST_VALKEY_URL` is set.

use super::erasure::drain;
use super::marker::{
    FILE_COMMENT, FILE_TEXT, FILE_TITLE, FIRST_BODY, FIRST_CATEGORY, FIRST_LINK, ITEM_ALIAS,
    ITEM_DESCRIPTION, ITEM_EXTERNAL, ITEM_FIRST_DESC, ITEM_FIRST_LABEL, ITEM_LABEL, ITEM_SAME,
    ITEM_SUMMARY, ITEM_VALUE, REPLY_TEXT, SEALED_BODY, SEALED_CATEGORY, SEALED_SECOND,
    SEALED_SUMMARY, SEALED_TITLE, SEALED_WANTED, SEALED_WORD, SUB_BODY, SUB_TITLE, THREAD_LINK,
    THREAD_SUBJECT, THREAD_TEXT,
};
use super::*;
use std::collections::{BTreeMap, BTreeSet};
use triplespace_db::stores::Act;

/// What a comment's erasure takes: the summary of the item's change sets, and of the
/// page's revisions.
pub(super) const COMMENTS: &[&str] = &[ITEM_SUMMARY, SEALED_SUMMARY];

/// What the erasure of the first change set's content and of the first revision's text
/// takes: what only they said.
pub(super) const FIRSTS: &[&str] = &[
    ITEM_FIRST_LABEL,
    ITEM_FIRST_DESC,
    FIRST_BODY,
    FIRST_LINK,
    FIRST_CATEGORY,
];

/// Every text of the item, the item linked to a source's, the page, its subpage and the
/// thread, which the erasure of those five subjects takes.
pub(super) const ALL: &[&str] = &[
    ITEM_FIRST_LABEL,
    ITEM_FIRST_DESC,
    ITEM_LABEL,
    ITEM_DESCRIPTION,
    ITEM_ALIAS,
    ITEM_VALUE,
    ITEM_EXTERNAL,
    ITEM_SUMMARY,
    ITEM_SAME,
    SEALED_TITLE,
    FIRST_BODY,
    FIRST_LINK,
    FIRST_CATEGORY,
    SEALED_BODY,
    SEALED_WORD,
    SEALED_SECOND,
    SEALED_WANTED,
    SEALED_CATEGORY,
    SEALED_SUMMARY,
    SUB_TITLE,
    SUB_BODY,
    THREAD_SUBJECT,
    THREAD_TEXT,
    THREAD_LINK,
    REPLY_TEXT,
];

/// The uploaded file's texts, which no test erases yet: they are served, and so looked
/// for in the reads.
pub(super) const FILE: &[&str] = &[FILE_TITLE, FILE_COMMENT, FILE_TEXT];

/// The markers no table of `view` holds: a post's text is read from its record.
const LOG_ONLY: &[&str] = &[THREAD_TEXT, REPLY_TEXT];

/// What was planted: the fixtures, and the subjects of them the tests erase.
pub(super) struct Planted {
    /// The item, and its first change set.
    pub(super) item: String,
    pub(super) item_first: u64,
    /// The item minted as the same thing as the source's [`ITEM_SAME`].
    pub(super) linked: String,
    /// The item the planted one is *part of*, which an inverse rule projects *has part*
    /// onto (06 §7.5). It is the same thing as the source's [`marker::LOADED_OPEN`],
    /// which is the other member of its cluster and holds its fused body.
    pub(super) whole: String,
    /// The page, its first revision, and its subpage, whose title holds the page's.
    pub(super) page: u64,
    pub(super) page_first: u64,
    pub(super) sub: u64,
    pub(super) thread: u64,
    pub(super) fixtures: marker::Fixtures,
}

pub(super) fn ok(v: &Value) -> &Value {
    assert!(v.get("error").is_none(), "{v}");
    v
}

/// Plants the marker test's fixtures, open, as Alice ([`marker::plant_open`]) and runs the
/// worker, so every projection that folds them has. The tenant's update stream is on from
/// before the first of them, an item is minted as the same thing as a source's, and the
/// item's second change set states it is part of another item under an inverse rule: so
/// the stream's tables, the identity tables and the projected statements hold what an
/// erasure has to reach (0126 A11, A12, A13).
pub(super) async fn plant(b: &mut Battery) -> Planted {
    grant(&b.app, "Alice", "suppress").await;
    let mut dana = account(&b.alice.router, "Dana", "dana-secret-1234").await;
    let db = direct(&b.database).await;
    marker::updates_on(&mut b.alice, &db).await;
    drain(&b.database).await;
    let f = marker::plant_open(&b.database, &mut b.alice, &mut dana, &db, &b.app).await;
    drain(&b.database).await;
    assert_eq!(
        projected_onto(&b.database, &f.whole, &f.entity).await,
        1,
        "the inverse rule projected the item's statement"
    );
    Planted {
        item: f.entity.clone(),
        item_first: f.entity_revs[0],
        linked: f.linked.clone(),
        whole: f.whole.clone(),
        page: f.sealed_id,
        page_first: f.sealed_revs[0],
        sub: f.sub_id,
        thread: f.thread_id,
        fixtures: f,
    }
}

/// How many composed rows of `target` name `source` in their body: the statement an
/// inverse rule projects holds the source's ID and no text of its own, so no marker
/// finds it.
async fn projected_onto(database: &str, target: &str, source: &str) -> i64 {
    direct(database)
        .await
        .query_one(
            "SELECT count(*) FROM view.entity WHERE tenant = $1 AND id = $2
                AND encode(resolved, 'escape') LIKE '%\"' || $3 || '\"%'",
            &[&TENANT, &target, &source],
        )
        .await
        .unwrap()
        .get(0)
}

/// Every column that holds one of `markers` ([`common::held_at`]).
pub(super) async fn held(database: &str, markers: &[&str]) -> BTreeMap<String, BTreeSet<String>> {
    common::held_at(database, markers).await
}

/// Fails unless each of `markers` is in some column of `log` and, but for those of
/// [`LOG_ONLY`], some column of `view`: what the search cannot see, it cannot show to be
/// erased. A marker of [`LOG_ONLY`] found in a view fails too, so that list only shrinks.
pub(super) async fn seen_first(database: &str, markers: &[&str]) {
    let found = held(database, markers).await;
    let in_schema = |schema: &str, m: &str| {
        found
            .iter()
            .any(|(column, ms)| column.starts_with(schema) && ms.contains(m))
    };
    for m in markers {
        assert!(
            in_schema("log.", m),
            "`{m}` is in no column of `log` before the erasure, so the search would not see \
             it left behind: {found:#?}"
        );
        assert_eq!(
            in_schema("view.", m),
            !LOG_ONLY.contains(m),
            "`{m}` in a column of `view` before the erasure, against the list of what no \
             view holds: {found:#?}"
        );
    }
}

/// Fails if a marker of `markers` is in any column.
async fn gone(database: &str, markers: &[&str], when: &str) {
    let found = held(database, markers).await;
    assert!(found.is_empty(), "{when}, a marker is still in {found:#?}");
}

/// The records of the log whose bytes hold `marker`, as (partition, offset), in order.
async fn records_holding(db: &tokio_postgres::Client, marker: &str) -> Vec<(u64, u64)> {
    db.query(
        "SELECT partition, \"offset\" FROM log.record
          WHERE encode(body, 'escape') ILIKE '%' || $1 || '%' ORDER BY 1, 2",
        &[&marker],
    )
    .await
    .expect("the log's records")
    .iter()
    .map(|r| {
        let (p, o): (i64, i64) = (r.get(0), r.get(1));
        (
            u64::from_ne_bytes(p.to_ne_bytes()),
            u64::try_from(o).unwrap(),
        )
    })
    .collect()
}

/// Every entry of the tenant's stored reports.
async fn report_entries(database: &str) -> Vec<(String, String, Option<i64>)> {
    direct(database)
        .await
        .query(
            "SELECT report, key, sort_value FROM view.report_entry
             WHERE tenant = $1 ORDER BY report, key",
            &[&TENANT],
        )
        .await
        .expect("the reports' entries")
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect()
}

fn body(parts: Option<Value>, token: &str) -> Value {
    let mut b = json!({"reason": "privacy", "authority": "ticket:9100", "token": token});
    if let Some(p) = parts {
        b["parts"] = p;
    }
    b
}

async fn erase_at(c: &mut Client, path: &str, body: Value) {
    let r = c.rest("POST", &format!("{path}/erase"), Some(body)).await;
    assert_eq!(r.status, StatusCode::OK, "{path}: {}", r.body);
}

/// The path of a revision's record, as `rvprop=record` names it.
async fn record_of(c: &mut Client, revid: u64) -> String {
    let (partition, offset) = super::erasure::record_of(c, revid).await;
    format!("/record/{partition}/{offset}")
}

/// The outputs of `outputs.toml` that the reads of step 4 reach, each with the operations
/// that read it (the beginning of a probe's key; empty where every read goes through it)
/// and what of it they see. An output is here or in [`OUT_OF_PATH`], and
/// [`every_output_is_read_again_or_named`] holds both lists against the registry, so an
/// output added to it fails that test until someone says how the battery reaches it.
const REACHED: &[(&str, &[&str], &str)] = &[
    (
        "update-stream",
        &[STREAM_READ],
        "the stored deltas, as the stream serves them from its horizon: a \
         read of the battery's own, since the generator knows no cursor and its reads of \
         `GET /updates` are refused",
    ),
    (
        "dumps",
        &["GET /dumps/"],
        "the listings of the dumps and of the bundle; the fixtures' instance writes no dump, \
         and a dump's withdrawal has its own tests",
    ),
    ("search-pages", &["list=search"], "the pages' search"),
    (
        "search-terms",
        &["action=wbsearchentities", "GET /suggest"],
        "the entities' search and suggestions",
    ),
    (
        "reports",
        &["list=querypage", "GET /reports"],
        "the stored reports",
    ),
    ("statistics", &["meta=siteinfo"], "the counts"),
    ("media", &["GET /file/"], "a file's versions and its bytes"),
    (
        "cache-l0",
        &[],
        "every read is answered by the one process whose memory it is",
    ),
    (
        "cache-l1",
        &["action=wbgetclaims", "action=wbgetentities", "GET /entity/"],
        "what the reads composed is read back from it, and its values are searched \
         themselves where a test Valkey is given",
    ),
];

/// The outputs of [`REACHED`] whose reads answer with no marker the subject test erases,
/// and why: step 4 cannot fail for one of these whatever the product does, so "reached"
/// says only that its reads are sent. Checked both ways by
/// `an_erased_subject_is_in_no_store`: an output listed here whose read does hold a marker
/// fails it, as does one not listed whose reads hold none.
const REACHED_HOLDS_NONE: &[(&str, &str)] = &[
    (
        "dumps",
        "the fixtures' instance writes no dump, so the listings are empty; a dump's \
         withdrawal has its own tests",
    ),
    (
        "statistics",
        "the counts are numbers, and hold no text of a record",
    ),
    (
        "media",
        "no test here erases the uploaded file, whose texts are not among the markers \
         erased; the `upload` tests erase a file's versions and its page",
    ),
    (
        "cache-l0",
        "no operation is its own; what it holds of the fixtures is an entity's versions, \
         which `an_erased_content_is_in_no_store` asks for by `ETag`, and the table of \
         names, which `an_erased_setting_is_heard_by_a_listening_server` erases from",
    ),
];

/// The outputs the reads of step 4 do not reach, why, and what the tests check in its
/// place where it holds a part of a record. Checked both ways with [`REACHED`], and
/// against each entry of the registry by [`every_output_is_read_again_or_named`]: one that
/// holds a part and has nothing standing for it is one whose entry allows it the part
/// until a ceiling, for an erasure and for a hiding
/// (`triplespace_db::stores::Output::may_hold_after`).
const OUT_OF_PATH: &[(&str, &str, Option<&str>)] = &[
    (
        "cache-l2",
        "no proxy stands in front of the test's router",
        Some(
            "what a proxy is owed is the tags: each answer that held a marker carried one \
             the erasure queued, and the stub hook is sent every tag queued",
        ),
    ),
    (
        "web-cache",
        "the web tier is another program, with no purge: its entry says `expires`, and it \
         revalidates each use against the answers read here",
        None,
    ),
    (
        "query-store",
        "an operator's store outside the instance",
        Some("it is reached only as the stream's deletions, which the reads of `GET /updates` see"),
    ),
    (
        "mail",
        "holds no part of a record, and no route serves it",
        None,
    ),
    (
        "inbox",
        "a viewer's own, which a reader with no account is refused; it holds no part of a \
         record, and `private.inbox` is in the search of the stores",
        None,
    ),
    (
        "export-files",
        "a viewer's own, which a reader with no account is refused",
        Some(
            "`an_erasure_takes_the_kept_export_files` and \
             `an_export_an_erasure_overtook_deletes_its_own_file` read it as its submitter",
        ),
    ),
];

/// The answers that held a marker and carried no tag an ordinary deletion or hiding
/// queued, which are left to a proxy's `s-maxage` by decision (0126 A53): the operation as
/// a probe's key names it, the beginning of the tag of the subject the answer is about, the
/// markers such an answer may hold (the label and the description another entity is shown
/// by), and why. Only an answer about a subject the test did not hide, which holds no other
/// marker, is excused: one that carries a tag of a hidden subject and no queued tag is a
/// leak whatever its operation. Checked both ways: an operation listed here whose every such
/// answer is reached by a queued tag fails the test. An erasure and a confidential
/// restriction are excused none of them: each queues its tenant's tag, which every such
/// answer carries (0126 A53, A54).
const UNPURGED_KNOWN: &[(&str, &str, &[&str], &str)] = &[
    (
        "GET /wiki/Special:EntityData/{file}",
        "entity:",
        &[ITEM_LABEL, ITEM_DESCRIPTION],
        "the RDF of an item whose statement names the deleted one holds that one's label and \
         description, and carries its own entity's tag alone: label sources are not tagged, \
         and a proxy keeps the answer to its `s-maxage` (03 §10.3; 0126 A53)",
    ),
    (
        "action=parse",
        "page:",
        &[ITEM_LABEL],
        "the render of a page that links to the deleted item holds its label, and carries its \
         own page's tag alone: label sources are not tagged (03 §10.3; 0126 A53)",
    ),
];

/// The longest a proxy serves an answer about no one subject, which no purge of a subject
/// reaches: the default `s-maxage` (03 §10.1, §10.4), which no setting lengthens for such
/// an answer, and the `stale-while-revalidate` that follows it (0127 A5, A8). What such an
/// answer is held to after an ordinary deletion or hiding, which does not queue the
/// tenant's tag (0126 A53); an erasure and a confidential restriction queue it, which
/// purges the answer (0126 A54).
const TENANT_WIDE_SECONDS: u64 = 60 + 300;

/// 0126 §3; 03 §9.11 step 4: every output of the registry is one the battery's reads
/// reach or one it names as out of their path, and neither list names an output the
/// registry does not have. Only an output whose entry says `expires` is allowed a marker
/// after the act, which the tests read from the registry
/// (`triplespace_db::stores::Output::may_hold_after`): an output out of the reads' path
/// that holds a part of a record is allowed it by its entry for both acts, or the list
/// names what the tests check in its place.
#[test]
fn every_output_is_read_again_or_named() {
    use triplespace_db::stores::Allowance;
    let outputs = triplespace_db::stores::outputs().unwrap();
    let declared: BTreeSet<&str> = outputs.iter().map(|o| o.name.as_str()).collect();
    let reached: BTreeSet<&str> = REACHED.iter().map(|(name, _, _)| *name).collect();
    let out: BTreeSet<&str> = OUT_OF_PATH.iter().map(|(name, _, _)| *name).collect();
    assert_eq!(reached.len(), REACHED.len(), "an output is reached twice");
    assert_eq!(out.len(), OUT_OF_PATH.len(), "an output is named twice");
    assert!(
        reached.is_disjoint(&out),
        "reached and out of the path: {:?}",
        reached.intersection(&out).collect::<Vec<_>>()
    );
    let named: BTreeSet<&str> = reached.union(&out).copied().collect();
    assert_eq!(
        named, declared,
        "the outputs the battery reaches or names, against `outputs.toml`"
    );
    for (name, _, stand_in) in OUT_OF_PATH {
        let output = outputs.iter().find(|o| o.name == *name).unwrap();
        let allowed = |act| output.may_hold_after(act) != Allowance::Nothing;
        let both = allowed(Act::Erase) && allowed(Act::Hide);
        match (output.holds.is_empty(), stand_in) {
            (true, None) => {}
            (true, Some(_)) => panic!("`{name}` holds nothing, and needs nothing in its place"),
            (false, None) => assert!(
                both,
                "`{name}` holds a part of a record, no read reaches it, nothing stands for it, \
                 and its entry does not let it keep the part after each act"
            ),
            (false, Some(_)) => assert!(
                !both,
                "`{name}` is allowed what it holds after each act, and needs nothing in its \
                 place"
            ),
        }
    }
    let quiet: BTreeSet<&str> = REACHED_HOLDS_NONE.iter().map(|(name, _)| *name).collect();
    assert_eq!(quiet.len(), REACHED_HOLDS_NONE.len());
    assert!(
        quiet.is_subset(&reached),
        "listed as holding no marker, and not reached: {:?}",
        quiet.difference(&reached).collect::<Vec<_>>()
    );
}

/// The output a read of `key` reaches, where one of [`REACHED`] names its operation.
fn output_of(key: &str) -> Option<&'static str> {
    REACHED
        .iter()
        .find(|(_, keys, _)| keys.iter().any(|k| key.starts_with(k)))
        .map(|(name, _, _)| *name)
}

/// The ceiling until which a read of `key` may still answer with what `act` reached: its
/// output's entry says `expires` for the act (03 §9.11). `None` where it may hold nothing,
/// which is every output of [`REACHED`] as the registry stands: the two whose entries say
/// `expires` are out of the reads' path, and [`every_output_is_read_again_or_named`] holds
/// them to it.
fn allowed_until(key: &str, act: triplespace_db::stores::Act) -> Option<String> {
    use triplespace_db::stores::{Allowance, outputs};
    let name = output_of(key)?;
    let outputs = outputs().unwrap();
    let output = outputs.iter().find(|o| o.name == name)?;
    match output.may_hold_after(act) {
        Allowance::Until(ceiling) => Some(format!("{name} until {ceiling}")),
        Allowance::Nothing => None,
    }
}

/// How long a shared cache may serve an answer with this `Cache-Control`, in seconds: its
/// `s-maxage`, or its `max-age` where it names none, and then its
/// `stale-while-revalidate`. `None` for an answer that is not public, which no proxy
/// keeps.
fn kept_seconds(cache_control: Option<&str>) -> Option<u64> {
    let c = cache_control?;
    if !c.starts_with("public") {
        return None;
    }
    let of = |name: &str| {
        c.split(',')
            .filter_map(|d| d.trim().strip_prefix(name))
            .find_map(|v| v.parse::<u64>().ok())
    };
    // A public answer that names no life is kept as long as the proxy likes.
    Some(
        of("s-maxage=")
            .or_else(|| of("max-age="))
            .unwrap_or(u64::MAX)
            .saturating_add(of("stale-while-revalidate=").unwrap_or(0)),
    )
}

// 0126 §3; 03 §9.11 step 4: what the life of an answer no purge reaches is read as.
#[test]
fn a_kept_answer_is_served_through_its_stale_time() {
    let kept = |c| kept_seconds(Some(c));
    assert_eq!(
        kept("public, max-age=60, s-maxage=60, stale-while-revalidate=300"),
        Some(360)
    );
    assert_eq!(kept("public, max-age=0, s-maxage=10"), Some(10));
    assert_eq!(kept("public, max-age=86400"), Some(86400));
    assert_eq!(kept("public"), Some(u64::MAX));
    assert_eq!(kept("private, no-store"), None);
    assert_eq!(kept_seconds(None), None);
}

/// The `Cache-Tag`s of the subjects a test erases, or erases a part of: each entity's, the
/// page it is filed under, and each page's. Read before the erasure, which takes an
/// entity's row.
pub(super) async fn tags_of(database: &str, entities: &[&str], pages: &[u64]) -> BTreeSet<String> {
    let db = direct(database).await;
    let mut tags: BTreeSet<String> = pages.iter().map(|p| format!("page:{p}")).collect();
    for id in entities {
        let page: Option<i64> = db
            .query_one(
                "SELECT page_id FROM view.entity WHERE tenant = $1 AND id = $2",
                &[&TENANT, id],
            )
            .await
            .expect("the entity's row")
            .get(0);
        tags.insert(format!("entity:{id}"));
        tags.extend(page.map(|p| format!("page:{p}")));
    }
    tags
}

/// The newest row of the purge queue.
pub(super) async fn purge_mark(db: &tokio_postgres::Client) -> i64 {
    db.query_one("SELECT coalesce(max(id), 0) FROM ops.purge", &[])
        .await
        .unwrap()
        .get(0)
}

/// The tenant's tags queued after `since`.
pub(super) async fn queued_since(db: &tokio_postgres::Client, since: i64) -> BTreeSet<String> {
    db.query(
        "SELECT tag FROM ops.purge WHERE tenant = $1 AND id > $2",
        &[&TENANT, &since],
    )
    .await
    .unwrap()
    .iter()
    .map(|r| r.get(0))
    .collect()
}

/// The battery's own read of the update stream ([`fill`]).
pub(super) const STREAM_READ: &str = "GET /updates from its horizon";

/// What step 1 recorded: the reads, what each was answered, the purge queue's newest row
/// when they were, and the markers L1 held then.
pub(super) struct Filled {
    pub(super) probes: Vec<marker::Probe>,
    pub(super) seen: Vec<marker::Seen>,
    pub(super) since: i64,
    pub(super) in_l1: BTreeSet<String>,
    /// The outputs of [`REACHED`] a read of which answered with a marker to erase.
    pub(super) exercised: BTreeSet<&'static str>,
    /// The ID no answer about the entities `through` asks for may hold once the act has
    /// answered, where the test names one ([`fill_withholding`]).
    withheld: Option<Withheld>,
}

/// An entity's ID that other entities' answers hold by a statement of its own, and never
/// by one of theirs: what the act takes, or hides, takes the ID out of them with it.
pub(super) struct Withheld {
    id: &'static str,
    /// The entities asked about, and the reads of them.
    of: Vec<String>,
    through: Vec<marker::Probe>,
}

/// The reads of `ids`, each of which answers with every statement of the entity: its own,
/// those an inverse rule projects onto it (06 §7.2) and those of the other members of its
/// cluster. The generator asks for none of the entities these are sent for.
fn statements_of(ids: &[String]) -> Vec<marker::Probe> {
    let mut out = Vec::new();
    for id in ids {
        let path = enc(id);
        for (key, uri) in [
            (
                "action=wbgetentities",
                format!("/w/api.php?action=wbgetentities&ids={path}&format=json&formatversion=2"),
            ),
            (
                "action=wbgetclaims",
                format!("/w/api.php?action=wbgetclaims&entity={path}&format=json&formatversion=2"),
            ),
            (
                "GET /wiki/Special:EntityData/{file}",
                format!("/wiki/Special:EntityData/{path}.json"),
            ),
            (
                "GET /wiki/Special:EntityData/{file}",
                format!("/wiki/Special:EntityData/{path}.ttl"),
            ),
            (
                "GET /entity/{id}/page",
                format!("/w/rest.php/triplespace/v0/entity/{path}/page"),
            ),
        ] {
            out.push(marker::Probe {
                key: key.to_string(),
                uri,
            });
        }
    }
    out
}

/// The lines of the update stream, read again from where step 1 read it, that state
/// something of one of the entities of `w` and name the withheld ID. A line about the
/// withheld entity itself, or a pattern that takes it out, is none of them: the stream
/// names what it withdraws to a reader who held it (02 §6.4).
async fn stream_states(b: &Battery, filled: &Filled, w: &Withheld) -> Vec<String> {
    let probe = filled
        .probes
        .iter()
        .find(|p| p.key == STREAM_READ)
        .expect("step 1 read the stream");
    let got = marker::ask(&b.alice.router, None, "GET", &probe.uri, None).await;
    assert_eq!(got.status, 200, "{}: {}", probe.uri, got.text);
    let id = w.id.to_lowercase();
    // An IRI ends in the source's own ID, whatever the instance names the source.
    let of: Vec<String> =
        w.of.iter()
            .map(|id| id.rsplit(':').next().unwrap_or_default().to_lowercase())
            .collect();
    got.text
        .lines()
        .filter(|line| {
            let subject = line
                .find("<http")
                .and_then(|at| line[at..].split_once('>'))
                .map_or("", |(iri, _)| iri);
            of.iter().any(|id| marker::holds_id(subject, id)) && marker::holds_id(line, &id)
        })
        .map(str::to_string)
        .collect()
}

/// Step 1 (03 §9.11): every read the marker test's generator makes of the fixtures is
/// sent once by a reader with no account, with L1 on where a test Valkey is given, and
/// each answer's `Cache-Tag`s and `Cache-Control` are kept with the markers of `erased`
/// it held. Fails unless each of `erased` is in some answer, but for those [`NOT_SERVED`]
/// lists, and unless each output of [`REACHED`] has a read: a marker no read answers with
/// would pass step 4 as gone. Which outputs' reads held one is kept
/// ([`Filled::exercised`]), for the test that holds it to [`REACHED_HOLDS_NONE`].
pub(super) async fn fill(b: &mut Battery, p: &Planted, erased: &[&'static str]) -> Filled {
    fill_step(b, p, erased, Vec::new(), None).await
}

/// [`fill`], with the reads of the entities `of` ([`statements_of`]), which the generator
/// asks for none of, sent and held to step 4 with its own.
pub(super) async fn fill_about(
    b: &mut Battery,
    p: &Planted,
    erased: &[&'static str],
    of: &[&str],
) -> Filled {
    let of: Vec<String> = of.iter().map(|id| (*id).to_string()).collect();
    fill_step(b, p, erased, statements_of(&of), None).await
}

/// [`fill`], for an act that takes a statement of `id` that the answers about the entities
/// `of` show as theirs: the reads of those ([`statements_of`]) are sent with the
/// generator's, each is required to name `id` before the act, and step 4 holds each to
/// name it no longer, when the act answers and after the worker has run, and to have
/// carried a tag the act queued (0126 A49, A50). The update stream is held to the same.
pub(super) async fn fill_withholding(
    b: &mut Battery,
    p: &Planted,
    erased: &[&'static str],
    id: &str,
    of: &[&str],
) -> Filled {
    let of: Vec<String> = of.iter().map(|id| (*id).to_string()).collect();
    let withheld = Withheld {
        id: Box::leak(id.to_string().into_boxed_str()),
        through: statements_of(&of),
        of,
    };
    fill_step(b, p, erased, Vec::new(), Some(withheld)).await
}

#[allow(clippy::too_many_lines)]
async fn fill_step(
    b: &mut Battery,
    p: &Planted,
    erased: &[&'static str],
    also: Vec<marker::Probe>,
    withheld: Option<Withheld>,
) -> Filled {
    let modules = marker::modules(&mut b.alice).await;
    let mut probes = marker::reads(&p.fixtures, &modules);
    // The generator knows no cursor of the stream, so each read it makes of `GET /updates`
    // is refused for its `from`: the stream is read here from the beginning of its
    // current epoch, as a consumer reads it that loaded a dump taken at its horizon.
    let cursor = b.alice.rest("GET", "/updates/cursor", None).await;
    assert_eq!(cursor.status, StatusCode::OK, "{}", cursor.body);
    let epoch = cursor.body["epoch"].as_u64().expect("the stream's epoch");
    let horizon = cursor.body["horizon"].as_u64().expect("its horizon");
    probes.push(marker::Probe {
        key: STREAM_READ.to_string(),
        uri: format!("/w/rest.php/triplespace/v0/updates?from={epoch}%3A{horizon}&limit=1000"),
    });
    probes.extend(also);
    for (name, keys, _) in REACHED {
        assert!(
            keys.is_empty()
                || probes
                    .iter()
                    .any(|p| keys.iter().any(|k| p.key.starts_with(k))),
            "no read reaches the output `{name}` by {keys:?}"
        );
    }
    let marks = marker::Marks {
        tokens: erased.to_vec(),
        ids: Vec::new(),
    };
    let mut seen = marker::read_open(&b.alice.router, &probes, &marks).await;
    if let Some(w) = &withheld {
        let marks = marker::Marks {
            tokens: erased.to_vec(),
            ids: vec![w.id],
        };
        let through = marker::read_open(&b.alice.router, &w.through, &marks).await;
        for s in &through {
            assert!(
                s.held.contains(w.id),
                "{} {} does not name {} before the act, so nothing would show it left there",
                s.key,
                s.uri,
                w.id
            );
        }
        seen.extend(through);
    }
    let served: BTreeSet<&str> = seen.iter().flat_map(|s| s.held.iter().copied()).collect();
    for m in erased {
        assert_ne!(
            served.contains(m),
            NOT_SERVED.iter().any(|(k, _)| k == m),
            "`{m}` in an answer before the erasure, against the list of what no read serves"
        );
    }
    let mut in_l1 = BTreeSet::new();
    if let Some(l1) = &b.l1 {
        // The search of L1 sees what the reads composed, so it would see it left behind.
        let all: Vec<&str> = ALL.iter().chain(FILE).chain(erased).copied().collect();
        let held = super::l1::held_in_l1(l1, &all).await;
        assert!(
            held.values().any(|ms| ms.contains(ITEM_LABEL)),
            "L1 holds the item the reads composed: {held:#?}"
        );
        in_l1 = held
            .values()
            .flatten()
            .filter(|m| erased.contains(&m.as_str()))
            .cloned()
            .collect();
        eprintln!("battery: L1 held {in_l1:?} of the markers to erase");
        // The search of L1 after the act can fail only for a marker it finds now.
        for m in erased {
            assert_eq!(
                in_l1.contains(*m),
                IN_L1.contains(m),
                "`{m}` in a value of L1 after the reads, against the list of what L1 \
                 holds: {held:#?}"
            );
        }
    } else {
        eprintln!("TRIPLESPACE_TEST_VALKEY_URL is not set; skipping the L1 half");
    }
    let since = purge_mark(&direct(&b.database).await).await;
    let exercised = seen
        .iter()
        .filter(|s| !s.held.is_empty())
        .filter_map(|s| output_of(&s.key))
        .collect();
    let filled = Filled {
        probes,
        seen,
        since,
        in_l1,
        exercised,
        withheld,
    };
    if let Some(w) = &filled.withheld {
        assert!(
            !stream_states(b, &filled, w).await.is_empty(),
            "the update stream states nothing of {:?} that names {} before the act",
            w.of,
            w.id
        );
    }
    filled
}

/// The markers some value of L1 holds once step 1's reads were answered, of those any
/// test erases or hides: what a composed entity, a diff, a thread, a thread listing and a
/// suggestion list say. The search of L1 after an act can fail for these alone; for every
/// other marker it finds nothing before the act either, and holds nothing. Checked both
/// ways by [`fill`], where a test Valkey is given.
const IN_L1: &[&str] = &[
    ITEM_FIRST_LABEL,
    ITEM_FIRST_DESC,
    ITEM_LABEL,
    ITEM_DESCRIPTION,
    ITEM_ALIAS,
    ITEM_VALUE,
    ITEM_EXTERNAL,
    ITEM_SUMMARY,
    SEALED_TITLE,
    SUB_TITLE,
    SEALED_WORD,
    THREAD_SUBJECT,
    THREAD_TEXT,
    THREAD_LINK,
    REPLY_TEXT,
    super::hiding::TWIN_LABEL,
    super::hiding::TWIN_DESC,
];

/// Sends every read of step 1 again with no credential, and fails if one answers with a
/// marker of `gone`, or one of an entity that showed another's statement with that one's
/// ID ([`Withheld`]): but for an output whose entry says `expires` for `act`, which is
/// named.
/// No act is allowed a wait: neither for L1's consumer nor for a worker (0126 A51, A52,
/// A56).
async fn read_again(
    b: &Battery,
    filled: &Filled,
    gone: &[&'static str],
    act: triplespace_db::stores::Act,
    when: &str,
) {
    let marks = marker::Marks {
        tokens: gone.to_vec(),
        ids: Vec::new(),
    };
    let mut seen = marker::read_open(&b.alice.router, &filled.probes, &marks).await;
    assert_eq!(seen.len(), filled.probes.len());
    let mut problems = Vec::new();
    if let Some(w) = &filled.withheld {
        let marks = marker::Marks {
            tokens: gone.to_vec(),
            ids: vec![w.id],
        };
        seen.extend(marker::read_open(&b.alice.router, &w.through, &marks).await);
        for line in stream_states(b, filled, w).await {
            problems.push(format!("the update stream still states {line}"));
        }
    }
    for s in &seen {
        for m in &s.held {
            if let Some(until) = allowed_until(&s.key, act) {
                eprintln!("battery: `{m}` is still in {} ({until})", s.uri);
            } else {
                problems.push(format!("`{m}` is still answered by {} {}", s.key, s.uri));
            }
        }
    }
    assert!(problems.is_empty(), "{when}:\n{}", problems.join("\n"));
}

/// What the search of L1's values is held to after the act (step 4).
#[derive(Clone, Copy)]
pub(super) enum InL1 {
    /// No value holds a marker: the act queued the tags that delete the keys.
    Gone,
    /// The values stay to their ceiling under keys that no read asks for again, and why:
    /// the act moved the tenant's visibility epoch, which every key of the tenant holds,
    /// and a tenant's, a namespace's and an actor's tag delete no key of L1
    /// (`triplespace_cache::key::purge_patterns_of`). Such an act is a hiding of the
    /// whole tenant's answers.
    Unreachable(&'static str),
}

/// Whether an act queues the tenant's own tag, which every public answer of the tenant
/// carries (03 §10.4).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum TenantTag {
    /// It does not: an ordinary deletion and an ordinary hiding of a part of a record
    /// (0126 A53). [`outputs_gone`] fails if the tag is in the queue at all, since every
    /// answer would then be reached whatever its own tags.
    Kept,
    /// It does: an erasure (0126 A54), a restriction on a namespace, on the tenant or on
    /// an account's name, and a confidential restriction on anything narrower (03 §9.6;
    /// 0126 A53).
    Queued,
}

/// What step 4 found the answers of step 1 that held a marker to be.
pub(super) struct Reached {
    /// How many carried a subject's tag that the act queued.
    pub(super) purged: usize,
    /// The operations of the answers about another subject that carried no queued tag of
    /// their own and were reached by the tenant's ([`TenantTag::Queued`]), with how many of
    /// each: none for any other act.
    pub(super) by_tenant: BTreeMap<String, usize>,
    /// How many were about no one subject, a list or a feed, and were reached by the
    /// tenant's tag, the only one they carry: none for an act that does not queue it.
    pub(super) lists: usize,
    /// The operations of [`UNPURGED_KNOWN`] among them: none for an act that queues the
    /// tenant's tag.
    pub(super) known: BTreeSet<&'static str>,
}

/// Step 4 (03 §9.11), after an act that reached the markers of `gone` has answered.
///
/// 1. Every answer of step 1 that held one of them carried a tag that the purge queue now
///    holds, letter for letter.
///    - **Where the act queues the tenant's own tag** by its rule ([`TenantTag::Queued`]),
///      every public answer carries it. So that this can still fail, an answer that carries
///      a tag of `erased`, the tags of the subjects the act reached ([`tags_of`]), is held
///      to one of its own tags being queued, its tenant's apart, unless the act hides the
///      whole tenant's answers and names no subject ([`InL1::Unreachable`]). An answer about
///      another subject is reached by the tenant's and named apart ([`Reached::by_tenant`]),
///      for the caller to hold to the ones that carry no subject's tag, and one about no one
///      subject is counted ([`Reached::lists`]).
///    - **After any other act** this fails if the tenant's tag is in the queue at all, since
///      every answer would then pass whatever its own tags. An answer about no one subject,
///      which carries its tenant's tag alone, is one no purge of a subject reaches, and is
///      held to the life such an answer has, [`TENANT_WIDE_SECONDS`] at most (03 §10.4). An
///      answer no queued tag reaches is a leak, but for the operations [`UNPURGED_KNOWN`]
///      lists, and for those only where the answer carries no tag of `erased`.
///
///    An answer that is not public is kept by no proxy.
/// 2. Every read of step 1, sent again at once, answers with none of them: the generation
///    moved, so no kept entry is reachable (03 §9.6 step 1), and a suggestion list's key
///    names the tenant's L0 epoch, which the act moved too (0126 A52, A56).
/// 3. The worker, L1's consumer of the purge queue, the purge hook and the blob worker
///    run. The stub hook was sent every tag queued.
/// 4. Every read, sent once more, answers with none of them.
/// 5. No value of L1 holds one, where a test Valkey is given ([`InL1::Gone`]); or, for a
///    hiding that moves the tenant's visibility epoch and queues no tag that deletes an
///    entry of a subject, what L1 still holds is named and not held against it
///    ([`InL1::Unreachable`]): the reads of step 4, which go through L1, are what show that
///    no key is asked for. Where it queued the suggestion lists' tag, as a restriction on a
///    namespace or on the tenant does, no suggestion list is among what is left (0126 A52).
///
/// Answers with what step 1 gave it to check ([`Reached`]), which its caller holds to
/// what its erasure should have met.
#[allow(clippy::too_many_lines)]
pub(super) async fn outputs_gone(
    b: &Battery,
    filled: &Filled,
    gone: &[&'static str],
    erased: &BTreeSet<String>,
    act: triplespace_db::stores::Act,
    tenant_tag: TenantTag,
    in_l1: InL1,
) -> Reached {
    let db = direct(&b.database).await;
    let queued = queued_since(&db, filled.since).await;
    let tenant = format!("tenant:{TENANT}");
    let mut problems = Vec::new();
    let mut unpurged: BTreeSet<&'static str> = BTreeSet::new();
    let tenant_wide = tenant_tag == TenantTag::Queued;
    assert_eq!(
        queued.contains(&tenant),
        tenant_wide,
        "whether the act queued the tenant's tag, which every public answer carries, against \
         the rule for such an act (queued: {queued:?})"
    );
    let names_no_subject = matches!(in_l1, InL1::Unreachable(_));
    let (mut purged_answers, mut lists, mut short_answers) = (0, 0, 0);
    let mut by_tenant: BTreeMap<String, usize> = BTreeMap::new();
    let withheld = filled.withheld.as_ref().map(|w| w.id);
    for s in filled.seen.iter().filter(|s| {
        s.held
            .iter()
            .any(|m| gone.contains(m) || Some(*m) == withheld)
    }) {
        let own: Vec<&String> = s.tags.iter().filter(|t| **t != tenant).collect();
        let kept = kept_seconds(s.cache_control.as_deref());
        // The tenant's own tag, where the act queued it, reaches every answer that carries
        // it (03 §10.4), as a subject's tag reaches that subject's. An answer about a
        // subject the act reached is not excused by it: its own tag is what it is purged by
        // where the tenant's is not queued.
        let reached_by_tenant = tenant_wide
            && s.tags.contains(&tenant)
            && (names_no_subject || own.iter().all(|t| !erased.contains(*t)));
        if own.is_empty() && reached_by_tenant {
            lists += 1;
        } else if own.is_empty() {
            // Where the tenant's tag is queued, a proxy may keep nothing it does not reach.
            let most = if tenant_wide { 0 } else { TENANT_WIDE_SECONDS };
            if kept.is_some_and(|secs| secs > most) {
                problems.push(format!(
                    "{} {} held {:?}, carries no tag that is queued ({:?}), and is kept {:?}",
                    s.key, s.uri, s.held, s.tags, s.cache_control
                ));
            }
            short_answers += 1;
        } else if own.iter().any(|t| queued.contains(*t)) {
            purged_answers += 1;
        } else if reached_by_tenant {
            *by_tenant.entry(s.key.clone()).or_default() += 1;
        } else if !tenant_wide
            && own.iter().all(|t| !erased.contains(*t))
            && UNPURGED_KNOWN.iter().any(|(k, tag, labels, _)| {
                *k == s.key
                    && own.iter().all(|t| t.starts_with(tag))
                    && s.held.iter().all(|m| labels.contains(m))
            })
        {
            eprintln!(
                "battery: known, no queued tag reaches {} (held {:?}, carried {:?})",
                s.uri, s.held, s.tags
            );
            unpurged.insert(
                *UNPURGED_KNOWN
                    .iter()
                    .find(|(k, _, _, _)| *k == s.key)
                    .map(|(k, _, _, _)| k)
                    .unwrap(),
            );
        } else {
            problems.push(format!(
                "{} {} held {:?} and carried {:?}, no subject's of which is queued",
                s.key, s.uri, s.held, s.tags
            ));
        }
    }
    assert!(
        problems.is_empty(),
        "answers the purge does not reach (queued: {queued:?}):\n{}",
        problems.join("\n")
    );
    eprintln!(
        "battery: {purged_answers} answers reached by a queued tag of a subject, \
         {} by the tenant's and {lists} about no one subject by it, {short_answers} about no \
         one subject by none; {} tags queued",
        by_tenant.values().sum::<usize>(),
        queued.len()
    );

    read_again(b, filled, gone, act, "when the act answers").await;

    drain(&b.database).await;
    if let Some(l1) = &b.l1 {
        super::l1::purge_l1(&b.app, l1).await;
        let suggestions_go = queued.contains(&format!("suggest:{TENANT}"));
        l1_held_to(l1, filled, gone, in_l1, suggestions_go).await;
    }
    let http = triplespace_api_action::purge_hook::client();
    while triplespace_api_action::purge_hook::pass(b.app.pool(), &http, &b.hook)
        .await
        .expect("the stub answers")
        > 0
    {}
    triplespace_api_action::blob_worker::drain(&b.app)
        .await
        .expect("the blob worker's pass");
    let queued = queued_since(&db, filled.since).await;
    let sent = purged(&b.recorded);
    let unsent: Vec<&String> = queued.difference(&sent).collect();
    assert!(
        unsent.is_empty(),
        "queued, and the hook was not sent them: {unsent:?}"
    );

    read_again(b, filled, gone, act, "after the queues were consumed").await;

    Reached {
        purged: purged_answers,
        by_tenant,
        known: unpurged,
        lists,
    }
}

/// Step 4's search of L1 (03 §9.11): the values L1 keeps are held to `in_l1` for the
/// markers of `gone`. It is made once L1's consumer has read what the act queued and
/// before the reads are sent again, since a read composes again what it is asked for and
/// keeps it: after a hiding that is the entry every reader shares, from which what a
/// reader may not see is taken on each read (03 §12.1), so it holds what was hidden by
/// design, and a search made after the reads would find it or not by their timing; and
/// a suggestion list's value repeats the text its reader asked for, which for some reads
/// is a marker. What a read composes after the act it composes from the stores, which
/// step 3 searched.
async fn l1_held_to(
    l1: &triplespace_cache::L1,
    filled: &Filled,
    gone: &[&'static str],
    in_l1: InL1,
    suggestions_go: bool,
) {
    let held = super::l1::held_in_l1(l1, gone).await;
    match in_l1 {
        InL1::Gone => assert!(
            held.is_empty(),
            "L1 still holds, after its purge (it held {:?} before): {held:#?}",
            filled.in_l1
        ),
        InL1::Unreachable(why) => {
            assert!(
                !suggestions_go || !held.contains_key("l1.sug"),
                "the suggestion lists' tag was queued, and L1 still holds: {held:#?}"
            );
            eprintln!(
                "battery: L1 keeps to its ceiling, under keys no read asks for ({why}): {held:#?}"
            );
        }
    }
}

/// One anonymous `GET`, conditional where `etag` is given: the status and the `ETag`.
pub(super) async fn conditional(
    router: &Router,
    uri: &str,
    etag: Option<&str>,
) -> (StatusCode, String) {
    let mut req = Request::builder().uri(uri).header(header::HOST, HOST);
    if let Some(e) = etag {
        req = req.header(header::IF_NONE_MATCH, e);
    }
    let mut req = req.body(Body::empty()).unwrap();
    req.extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([203, 0, 113, 9], 50000))));
    let response = router.clone().oneshot(req).await.unwrap();
    let etag = response
        .headers()
        .get(header::ETAG)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    (response.status(), etag)
}

/// Says so where the versions read at `read_at` were no longer held when an `ETag` was
/// asked about: the check then passes whatever the act did, and the test shows nothing.
fn still_held(read_at: std::time::Instant, act: &str) {
    if read_at.elapsed() >= triplespace_api_action::l0::VERSION_TTL {
        eprintln!(
            "battery: {act} answered {:?} after the versions were read, when they were \
             held no longer: the `ETag`'s check shows nothing here",
            read_at.elapsed()
        );
    }
}

/// 0126 §3; 03 §9.11 steps 1 to 4, the comment: the summaries of an item's change sets
/// and of a page's revisions, once erased, are in no column of any table, when the
/// erasure answers and after the worker has run; every answer that held one carried a tag
/// the erasure queued, and no read answers with one again; the content stays.
#[tokio::test(flavor = "multi_thread")]
async fn an_erased_comment_is_in_no_store() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let mut b = instance_for_battery("batterycomment").await;
    let p = plant(&mut b).await;
    let filled = fill(&mut b, &p, COMMENTS).await;
    let database = b.database.clone();
    let erased = tags_of(&database, &[&p.item], &[p.page]).await;
    seen_first(&database, COMMENTS).await;
    let at = b.alice.csrf().await;
    let parts = Some(json!(["comment"]));
    erase_at(
        &mut b.alice,
        &format!("/entity/{}", p.item),
        body(parts.clone(), &at),
    )
    .await;
    erase_at(&mut b.alice, &format!("/page/{}", p.page), body(parts, &at)).await;
    gone(&database, COMMENTS, "when the erasure answers").await;
    let reached = outputs_gone(
        &b,
        &filled,
        COMMENTS,
        &erased,
        Act::Erase,
        TenantTag::Queued,
        InL1::Gone,
    )
    .await;
    assert!(reached.purged > 0, "no answer with a summary carried a tag");
    assert!(
        reached.by_tenant.is_empty(),
        "a comment is no label: {:?}",
        reached.by_tenant
    );
    assert!(
        reached.lists > 0,
        "the lists of changes hold the summaries, and carry the tenant's tag alone"
    );
    gone(&database, COMMENTS, "after the worker ran").await;
    seen_first(&database, &[ITEM_LABEL, SEALED_BODY]).await;
}

/// 0126 §3; 03 §9.11 steps 1 to 4, the content and the text: the first change set of an
/// item and the first revision of a page, once their content and text are erased, leave
/// what only they said in no column of any table and in no answer; what the later ones
/// say stays. And the `ETag` a reader with no account was given for the item before is
/// current no longer when the erasure answers, though the process still holds the versions
/// it read before: the `ETag` hashes the tenant's L0 epoch, which the erasure moved
/// (03 §9.3, §12.2; 0126 A55). Nor is it once the five seconds the versions are held have
/// passed (0126 A43): what L0 files under a version's stamp is not asked for again, since
/// the erasure moved the generation.
#[tokio::test(flavor = "multi_thread")]
async fn an_erased_content_is_in_no_store() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let mut b = instance_for_battery("batterycontent").await;
    let p = plant(&mut b).await;
    let filled = fill(&mut b, &p, FIRSTS).await;
    let database = b.database.clone();
    let erased = tags_of(&database, &[&p.item], &[p.page]).await;
    seen_first(&database, FIRSTS).await;
    // The item's `ETag`, which answers `304` while nothing has changed. The process's
    // memory is made to read the item's versions afresh, so that the five seconds it
    // holds them for start here.
    let entity = format!("/w/api.php?action=wbgetentities&ids={}&format=json", p.item);
    b.app
        .l0()
        .forget_versions(TENANT, std::slice::from_ref(&p.item))
        .await;
    let read_at = std::time::Instant::now();
    let (status, etag) = conditional(&b.alice.router, &entity, None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!etag.is_empty(), "the item's answer has an `ETag`");
    let (status, _) = conditional(&b.alice.router, &entity, Some(&etag)).await;
    assert_eq!(
        status,
        StatusCode::NOT_MODIFIED,
        "the `ETag` is current before the erasure"
    );
    let at = b.alice.csrf().await;
    let record = record_of(&mut b.alice, p.item_first).await;
    erase_at(&mut b.alice, &record, body(Some(json!(["content"])), &at)).await;
    let erased_at = std::time::Instant::now();
    // 0126 A55: the process still holds the versions it read before the erasure, and the
    // `ETag` from before it is not current all the same.
    let (status, _) = conditional(&b.alice.router, &entity, Some(&etag)).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "the `ETag` from before the erasure answers `304` when the erasure answers"
    );
    still_held(read_at, "the content's erasure");
    let record = record_of(&mut b.alice, p.page_first).await;
    erase_at(&mut b.alice, &record, body(Some(json!(["text"])), &at)).await;
    gone(&database, FIRSTS, "when the erasure answers").await;
    let reached = outputs_gone(
        &b,
        &filled,
        FIRSTS,
        &erased,
        Act::Erase,
        TenantTag::Queued,
        InL1::Gone,
    )
    .await;
    assert!(
        reached.purged > 0,
        "no answer with a first text carried a tag"
    );
    assert!(
        reached.by_tenant.is_empty(),
        "a first label is no current one: {:?}",
        reached.by_tenant
    );
    gone(&database, FIRSTS, "after the worker ran").await;
    seen_first(&database, &[ITEM_LABEL, SEALED_BODY]).await;
    let held = triplespace_api_action::l0::VERSION_TTL + std::time::Duration::from_millis(300);
    if let Some(left) = held.checked_sub(erased_at.elapsed()) {
        tokio::time::sleep(left).await;
    }
    let (status, after) = conditional(&b.alice.router, &entity, Some(&etag)).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "the `ETag` from before the erasure is not current after it"
    );
    assert_ne!(after, etag);
}

const STREAM_FIRST: &str = "Streamfirst9131";
const STREAM_LATER: &str = "Streamlater9132";

/// 0032 §5 (A23); 02 §6.3; 0126 §3: the update stream. An item's first label reaches the
/// stream in one delta and leaves it in the next, so two stored rows hold it; once the
/// change set that said it is erased, no row of the stream does, when the erasure
/// answers, and the stream holds a delta of patterns for the item and then its whole
/// public form again.
#[tokio::test(flavor = "multi_thread")]
async fn an_erased_content_is_in_no_row_of_the_update_stream() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("batterystream").await;
    grant(&app, "Alice", "suppress").await;
    let db = direct(&database).await;
    super::marker::updates_on(&mut alice, &db).await;
    drain(&database).await;
    let at = alice.csrf().await;
    let t = enc(&at);
    let label = |value: &str| {
        enc(&json!({"labels": {"en": {"language": "en", "value": value}}}).to_string())
    };
    let made = alice
        .api_post(&format!(
            "action=wbeditentity&new=item&data={}&token={t}",
            label(STREAM_FIRST)
        ))
        .await;
    let item = ok(&made)["entity"]["id"].as_str().unwrap().to_string();
    let first = made["entity"]["lastrevid"].as_u64().unwrap();
    drain(&database).await;
    let edited = alice
        .api_post(&format!(
            "action=wbeditentity&id={item}&data={}&token={t}",
            label(STREAM_LATER)
        ))
        .await;
    ok(&edited);
    drain(&database).await;
    let stream = |marker: &'static str| {
        let database = database.clone();
        async move {
            held(&database, &[marker])
                .await
                .into_keys()
                .filter(|column| column.starts_with("view.rdf_"))
                .collect::<Vec<_>>()
        }
    };
    let before = stream(STREAM_FIRST).await;
    assert!(
        before.iter().any(|c| c.starts_with("view.rdf_delta.")),
        "the stream stored the first label: {before:?}"
    );
    let record = record_of(&mut alice, first).await;
    erase_at(&mut alice, &record, body(Some(json!(["content"])), &at)).await;
    gone(&database, &[STREAM_FIRST], "when the erasure answers").await;
    // 01 §5.2: the stream's tables are queued for the erasure worker's VACUUM, though
    // their rows went after the re-derivation queued its own.
    let queued: i64 = db
        .query_one(
            "SELECT count(*) FROM ops.erase_vacuum
              WHERE relation IN ('view.rdf_delta', 'view.rdf_shown')",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(queued, 2, "the stream's tables are vacuumed");
    // Every delta stored for the item before the erasure holds patterns and no triple,
    // and the erasure's own is of patterns alone.
    let rows = db
        .query(
            "SELECT length(deleted), length(inserted), coalesce(length(retracted), 0) FROM view.rdf_delta
              WHERE entity_id = $1 AND graph = 'resolved' ORDER BY seq",
            &[&item],
        )
        .await
        .unwrap();
    assert!(rows.len() >= 3, "two edits and the erasure: {}", rows.len());
    for r in &rows {
        let (deleted, inserted, retracted): (i32, i32, i32) = (r.get(0), r.get(1), r.get(2));
        assert_eq!(
            (deleted, inserted),
            (0, 0),
            "no triple is left in a stored delta"
        );
        assert!(retracted > 0, "each holds patterns");
    }
    assert!(
        stream(STREAM_LATER).await.is_empty(),
        "the item is out of the stream until the consumer shows it again"
    );
    // The consumer then inserts what is left of the item, whole.
    drain(&database).await;
    gone(&database, &[STREAM_FIRST], "after the worker ran").await;
    let after = stream(STREAM_LATER).await;
    assert!(
        after.iter().any(|c| c.starts_with("view.rdf_delta."))
            && after.iter().any(|c| c.starts_with("view.rdf_shown.")),
        "the stream shows the item as it is now: {after:?}"
    );
}

/// 0127 A7; 03 §10.5: hiding a post queues the tag of the talk page that lists its
/// thread, whose history and listing draw the post, beside the thread's own.
#[tokio::test(flavor = "multi_thread")]
async fn hiding_a_post_purges_the_talk_page_that_lists_it() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("batteryposthide").await;
    grant(&app, "Alice", "suppress").await;
    let db = direct(&database).await;
    let at = alice.csrf().await;
    let t = enc(&at);
    let e = alice
        .api_post(&format!(
            "action=edit&title=Project:Porch&text=Open.&token={t}"
        ))
        .await;
    let porch = ok(&e)["edit"]["pageid"].as_u64().expect("a page");
    let r = alice
        .rest(
            "POST",
            "/thread",
            Some(
                json!({"target": {"kind": "page", "id": porch}, "subject": "A subject",
                "text": "A post.", "token": at}),
            ),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let thread = r.body["thread"].as_u64().unwrap();
    let post = r.body["revid"].as_u64().unwrap();
    let before: i64 = db
        .query_one("SELECT coalesce(max(id), 0) FROM ops.purge", &[])
        .await
        .unwrap()
        .get(0);
    let hidden = alice
        .api_post(&format!(
            "action=revisiondelete&type=revision&ids={post}&hide=content&reason=test&token={t}"
        ))
        .await;
    ok(&hidden);
    let queued: Vec<String> = db
        .query(
            "SELECT tag FROM ops.purge WHERE tenant = $1 AND id > $2",
            &[&TENANT, &before],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert!(queued.contains(&format!("page:{thread}")), "{queued:?}");
    let talk: i64 = db
        .query_one(
            "SELECT talk_page_id FROM view.talk_page_thread WHERE tenant = $1 AND thread_id = $2",
            &[&TENANT, &i64::try_from(thread).unwrap()],
        )
        .await
        .unwrap()
        .get(0);
    assert!(
        queued.contains(&format!("page:{talk}")),
        "the talk page that lists the thread: {queued:?}"
    );
}

/// 02 §6.3; 0032 A24: a wiki made private keeps what its stream stored while it was
/// public, and an erasure takes an entity out of that as it does on a public wiki.
#[tokio::test(flavor = "multi_thread")]
async fn an_erasure_reaches_the_stream_of_a_wiki_made_private() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("batteryprivate").await;
    grant(&app, "Alice", "suppress").await;
    grant(&app, "Alice", "board").await;
    let db = direct(&database).await;
    super::marker::updates_on(&mut alice, &db).await;
    drain(&database).await;
    let at = alice.csrf().await;
    let t = enc(&at);
    let label = |value: &str| {
        enc(&json!({"labels": {"en": {"language": "en", "value": value}}}).to_string())
    };
    let made = alice
        .api_post(&format!(
            "action=wbeditentity&new=item&data={}&token={t}",
            label(STREAM_FIRST)
        ))
        .await;
    let item = ok(&made)["entity"]["id"].as_str().unwrap().to_string();
    let first = made["entity"]["lastrevid"].as_u64().unwrap();
    drain(&database).await;
    let edited = alice
        .api_post(&format!(
            "action=wbeditentity&id={item}&data={}&token={t}",
            label(STREAM_LATER)
        ))
        .await;
    ok(&edited);
    drain(&database).await;
    let in_stream = |marker: &'static str| {
        let database = database.clone();
        async move {
            held(&database, &[marker])
                .await
                .into_keys()
                .any(|column| column.starts_with("view.rdf_"))
        }
    };
    assert!(in_stream(STREAM_FIRST).await, "stored while public");
    let record = record_of(&mut alice, first).await;
    common::write_acl(
        &db,
        TENANT,
        &format!("acl:tenant:{TENANT}"),
        "board",
        "confidential",
        None,
    )
    .await;
    erase_at(&mut alice, &record, body(Some(json!(["content"])), &at)).await;
    assert!(
        !in_stream(STREAM_FIRST).await,
        "the erased label is out of the private wiki's stream"
    );
}

/// The reason of a block, which is the comment of its record: a moderation event's comment
/// is the one part an erasure takes of it (03 §9.10; 0126 A29).
const BLOCK_REASON: &str = "blockreason9171";

/// How many notifications about `thread` the inboxes hold. A row of `private.inbox` is a
/// position and IDs and no text (`private-tables.toml`), so no marker finds it: it is
/// looked for by the thread it is about.
async fn inbox_rows_about(database: &str, thread: u64) -> i64 {
    direct(database)
        .await
        .query_one(
            "SELECT count(*) FROM private.inbox WHERE reason = 'reply' AND target_id = $1",
            &[&thread.to_string()],
        )
        .await
        .expect("the inboxes")
        .get(0)
}

/// 0126 §3; 03 §9.11 steps 1 to 4, a subject: two items, a page, its subpage and a thread
/// erased whole leave no text of theirs in any column of any table, in no answer and,
/// where a test Valkey is given, in no value of L1. With them go the comment of a
/// moderation event, a block's reason, from its record, its rows and the public log; and
/// the notification that a reply in the thread put in an inbox, which holds the thread's
/// ID and the reply's position and is deleted with the record it is about (16 §5.2).
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn an_erased_subject_is_in_no_store() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let mut b = instance_for_battery("batterysubject").await;
    let p = plant(&mut b).await;
    // A moderation event with a comment: a block, whose reason everyone reads in the log.
    let _blocked = account(&b.alice.router, "Blockee", "blockee-secret-1234").await;
    let at = b.alice.csrf().await;
    let r = b
        .alice
        .api_post(&format!(
            "action=block&user=Blockee&reason={BLOCK_REASON}&token={}",
            enc(&at)
        ))
        .await;
    ok(&r);
    let subject: Vec<&'static str> = ALL.iter().copied().chain([BLOCK_REASON]).collect();
    // The item's statement is projected onto the item it is part of, which names it by ID
    // alone, and that one's cluster holds the same body (0126 A13, A23, A50).
    let shown_by = [p.whole.as_str(), marker::LOADED_OPEN];
    let filled = fill_withholding(&mut b, &p, &subject, &p.item, &shown_by).await;
    let (database, app) = (b.database.clone(), b.app.clone());
    let erased = tags_of(
        &database,
        &[&p.item, &p.linked, &p.whole, marker::LOADED_OPEN],
        &[p.page, p.sub, p.thread],
    )
    .await;
    // The colleague's reply mentioned the thread's author, whose inbox the notifier, run
    // as a server runs it, gives a row about the thread.
    app.catch_up_async().await.expect("addressing");
    assert_eq!(
        inbox_rows_about(&database, p.thread).await,
        1,
        "the reply reached its reader's inbox before the erasure"
    );
    // Which outputs the reads of this test exercise, against the list of those whose
    // reads hold no marker, both ways.
    let reached: BTreeSet<&str> = REACHED.iter().map(|(name, _, _)| *name).collect();
    let quiet: BTreeSet<&str> = REACHED_HOLDS_NONE.iter().map(|(name, _)| *name).collect();
    assert_eq!(
        filled.exercised,
        reached.difference(&quiet).copied().collect(),
        "the outputs a read of which held a marker before the erasure, against those \
         reached less those listed as holding none"
    );
    let alice = &mut b.alice;
    seen_first(&database, &subject).await;
    assert!(
        !report_entries(&database).await.is_empty(),
        "the reports are built, so the erasure has entries to take"
    );
    let at = alice.csrf().await;
    erase_at(alice, &format!("/entity/{}", p.item), body(None, &at)).await;
    erase_at(alice, &format!("/entity/{}", p.linked), body(None, &at)).await;
    erase_at(alice, &format!("/page/{}", p.page), body(None, &at)).await;
    erase_at(alice, &format!("/page/{}", p.sub), body(None, &at)).await;
    let whole = Some(json!(["attestation", "content", "comment", "text"]));
    erase_at(alice, &format!("/page/{}", p.thread), body(whole, &at)).await;
    // The block's record: with no part named, its comment is what goes, and the account
    // stays blocked (03 §9.10).
    let block = direct(&database)
        .await
        .query_one(
            "SELECT partition, \"offset\" FROM view.activity
              WHERE tenant = $1 AND log_type = 'block' AND comment = $2",
            &[&TENANT, &BLOCK_REASON],
        )
        .await
        .expect("the block's row, with its reason");
    let (partition, offset): (i64, i64) = (block.get(0), block.get(1));
    let record = format!(
        "/record/{}/{offset}",
        u64::from_ne_bytes(partition.to_ne_bytes())
    );
    let r = alice
        .rest("POST", &format!("{record}/erase"), Some(body(None, &at)))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["erased"]["parts"], json!(["comment"]), "{}", r.body);
    let blocked = alice
        .api("action=query&list=blocks&bkusers=Blockee&bkprop=user")
        .await;
    assert_eq!(
        blocked["query"]["blocks"].as_array().map(Vec::len),
        Some(1),
        "the account is still blocked: {blocked}"
    );
    gone(&database, &subject, "when the erasure answers").await;
    // 16 §5.2: the notification about the erased reply is deleted, as the notifier
    // reads the erasure.
    app.catch_up_async().await.expect("addressing");
    assert_eq!(
        inbox_rows_about(&database, p.thread).await,
        0,
        "an inbox still holds a row about the erased thread"
    );
    // 0126 A13: and the item it was part of no longer says it has the part.
    assert_eq!(projected_onto(&database, &p.whole, &p.item).await, 0);
    // 0126 A7: the erasure recomputed the reports itself, to what a build derives.
    let kept = report_entries(&database).await;
    triplespace_projections::reports::rebuild(app.pool(), TENANT)
        .await
        .expect("the reports' build");
    assert_eq!(
        report_entries(&database).await,
        kept,
        "a build of the reports derives what the erasure left"
    );
    // 0126 A54: this erasure takes the item's current label, which the RDF of the item
    // whose statement names it and the render of the page that links to it hold too. They
    // carry the tag of no erased subject, and the tenant's is what purges them.
    let reached = outputs_gone(
        &b,
        &filled,
        &subject,
        &erased,
        Act::Erase,
        TenantTag::Queued,
        InL1::Gone,
    )
    .await;
    assert!(reached.purged > 0, "no answer with a text carried a tag");
    for reader in ["GET /wiki/Special:EntityData/{file}", "action=parse"] {
        assert!(
            filled.seen.iter().any(|s| s.key == reader
                && s.held.contains(&ITEM_LABEL)
                && s.tags.iter().all(|t| !erased.contains(t))),
            "no answer of {reader} about another subject held the item's label"
        );
    }
    let by_tenant: BTreeSet<&str> = reached.by_tenant.keys().map(String::as_str).collect();
    assert_eq!(
        by_tenant,
        BTreeSet::from(["GET /wiki/Special:EntityData/{file}", "action=parse"]),
        "the answers about another subject that the tenant's tag alone reached"
    );
    assert!(reached.lists > 0, "no list or feed held a marker");
    gone(&database, &subject, "after the worker ran").await;
}

/// 0127 §2 (A13); 03 §10.5: what reaches an entity reaches the page it is filed under. An
/// answer about that page, as a comparison of two of its revisions is, shows the entity's
/// change sets and carries the page's tag and not the entity's; so hiding a part of one of
/// the entity's change sets queues the page's tag beside the entity's, erasing one does,
/// and so does a restriction written on the entity itself. The battery's first run of step 4 found the comparison left with no queued tag
/// (0126 A44).
#[tokio::test(flavor = "multi_thread")]
async fn what_reaches_an_entity_purges_the_page_it_is_filed_under() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("batteryfiled").await;
    grant(&app, "Alice", "suppress").await;
    let db = direct(&database).await;
    let at = alice.csrf().await;
    let t = enc(&at);
    let label = |value: &str| {
        enc(&json!({"labels": {"en": {"language": "en", "value": value}}}).to_string())
    };
    let made = alice
        .api_post(&format!(
            "action=wbeditentity&new=item&data={}&summary=first&token={t}",
            label("One")
        ))
        .await;
    let item = ok(&made)["entity"]["id"].as_str().unwrap().to_string();
    let first = made["entity"]["lastrevid"].as_u64().unwrap();
    let edited = alice
        .api_post(&format!(
            "action=wbeditentity&id={item}&data={}&summary=second&token={t}",
            label("Two")
        ))
        .await;
    let second = ok(&edited)["entity"]["lastrevid"].as_u64().unwrap();
    drain(&database).await;
    let page: i64 = db
        .query_one(
            "SELECT page_id FROM view.entity WHERE tenant = $1 AND id = $2",
            &[&TENANT, &item],
        )
        .await
        .unwrap()
        .get(0);
    let (page_tag, entity_tag) = (format!("page:{page}"), format!("entity:{item}"));
    // The answer this is for: a comparison of the item's two revisions, read with no
    // credential, is about the page and carries its tag.
    let got = marker::ask(
        &alice.router,
        None,
        "GET",
        &format!("/w/api.php?action=compare&fromrev={first}&torev={second}&format=json"),
        None,
    )
    .await;
    assert_eq!(got.status, 200);
    let carried = marker::tags(&got);
    assert!(carried.contains(&page_tag), "{carried:?}");

    let before = purge_mark(&db).await;
    let hidden = alice
        .api_post(&format!(
            "action=revisiondelete&type=revision&ids={first}&hide=comment&reason=test&token={t}"
        ))
        .await;
    ok(&hidden);
    let queued = queued_since(&db, before).await;
    for tag in [&page_tag, &entity_tag] {
        assert!(queued.contains(tag), "hiding: {tag} is not in {queued:?}");
    }

    let before = purge_mark(&db).await;
    let record = record_of(&mut alice, first).await;
    erase_at(&mut alice, &record, body(Some(json!(["content"])), &at)).await;
    let queued = queued_since(&db, before).await;
    for tag in [&page_tag, &entity_tag] {
        assert!(queued.contains(tag), "erasing: {tag} is not in {queued:?}");
    }

    // A restriction written on the entity itself reaches its page's answers as well.
    grant(&app, "Alice", "board").await;
    let before = purge_mark(&db).await;
    marker::hide(
        &mut alice,
        &db,
        &marker::Hiding::Entity { id: item.clone() },
    )
    .await;
    let queued = queued_since(&db, before).await;
    for tag in [&page_tag, &entity_tag] {
        assert!(
            queued.contains(tag),
            "restricting: {tag} is not in {queued:?}"
        );
    }
}

/// 0126 §3 (03 §9.11 step 4, what a process keeps in memory); 03 §9.3, §12.2; 0126 A55:
/// the `ETag` a reader with no account was given for an item is current in no process once
/// an erasure or a hiding of something of the item's answers, though each process still
/// holds the item's versions from before. Two servers over one database stand for two
/// processes: the one that applies each act, and another. Neither listens for notices, so
/// that nothing but the tenant's L0 epoch tells them (0014 A39, A52). The hidings are a part
/// of a record, a restriction on an entity and one on a namespace; what another entity's
/// `ETag` does is not held.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn an_etag_from_before_an_erasure_or_a_hiding_is_current_in_no_process() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("batteryetag").await;
    grant(&app, "Alice", "suppress").await;
    grant(&app, "Alice", "board").await;
    let at = alice.csrf().await;
    let t = enc(&at);
    let label = |value: &str| {
        enc(&json!({"labels": {"en": {"language": "en", "value": value}}}).to_string())
    };
    let other_item = item(&mut alice, "Another", &t).await;
    let mut revisions = Vec::new();
    let made = alice
        .api_post(&format!(
            "action=wbeditentity&new=item&data={}&token={t}",
            label("One")
        ))
        .await;
    let first = ok(&made)["entity"]["id"].as_str().unwrap().to_string();
    revisions.push(made["entity"]["lastrevid"].as_u64().unwrap());
    for value in ["Two", "Three"] {
        let edited = alice
            .api_post(&format!(
                "action=wbeditentity&id={first}&data={}&token={t}",
                label(value)
            ))
            .await;
        revisions.push(ok(&edited)["entity"]["lastrevid"].as_u64().unwrap());
    }
    drain(&database).await;
    let other = unlimited(
        &database,
        triplespace_cli::common::farm_at(&database).await.unwrap(),
    );
    assert!(
        !app.l0().live() && !other.l0().live(),
        "neither server listens for notices"
    );
    let servers = [
        ("the server that applied it", app, alice.router.clone()),
        (
            "another server",
            other.clone(),
            router_with(other, triplespace_api_rest::routes()),
        ),
    ];
    let uri = |id: &str| format!("/w/api.php?action=wbgetentities&ids={id}&format=json");
    let erased = record_of(&mut alice, revisions[0]).await;
    for act in [
        "an erasure",
        "a part's hiding",
        "an entity's",
        "a namespace's",
    ] {
        let id = if act == "an entity's" {
            &other_item
        } else {
            &first
        };
        // Each server reads the versions afresh and answers `304` while nothing changes.
        let mut etags = Vec::new();
        let read_at = std::time::Instant::now();
        for (which, app, router) in &servers {
            app.l0()
                .forget_versions(TENANT, std::slice::from_ref(id))
                .await;
            let (status, etag) = conditional(router, &uri(id), None).await;
            assert_eq!(status, StatusCode::OK, "{act}, {which}");
            assert!(!etag.is_empty(), "{act}, {which}");
            let (status, _) = conditional(router, &uri(id), Some(&etag)).await;
            assert_eq!(status, StatusCode::NOT_MODIFIED, "before {act}, {which}");
            etags.push(etag);
        }
        match act {
            "an erasure" => {
                erase_at(&mut alice, &erased, body(Some(json!(["content"])), &at)).await;
            }
            "a part's hiding" => {
                let hidden = alice
                    .api_post(&format!(
                        "action=revisiondelete&type=revision&ids={}&hide=content%7Ccomment\
                         &reason=test&token={t}",
                        revisions[1]
                    ))
                    .await;
                ok(&hidden);
            }
            "an entity's" => {
                let r = alice
                    .rest(
                        "PUT",
                        &format!("/acl/entity/{id}"),
                        Some(json!({"restrictions": {"read": {"group": "board"}}, "token": at})),
                    )
                    .await;
                assert_eq!(r.status, StatusCode::OK, "{}", r.body);
            }
            _ => {
                let r = alice
                    .rest(
                        "PUT",
                        "/acl/namespace/120",
                        Some(json!({"restrictions": {"read": {"group": "board"}}, "token": at})),
                    )
                    .await;
                assert_eq!(r.status, StatusCode::OK, "{}", r.body);
            }
        }
        for ((which, _, router), etag) in servers.iter().zip(&etags) {
            let (status, now) = conditional(router, &uri(id), Some(etag)).await;
            assert_eq!(
                status,
                StatusCode::OK,
                "the `ETag` from before {act} still answers `304` in {which}"
            );
            assert_ne!(&now, etag);
        }
        still_held(read_at, act);
    }
}

const SITE_NAME: &str = "Sitename9141";

/// 0126 §3 (03 §9.11 step 4, what a process keeps in memory); 03 §12.2; 0126 A43: a
/// server that listens for notices keeps the tenant's table of names in its memory (L0)
/// until it hears that the tenant's registry changed. Erasing the content of a config
/// record says so on the channel in the erasure's unit of work, as writing one does: the
/// listening server hears it, and no read answers with what the record said. The record
/// here is a setting's, the wiki's name, which the tenant wrote and may erase; a source's
/// declaration is an act of the instance, whose content the route refuses (01 §5.1).
///
/// The search of the stores finds the name nowhere: the `settings/change` event that the
/// same save wrote to the `log` partition loses its content with the record, and the
/// public log shows a change with no value (0126 A59; the events themselves are
/// `an_erased_setting_is_in_no_event_of_the_log`'s).
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn an_erased_setting_is_heard_by_a_listening_server() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("batteryregistry").await;
    grant(&app, "Alice", "suppress").await;
    let l0 = app.l0().clone();
    tokio::spawn(triplespace_api_action::l0::listen(
        l0.clone(),
        database.clone(),
    ));
    for _ in 0..100 {
        if l0.live() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(l0.live(), "the L0 listener connects");
    let at = alice.csrf().await;
    for name in ["A plain name", SITE_NAME] {
        let base = alice.rest("GET", "/settings", None).await.body["base"].clone();
        let r = alice
            .rest(
                "PATCH",
                "/settings",
                Some(json!({"set": {"site.name": name}, "base": base, "token": at})),
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    }
    let db = direct(&database).await;
    // The notices of the two settings have been heard, and the server's memory holds the
    // table a read then built.
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let mut held = false;
    for _ in 0..100 {
        app.registry_for(&db, TENANT).await.unwrap();
        if l0.registry(TENANT).await.is_some() {
            held = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(held, "L0 holds the tenant's table of names");
    let siteinfo = "/w/api.php?action=query&meta=siteinfo&format=json";
    let got = marker::ask(&alice.router, None, "GET", siteinfo, None).await;
    assert!(
        got.text.contains(&SITE_NAME.to_lowercase()),
        "the wiki's name is served: {}",
        got.text
    );
    seen_first_in_log(&database, SITE_NAME).await;
    let heard = l0.registry_mark();

    let row = db
        .query_one(
            "SELECT p.partition, r.\"offset\" FROM view.registry r
               JOIN log.partition p ON p.tenant = r.tenant AND p.name = 'config'
              WHERE r.tenant = $1 AND r.kind = 'site' AND r.config::text LIKE '%' || $2 || '%'",
            &[&TENANT, &SITE_NAME],
        )
        .await
        .expect("the entry that holds the name");
    let (partition, offset): (i64, i64) = (row.get(0), row.get(1));
    erase_at(
        &mut alice,
        &format!(
            "/record/{}/{offset}",
            u64::from_ne_bytes(partition.to_ne_bytes())
        ),
        body(Some(json!(["content"])), &at),
    )
    .await;
    // The config record itself holds the name no longer.
    let left: i64 = db
        .query_one(
            "SELECT count(*) FROM log.record
              WHERE partition = $1 AND encode(body, 'escape') LIKE '%' || $2 || '%'",
            &[&partition, &SITE_NAME],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(left, 0, "the `config` partition still holds the name");
    gone(&database, &[SITE_NAME], "when the erasure answers").await;
    // The notice is delivered when the erasure commits, a few milliseconds before or
    // after its answer.
    let mut moved = false;
    for _ in 0..100 {
        if l0.registry_mark() != heard {
            moved = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(moved, "the listening server heard nothing of the erasure");
    let got = marker::ask(&alice.router, None, "GET", siteinfo, None).await;
    assert_eq!(got.status, 200);
    assert!(
        !got.text.contains(&SITE_NAME.to_lowercase()) && got.text.contains("a plain name"),
        "the wiki's name is the one from before the erased record: {}",
        got.text
    );
    // Nor does the public log's event of the change hold it (0126 A59).
    let events =
        "/w/api.php?action=query&list=logevents&letype=settings&leprop=type%7Cdetails&format=json";
    let got = marker::ask(&alice.router, None, "GET", events, None).await;
    assert_eq!(got.status, 200);
    assert!(
        !got.text.contains(&SITE_NAME.to_lowercase()) && got.text.contains("actionhidden"),
        "the erased name in the log's events: {}",
        got.text
    );
}

/// Fails unless `marker` is in some column of `log`: the search would see it left behind.
async fn seen_first_in_log(database: &str, marker: &str) {
    let found = held(database, &[marker]).await;
    assert!(
        found.keys().any(|column| column.starts_with("log.")),
        "`{marker}` is in no column of `log` before the erasure: {found:#?}"
    );
}

/// The markers a test erases that no read answers a reader with no credential with, and
/// why. Checked both ways: one that a read does answer with fails the test ([`fill`]).
const NOT_SERVED: &[(&str, &str)] = &[
    (
        JOB_REJECTED,
        "a job's rejected lines go to its own actor and to holders of `ts-viewrejects` \
         (0118 A5; 09 §9.5); the job test reads them as the job's submitter",
    ),
    (
        JOB_SUMMARY,
        "a job's reason goes to the same readers, and the feed's row of a job's event holds \
         its counts and no comment (0118 A5, A32, A35)",
    ),
];

/// The markers of [`ALL`] and [`FILE`] that are served, but in no answer that carries a
/// tag of the subject whose text they are, and why: a purge of the subject's tags would
/// leave every cached answer that holds them. Checked both ways.
const NOT_TAGGED: &[(&str, &str)] = &[(
    ITEM_SAME,
    "the source's ID an item was minted as the same thing as: only the lists of changes \
     hold it (the activity, the recent changes, an account's contributions), in the line of \
     the change set that said it, and an answer about no one subject carries the tenant's \
     tag alone (03 §10.5)",
)];

/// The `Cache-Tag`s that name the subject `marker` is a text of: an answer that holds the
/// marker and carries one of them is purged with its subject. The tenant's own tag, which
/// every public answer carries, is none of them.
fn subject_tags(p: &Planted, marker: &str) -> Vec<String> {
    let f = &p.fixtures;
    let item = || {
        vec![
            format!("entity:{}", p.item),
            format!("page:{}", f.entity_page),
        ]
    };
    let page = |id: u64| vec![format!("page:{id}")];
    match marker {
        ITEM_FIRST_LABEL | ITEM_FIRST_DESC | ITEM_LABEL | ITEM_DESCRIPTION | ITEM_ALIAS
        | ITEM_VALUE | ITEM_EXTERNAL | ITEM_SUMMARY => item(),
        ITEM_SAME => vec![format!("entity:{}", p.linked)],
        SEALED_TITLE | FIRST_BODY | FIRST_LINK | FIRST_CATEGORY | SEALED_BODY | SEALED_WORD
        | SEALED_SECOND | SEALED_WANTED | SEALED_CATEGORY | SEALED_SUMMARY => page(p.page),
        SUB_TITLE | SUB_BODY => page(p.sub),
        THREAD_SUBJECT | THREAD_TEXT | THREAD_LINK | REPLY_TEXT => page(p.thread),
        FILE_TITLE | FILE_COMMENT | FILE_TEXT => vec![
            format!("page:{}", f.file_page),
            format!("file:{TENANT}:{}", f.file_page),
        ],
        other => panic!("`{other}` is the text of no subject this test knows"),
    }
}

/// 0126 §3; 03 §9.11 step 1, the reads alone: with the fixtures planted open, the marker
/// test's generator, sent once with no credential, is answered with every marker an
/// erasure will take, each in some answer that carries a `Cache-Tag` of the subject the
/// marker is a text of. An entity's tag is on the answer letter for letter as the purge
/// queue holds it and as the stub purge hook is then sent it. Where L1 is on, it holds
/// markers after the reads. So the reads after an erasure, the purge and the search of L1
/// would each see a marker that was left behind.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn the_open_fixtures_are_served_and_their_answers_tagged() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let mut b = instance_for_battery("batteryserved").await;
    let p = plant(&mut b).await;
    let modules = marker::modules(&mut b.alice).await;
    let probes = marker::reads(&p.fixtures, &modules);
    let markers: Vec<&'static str> = ALL.iter().chain(FILE).copied().collect();
    let marks = marker::Marks {
        tokens: markers.clone(),
        ids: Vec::new(),
    };
    let seen = marker::read_open(&b.alice.router, &probes, &marks).await;
    assert_eq!(seen.len(), probes.len());
    eprintln!(
        "battery: {} reads, {} of them answered with a marker",
        seen.len(),
        seen.iter().filter(|s| !s.held.is_empty()).count()
    );

    let served: BTreeSet<&str> = seen.iter().flat_map(|s| s.held.iter().copied()).collect();
    let mut problems = Vec::new();
    for m in &markers {
        let listed = NOT_SERVED.iter().any(|(k, _)| k == m);
        match (served.contains(m), listed) {
            (false, false) => problems.push(format!(
                "`{m}` is in no answer, so no read would show it left behind"
            )),
            (true, true) => problems.push(format!("`{m}` is served: take it off NOT_SERVED")),
            _ => {}
        }
        if !served.contains(m) {
            continue;
        }
        // A marker that is served is in some answer that a purge of its subject reaches:
        // one that carries a tag of the subject's, whole and in its own case. The
        // tenant's tag, which every public answer carries, says nothing of that.
        let subject = subject_tags(&p, m);
        let on: Vec<&marker::Seen> = seen.iter().filter(|s| s.held.contains(m)).collect();
        let tagged = on
            .iter()
            .any(|s| s.tags.iter().any(|t| subject.contains(t)));
        let listed = NOT_TAGGED.iter().any(|(k, _)| k == m);
        match (tagged, listed) {
            (false, false) => problems.push(format!(
                "`{m}` is in no answer that carries one of {subject:?}: {:#?}",
                on.iter()
                    .map(|s| format!("{} {} {:?}", s.key, s.uri, s.tags))
                    .collect::<Vec<_>>()
            )),
            (true, true) => problems.push(format!(
                "`{m}` is in an answer that carries its subject's tag: take it off NOT_TAGGED"
            )),
            _ => {}
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));

    // The item's tag as an answer that held its label carried it, and the page's.
    let item_tag = format!("entity:{}", p.item);
    let page_tag = format!("page:{}", p.page);
    for (marker, tag) in [(ITEM_LABEL, &item_tag), (SEALED_BODY, &page_tag)] {
        assert!(
            seen.iter()
                .any(|s| s.held.contains(marker) && s.tags.contains(tag)),
            "no answer that held `{marker}` carries {tag}"
        );
    }

    // L1 holds what the reads composed.
    if let Some(l1) = &b.l1 {
        let held = super::l1::held_in_l1(l1, &markers).await;
        assert!(
            held.values().any(|ms| ms.contains(ITEM_LABEL)),
            "L1 holds the item the reads composed: {held:#?}"
        );
    } else {
        eprintln!("TRIPLESPACE_TEST_VALKEY_URL is not set; skipping the L1 half");
    }

    // What is queued after the reads, and what the stub hook is then sent: the item's
    // tag, for a restriction of it, letter for letter as the answer carried it, and the
    // page's, for a purge of it.
    grant(&b.app, "Alice", "board").await;
    let db = direct(&b.database).await;
    let before: i64 = db
        .query_one("SELECT coalesce(max(id), 0) FROM ops.purge", &[])
        .await
        .unwrap()
        .get(0);
    marker::hide(
        &mut b.alice,
        &db,
        &marker::Hiding::Entity { id: p.item.clone() },
    )
    .await;
    let at = b.alice.csrf().await;
    let r = b
        .alice
        .api_post(&format!(
            "action=purge&pageids={}&token={}",
            p.page,
            enc(&at)
        ))
        .await;
    assert_eq!(ok(&r)["purge"][0]["purged"], true, "{r}");
    let queued: BTreeSet<String> = db
        .query(
            "SELECT tag FROM ops.purge WHERE tenant = $1 AND id > $2",
            &[&TENANT, &before],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    for tag in [&item_tag, &page_tag] {
        assert!(
            queued.contains(tag),
            "{tag} is not queued as an answer carries it: {queued:?}"
        );
    }
    let sent = triplespace_api_action::purge_hook::pass(
        b.app.pool(),
        &triplespace_api_action::purge_hook::client(),
        &b.hook,
    )
    .await
    .expect("the stub answers");
    assert!(sent >= 1, "{sent}");
    let sent = purged(&b.recorded);
    for tag in &queued {
        assert!(
            sent.contains(tag),
            "{tag} was queued and the hook was not sent it: {sent:?}"
        );
    }
}

const JOB_TITLE: &str = "Jobtitle9151";
const JOB_TEXT: &str = "jobtext9152";
const JOB_COMMENT: &str = "jobcomment9153";
const JOB_AUTHOR: &str = "Jobauthor9154";
const JOB_REJECTED: &str = "Jobrejected9155";
const JOB_SUMMARY: &str = "jobsummary9156";

/// What the import job's file holds of markers: the title, the text and the summary of a
/// page's revision and the name of the account that made it upstream, the title of a page
/// the job cannot read, which its rejected lines quote, and the reason its submitter gave.
const JOB: &[&str] = &[
    JOB_TITLE,
    JOB_TEXT,
    JOB_COMMENT,
    JOB_AUTHOR,
    JOB_REJECTED,
    JOB_SUMMARY,
];

/// 0126 §3; 03 §9.11 steps 1 to 4, a record planted through a job: an import that the
/// runner carries (10 §6; 0104 §4) writes a page from a file whose title, text, summary
/// and author are markers, rejects a page whose title is one, and holds its submitter's
/// reason. While the job waits, the markers are in its row of the queue and nowhere else
/// (0126 A37). Once it has run, the row is gone and the search of the stores sees each of
/// them. The erasure of the page whole, of the content of the job's rejected lines and of
/// the comment of its start, which is the submitter's reason (0126 A60), leaves all but
/// the imported author's name in no column of any table, in no answer and under no tag
/// the erasure did not queue. The name is in its surrogate's record alone (07 §1.4), and
/// the erasure of that record's content takes it (0126 A61): `list=users` gives the
/// surrogate's key where it gave the name.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn a_record_a_job_wrote_is_erased_from_every_store() {
    use triplespace_api_ingest::jobs;
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let mut b = instance_for_battery("batteryjob").await;
    let mut p = plant(&mut b).await;
    let database = b.database.clone();
    let db = direct(&database).await;
    // Over this many pages an import is a job for the runner (0104 §4).
    marker::set_setting(&database, "import.sync_pages", "1").await;
    let at = b.alice.csrf().await;
    let time = "2021-03-04T05:06:07Z";
    let xml = export_of(&[
        export_page(
            &format!("Project:{JOB_TITLE}"),
            4,
            time,
            JOB_AUTHOR,
            Some(JOB_COMMENT),
            JOB_TEXT,
        ),
        export_page("Project:Jobside", 4, time, "Someone", None, "Beside."),
        // A revision with no time the job can read: the page is a rejected line, which
        // quotes its title.
        export_page(
            &format!("Project:{JOB_REJECTED}"),
            4,
            "at no time",
            "Someone",
            None,
            "Unread.",
        ),
    ]);
    let r = import_file_with(&mut b.alice, &at, &[("summary", JOB_SUMMARY)], &xml).await;
    assert_eq!(ok(&r)["job"]["status"], "queued", "{r}");
    let job = r["job"]["id"].as_u64().expect("the job's ID");

    // While it waits: its file and its parameters, in the queue's row, and nothing else.
    let waiting = held(&database, JOB).await;
    let in_file: BTreeSet<String> = JOB
        .iter()
        .filter(|m| **m != JOB_SUMMARY)
        .map(ToString::to_string)
        .collect();
    assert_eq!(
        waiting,
        BTreeMap::from([
            (
                "ops.job_queue.params".to_string(),
                BTreeSet::from([JOB_SUMMARY.to_string()])
            ),
            ("ops.job_queue.payload".to_string(), in_file),
        ]),
        "what a queued job holds, and where"
    );

    let ran = Box::pin(jobs::run_once(
        b.app.store(),
        b.app.pipeline(),
        &jobs::Runner::new("battery"),
        triplespace_cli::common::now,
    ))
    .await
    .expect("the pass")
    .expect("a job waited");
    assert_eq!((ran.job_id, ran.error), (job, None));
    drain(&database).await;
    seen_first(&database, JOB).await;
    assert!(
        !held(&database, JOB)
            .await
            .keys()
            .any(|column| column.starts_with("ops.")),
        "the job ended, and its row of the queue went with it"
    );
    let page: i64 = db
        .query_one(
            "SELECT page_id FROM view.page WHERE tenant = $1 AND ns = 4 AND title = $2",
            &[&TENANT, &JOB_TITLE],
        )
        .await
        .expect("the page the job wrote")
        .get(0);
    let page = u64::try_from(page).unwrap();
    // The job's page, as its submitter reads it, quotes the rejected title and the reason.
    let own = b.alice.rest("GET", &format!("/jobs/{job}"), None).await;
    assert_eq!(own.status, StatusCode::OK, "{}", own.body);
    let own = own.body.to_string();
    assert!(
        own.contains(JOB_REJECTED) && own.contains(JOB_SUMMARY),
        "{own}"
    );

    // Step 1, with the reads naming the page and the job.
    p.fixtures
        .late_pages
        .push((format!("Project:{JOB_TITLE}"), page));
    p.fixtures.jobs.push(job);
    let filled = fill(&mut b, &p, JOB).await;
    let erased = tags_of(&database, &[], &[page]).await;
    // A suggestion list holds a page's title, and where L1 is on it is kept: this
    // erasure reaches a page and no entity.
    let mut reader = Client {
        router: b.alice.router.clone(),
        cookie: None,
    };
    let suggest = format!("/suggest?q={}&language=en", &JOB_TITLE[..7]);
    let suggested = reader.rest("GET", &suggest, None).await;
    assert_eq!(suggested.status, StatusCode::OK, "{}", suggested.body);
    assert!(
        suggested.body.to_string().contains(JOB_TITLE),
        "{}",
        suggested.body
    );

    let at = b.alice.csrf().await;
    erase_at(&mut b.alice, &format!("/page/{page}"), body(None, &at)).await;
    // 0126 A56: no list L1 kept answers with the title, before L1's consumer has run.
    let suggested = reader.rest("GET", &suggest, None).await;
    assert_eq!(suggested.status, StatusCode::OK, "{}", suggested.body);
    assert!(
        !suggested.body.to_string().contains(JOB_TITLE),
        "the erased page's title is suggested when the erasure answers: {}",
        suggested.body
    );
    let job_id = i64::try_from(job).unwrap();
    let lines = super::erasure::job_event(&db, job_id, "rejected-lines").await;
    erase_at(
        &mut b.alice,
        &format!("/record/{}/{}", lines.0, lines.1),
        body(Some(json!(["content"])), &at),
    )
    .await;
    // The start's content says what the job was, and is refused; the reason is the
    // record's comment, and goes as any act's comment does.
    let start = super::erasure::job_event(&db, job_id, "start").await;
    let r = b
        .alice
        .rest(
            "POST",
            &format!("/record/{}/{}/erase", start.0, start.1),
            Some(body(Some(json!(["content"])), &at)),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    assert_eq!(r.body["code"], "ts-erase-act", "{}", r.body);
    assert_eq!(records_holding(&db, JOB_SUMMARY).await, [start]);
    erase_at(
        &mut b.alice,
        &format!("/record/{}/{}", start.0, start.1),
        body(None, &at),
    )
    .await;
    // The author's name is not the page's alone: it is in the surrogate's record, of the
    // log's, and leaves with that, below.
    let of_page: Vec<&'static str> = JOB.iter().copied().filter(|m| *m != JOB_AUTHOR).collect();
    gone(&database, &of_page, "when the erasure answers").await;
    let surrogate = db
        .query_one(
            "SELECT p.partition, a.\"offset\", a.actor_key FROM view.actor a
               JOIN log.partition p ON p.tenant = a.tenant AND p.name = 'actors'
              WHERE a.tenant = $1 AND a.raw LIKE '%' || $2 || '%'",
            &[&TENANT, &JOB_AUTHOR],
        )
        .await
        .expect("the imported author's surrogate");
    let (partition, offset): (i64, i64) = (surrogate.get(0), surrogate.get(1));
    let surrogate_key: String = surrogate.get(2);
    let surrogate = (
        u64::from_ne_bytes(partition.to_ne_bytes()),
        u64::try_from(offset).unwrap(),
    );
    assert_eq!(records_holding(&db, JOB_AUTHOR).await, [surrogate]);

    let reached = outputs_gone(
        &b,
        &filled,
        JOB,
        &erased,
        Act::Erase,
        TenantTag::Queued,
        InL1::Gone,
    )
    .await;
    assert!(
        reached.purged > 0,
        "no answer with a text of the imported page carried a tag"
    );
    assert!(
        reached.by_tenant.is_empty(),
        "an imported page's text is no label: {:?}",
        reached.by_tenant
    );
    let suggested = reader.rest("GET", &suggest, None).await;
    assert_eq!(suggested.status, StatusCode::OK, "{}", suggested.body);
    assert!(
        !suggested.body.to_string().contains(JOB_TITLE),
        "the erased page's title is suggested once the queues are consumed: {}",
        suggested.body
    );
    gone(&database, &of_page, "after the worker ran").await;
    assert_eq!(records_holding(&db, JOB_AUTHOR).await, [surrogate]);

    // Erased last, so that the page's answers are held above without it.
    let mut anon = Client {
        router: b.alice.router.clone(),
        cookie: None,
    };
    let by_key = format!("action=query&list=users&ususers={}", enc(&surrogate_key));
    let u = anon.api(&by_key).await;
    assert_eq!(
        u["query"]["users"][0]["name"],
        format!("imported>{JOB_AUTHOR}"),
        "before the erasure: {u}"
    );
    erase_at(
        &mut b.alice,
        &format!("/record/{}/{}", surrogate.0, surrogate.1),
        body(Some(json!(["content"])), &at),
    )
    .await;
    for when in [
        "when the surrogate's erasure answers",
        "after the worker ran",
    ] {
        gone(&database, JOB, when).await;
        let u = anon.api(&by_key).await;
        assert_eq!(u["query"]["users"][0]["name"], surrogate_key, "{when}: {u}");
        drain(&database).await;
    }
    // The job's page quotes neither the line nor the reason; its counts stand.
    let own = b.alice.rest("GET", &format!("/jobs/{job}"), None).await;
    assert_eq!(own.status, StatusCode::OK, "{}", own.body);
    assert_eq!(own.body["counts"]["rejected"], 1, "{}", own.body);
    let own = own.body.to_string();
    assert!(
        !own.contains(JOB_REJECTED) && !own.contains(JOB_SUMMARY),
        "{own}"
    );
}

const ATTEST_ITEM_TAG: &str = "attesttag9161";
const ATTEST_PAGE_TAG: &str = "attesttag9162";
const ATTEST_ALIAS: &str = "Attestalias9163";
const ATTEST_TEXT: &str = "attesttext9164";
const ATTEST_REPLY: &str = "attestreply9165";
const ATTEST_USER: &str = "Attestor9166";

/// What only an attestation holds of text: the change tags of a write (01 §2.4).
const ATTEST_TAGS: &[&str] = &[ATTEST_ITEM_TAG, ATTEST_PAGE_TAG];

/// How many of the revisions `revs` the activity names an actor for.
async fn attributed(database: &str, revs: &[u64]) -> i64 {
    let revs: Vec<i64> = revs.iter().map(|r| i64::try_from(*r).unwrap()).collect();
    direct(database)
        .await
        .query_one(
            "SELECT count(*) FROM view.activity
              WHERE tenant = $1 AND revid = ANY($2) AND actor_key IS NOT NULL",
            &[&TENANT, &revs],
        )
        .await
        .expect("the activity's rows")
        .get(0)
}

/// 0126 §3; 03 §9.11 steps 1 to 4, the attestation: a second account writes a change set
/// to the item and a revision to the page, each under a change tag that is a marker, and
/// a reply in the thread. Erasing the attestation of the three records, and no other
/// part, leaves the tags in no column of any table and in no answer, and the records
/// attributed to nobody: their rows name no actor, their revisions say the user is
/// hidden, and no answer about the three subjects names the account. What they said
/// stays. The actor's key is no marker, since the account's own rows hold it: that no
/// row derived from the records keeps it is the comparison with a rebuild, which the
/// test ends on. The attestation of a thread's opening record, which holds the title
/// the server minted, does not go alone (01 §5.1): the test of the subjects takes it
/// with the thread whole.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn an_erased_attestation_is_in_no_store() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let mut b = instance_for_battery("batteryattest").await;
    let p = plant(&mut b).await;
    let database = b.database.clone();
    let mut erin = account(&b.alice.router, ATTEST_USER, "attestor-secret-1234").await;
    let et = erin.csrf().await;
    let t = enc(&et);
    let r = erin
        .api_post(&format!(
            "action=wbsetaliases&id={}&language=en&add={ATTEST_ALIAS}&tags={ATTEST_ITEM_TAG}&token={t}",
            p.item
        ))
        .await;
    let item_rev = ok(&r)["entity"]["lastrevid"].as_u64().expect("a revision");
    let r = erin
        .api_post(&format!(
            "action=edit&pageid={}&appendtext=%20{ATTEST_TEXT}&tags={ATTEST_PAGE_TAG}&token={t}",
            p.page
        ))
        .await;
    let page_rev = ok(&r)["edit"]["newrevid"].as_u64().expect("a revision");
    let r = erin
        .rest(
            "POST",
            &format!("/thread/{}/post", p.thread),
            Some(json!({"inReplyTo": p.fixtures.post_rev, "text": ATTEST_REPLY, "token": et})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let reply_rev = r.body["revid"].as_u64().expect("a revision");
    drain(&database).await;
    let revs = [item_rev, page_rev, reply_rev];
    seen_first(&database, ATTEST_TAGS).await;
    assert_eq!(attributed(&database, &revs).await, 3);

    // The answers about the three subjects that name who wrote to them.
    let rest = "/w/rest.php/triplespace/v0";
    let about = [
        format!("{rest}/entity/{}/history", p.item),
        format!("{rest}/page/{}/history", p.page),
        format!("{rest}/thread/{}", p.thread),
    ];
    // A history names the account, and a thread its key.
    let key: String = direct(&database)
        .await
        .query_one(
            "SELECT actor_key FROM view.actor WHERE tenant = $1 AND name = $2",
            &[&TENANT, &ATTEST_USER],
        )
        .await
        .expect("the account's row")
        .get(0);
    let (name, key) = (ATTEST_USER.to_lowercase(), format!("\"{key}\""));
    let names = |text: &str| text.contains(&name) || text.contains(&key);
    for uri in &about {
        let got = marker::ask(&b.alice.router, None, "GET", uri, None).await;
        assert_eq!(got.status, 200, "{uri}");
        assert!(
            names(&got.text),
            "{uri} does not name the account: {}",
            got.text
        );
    }

    let filled = fill(&mut b, &p, ATTEST_TAGS).await;
    let erased = tags_of(&database, &[&p.item], &[p.page, p.thread]).await;
    let at = b.alice.csrf().await;
    for rev in revs {
        let record = record_of(&mut b.alice, rev).await;
        erase_at(
            &mut b.alice,
            &record,
            body(Some(json!(["attestation"])), &at),
        )
        .await;
    }
    gone(&database, ATTEST_TAGS, "when the erasure answers").await;
    assert_eq!(
        attributed(&database, &revs).await,
        0,
        "a row of an erased attestation's record still names its actor"
    );
    let shown = b
        .alice
        .api(&format!(
            "action=query&prop=revisions&revids={item_rev}%7C{page_rev}%7C{reply_rev}&rvprop=ids%7Cuser%7Ctags"
        ))
        .await;
    let pages = shown["query"]["pages"].as_array().expect("the pages");
    assert_eq!(pages.len(), 3, "{shown}");
    for page in pages {
        let revision = &page["revisions"][0];
        assert_eq!(revision["userhidden"], true, "{shown}");
        assert!(revision.get("user").is_none(), "{shown}");
        assert_eq!(revision["tags"], json!([]), "{shown}");
    }
    for uri in &about {
        let got = marker::ask(&b.alice.router, None, "GET", uri, None).await;
        assert_eq!(got.status, 200, "{uri}");
        assert!(
            !names(&got.text),
            "{uri} still names the account: {}",
            got.text
        );
    }

    let reached = outputs_gone(
        &b,
        &filled,
        ATTEST_TAGS,
        &erased,
        Act::Erase,
        TenantTag::Queued,
        InL1::Gone,
    )
    .await;
    assert!(
        reached.purged > 0,
        "no answer with a change tag carried a tag"
    );
    assert!(
        reached.by_tenant.is_empty(),
        "a change tag is no label: {:?}",
        reached.by_tenant
    );
    gone(&database, ATTEST_TAGS, "after the worker ran").await;

    // What the three records said stays: the alias in the item's rows, the text in the
    // page's, and the reply in its record, which no view copies.
    let said = held(&database, &[ATTEST_ALIAS, ATTEST_TEXT, ATTEST_REPLY]).await;
    for (column, m) in [
        ("view.term.text", ATTEST_ALIAS),
        ("view.page_text.tsv", ATTEST_TEXT),
        ("log.record.body", ATTEST_REPLY),
    ] {
        assert!(
            said.get(column).is_some_and(|ms| ms.contains(m)),
            "`{m}` is no longer in {column}: {said:#?}"
        );
    }
    // The actor's key: a rebuild from the log derives the rows the erasure left.
    super::erasure::rebuilds_alike_once_worked(&database).await;
}
