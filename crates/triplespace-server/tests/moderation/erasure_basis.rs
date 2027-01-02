//! Who is given why something was erased (09 §6.6; 0006 §7, A80; 0016 §6, A58). An `erase`
//! record says what it erased in its content, for everyone, and keeps the reason class and
//! the authority in a part of its own, its basis; one from before there was such a part has
//! them in its content. The record's route gives the basis of either to a holder of
//! `ts-viewerasures`; nothing else gives it to anyone.

use scatter_log::body::{ATTESTATION, Body as RecordBody, COMMENT, CONTENT};
use scatter_log::cbor::Value as Cbor;

use super::battery::{purge_mark, queued_since};
use super::erasure::{
    a_thread, drain, erase, partition_named, rebuilds_alike, record_of, second_tenant,
};
use super::marker::{LOADED, LOADED_OPEN, loaded_source, set_setting};
use super::moves::{moderated, save};
use super::waits::page_id;
use super::who_reads::signed;
use super::*;

/// The reason class and the authority of every erasure here: words that nothing else says.
pub(super) const REASON: &str = "zzbasisreason7401";
pub(super) const AUTHORITY: &str = "zzbasisticket7402";
/// The public reason, which its comment part holds.
pub(super) const PUBLIC: &str = "zzpublicreason7403";

pub(super) const ERASE: &str = "scatter:v0/erase";

/// The form of an `erase` record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Form {
    /// Four parts, the last its basis.
    Now,
    /// Three, the basis in the content.
    Before,
}

impl Form {
    /// The part that holds the basis.
    pub(super) fn basis(self) -> usize {
        match self {
            Self::Now => 3,
            Self::Before => CONTENT,
        }
    }
}

/// An instance whose tenant names [`REASON`] as a reason class.
pub(super) async fn erasing(name: &str) -> (String, App, Client, String, Client) {
    let (database, app, alice, token, anon) = moderated(name).await;
    set_setting(&database, "erasure.reasons", &json!([REASON]).to_string()).await;
    (database, app, alice, token, anon)
}

pub(super) fn asked(token: &str, parts: Option<Value>) -> Value {
    let mut body =
        json!({"reason": REASON, "authority": AUTHORITY, "comment": PUBLIC, "token": token});
    if let Some(parts) = parts {
        body["parts"] = parts;
    }
    body
}

/// Erases by a route a target of `partition`, as Alice asks for it, and gives where the
/// `erase` record is.
pub(super) async fn erased_by(
    alice: &mut Client,
    partition: u64,
    path: &str,
    body: Value,
) -> (u64, u64) {
    let r = alice.rest("POST", path, Some(body)).await;
    assert_eq!(r.status, StatusCode::OK, "{path}: {}", r.body);
    let offset = r.body["erase"]["offset"].as_u64();
    (
        partition,
        offset.unwrap_or_else(|| panic!("{path}: {}", r.body)),
    )
}

/// What an erasure takes, and how its record names it.
pub(super) struct Old<'a> {
    pub(super) partition: u64,
    pub(super) offsets: &'a [u64],
    /// The key the record names, where it names one; else the offsets.
    pub(super) key: Option<&'a str>,
    pub(super) parts: &'a [&'a str],
    /// The page the record is about, where it is one by subject; with `content` among its
    /// parts, the page is gone.
    pub(super) page_id: Option<u64>,
}

impl Old<'_> {
    fn targets(&self) -> Value {
        self.key
            .map_or_else(|| json!({"offsets": self.offsets}), |k| json!({"key": k}))
    }
}

/// Erases as it was done before the basis had a part: an `erase` record of three parts, the
/// reason class and the authority in its content, appended straight to the log; the
/// targets' parts taken; and the views brought to it.
pub(super) async fn erased_as_before(database: &str, app: &App, old: Old<'_>) -> (u64, u64) {
    let content = json!({"targets": old.targets(), "parts": old.parts,
                         "reason": REASON, "authority": AUTHORITY});
    erased_as(database, app, old, |public, attestation| {
        RecordBody::core(&Cbor::from_json(&content), public, attestation).unwrap()
    })
    .await
}

/// Erases by an `erase` record that `body` makes of its public reason and its attestation,
/// appended straight to the log; the targets' parts taken; and the views brought to it.
pub(super) async fn erased_as(
    database: &str,
    app: &App,
    old: Old<'_>,
    body: impl FnOnce(&Cbor, &Cbor) -> RecordBody,
) -> (u64, u64) {
    use triplespace_projections::erasure::{Gone, dispatch, part_index};
    let actor: String = direct(database)
        .await
        .query_one(
            "SELECT actor_key FROM view.actor WHERE tenant = $1 AND name = 'Alice'",
            &[&TENANT],
        )
        .await
        .unwrap()
        .get(0);
    let store = app.store();
    let mut cx = scatter_projection::Backend::begin(store).await.unwrap();
    let (record, _) = scatter_ingest::write::append_projected(
        store,
        app.pipeline(),
        &mut cx,
        old.partition,
        scatter_log::store::Draft {
            appended_at: triplespace_api_action::edit::now_micros(),
            payload_type: ERASE.into(),
            key: None,
            revid: None,
            logid: None,
            page_id: old.page_id,
            body: body(
                &Cbor::text(PUBLIC),
                &Cbor::map(vec![(Cbor::text("actor"), Cbor::text(&actor))]),
            ),
        },
        scatter_projection::Budget::NONE,
    )
    .await
    .unwrap();
    let at = record.header().offset;
    let parts: Vec<usize> = old.parts.iter().filter_map(|n| part_index(n)).collect();
    let mut thread = false;
    for &offset in old.offsets {
        let slot = scatter_log_postgres::log::read(cx.conn(), old.partition, offset);
        let slot = slot.await.unwrap();
        let payload = &slot.record().expect("a record").header().payload_type;
        thread |= payload == triplespace_projections::threads::PAYLOAD;
        // A move of a page has no text.
        let body = slot.record().expect("a record").body();
        let parts: Vec<usize> = parts
            .iter()
            .copied()
            .filter(|p| body.part(*p).is_some())
            .collect();
        scatter_log_postgres::log::erase_parts(cx.conn(), old.partition, offset, &parts, Some(at))
            .await
            .unwrap();
    }
    let gone = old
        .page_id
        .filter(|_| parts.contains(&CONTENT))
        .map(if thread { Gone::Thread } else { Gone::Page });
    dispatch(&mut cx, TENANT, old.partition, old.offsets, at, gone)
        .await
        .unwrap();
    scatter_projection::Backend::commit(store, cx)
        .await
        .unwrap();
    (old.partition, at)
}

/// The offsets of the records under a key.
pub(super) async fn under(db: &tokio_postgres::Client, partition: u64, key: &str) -> Vec<u64> {
    scatter_log_postgres::log::read_by_key(db, partition, key)
        .await
        .unwrap()
        .into_iter()
        .map(|(offset, _)| offset)
        .collect()
}

/// The newest record of a setting that was just changed twice, so that one before it is left
/// when it is erased.
pub(super) async fn a_setting(
    alice: &mut Client,
    db: &tokio_postgres::Client,
    token: &str,
) -> (u64, u64) {
    for value in [true, false] {
        let base = alice.rest("GET", "/settings", None).await.body["base"].clone();
        let r = alice
            .rest(
                "PATCH",
                "/settings",
                Some(
                    json!({"set": {"signing.require_for_bot": value}, "base": base,
                            "token": token}),
                ),
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    }
    let offset: i64 = db
        .query_one(
            "SELECT max(\"offset\") FROM view.registry WHERE tenant = $1 AND kind = 'site'",
            &[&TENANT],
        )
        .await
        .unwrap()
        .get(0);
    (
        partition_named(db, "config").await,
        u64::try_from(offset).unwrap(),
    )
}

/// Whether bytes say why something was erased.
pub(super) fn says(bytes: &[u8]) -> bool {
    let holds = |word: &str| {
        bytes
            .windows(word.len())
            .any(|w| w.eq_ignore_ascii_case(word.as_bytes()))
    };
    holds(REASON) || holds(AUTHORITY)
}

/// The record's answer in JSON.
async fn json_of(c: &mut Client, at: (u64, u64)) -> Reply {
    let r = c
        .rest("GET", &format!("/record/{}/{}", at.0, at.1), None)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["header"]["payload_type"], ERASE, "{}", r.body);
    r
}

/// The record's canonical bytes in an answer in JSON.
pub(super) fn bytes_in(r: &Reply) -> Vec<u8> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD
        .decode(r.body["record"].as_str().expect("the record"))
        .expect("base64")
}

fn states(r: &Reply) -> Vec<&str> {
    r.body["parts"]
        .as_array()
        .expect("parts")
        .iter()
        .map(|p| p["state"].as_str().expect("a state"))
        .collect()
}

fn kept_by(r: &Reply) -> &str {
    r.headers
        .get(header::CACHE_CONTROL)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
}

/// Fails unless the record as CBOR, which cannot say that a part is hidden, says nothing of
/// the basis, whoever asks.
async fn bytes_say_nothing(c: &mut Client, at: (u64, u64), who: &str) {
    let r = c
        .send(
            "GET",
            &format!("{REST}/record/{}/{}", at.0, at.1),
            None,
            None,
            &[(header::ACCEPT, "application/cbor")],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{who}: {}", r.body);
    assert_eq!(r.headers[header::CONTENT_TYPE], "application/cbor");
    let said = r.body.to_string();
    assert!(said.contains(PUBLIC), "{who}: the bytes are read as text");
    assert!(!says(said.as_bytes()), "{who}: {said}");
}

/// Fails unless `c` is told that the basis is there and nothing of it, and is given the
/// rest of the record: what it erased where that is a part of its own, the public reason
/// and who erased.
async fn kept_from(c: &mut Client, at: (u64, u64), form: Form, who: &str) {
    let r = json_of(c, at).await;
    assert!(!says(r.body.to_string().as_bytes()), "{who}: {}", r.body);
    assert!(!says(&bytes_in(&r)), "{who}: {form:?}: in `record`");
    let expected: &[&str] = match form {
        Form::Now => &["present", "present", "present", "withheld"],
        Form::Before => &["withheld", "present", "present"],
    };
    assert_eq!(states(&r), expected, "{who}: {}", r.body);
    assert_eq!(r.body["withheld"], json!([form.basis()]), "{who}");
    assert_eq!(r.body["parts"][COMMENT]["value"], PUBLIC, "{who}");
    assert!(r.body["parts"][form.basis()]["leaf"].is_string(), "{who}");
    if form == Form::Now {
        assert_eq!(r.body["parts"][3]["name"], "basis", "{who}");
        assert!(
            r.body["parts"][CONTENT]["value"]["targets"].is_object(),
            "{who}: {}",
            r.body
        );
    }
    bytes_say_nothing(c, at, who).await;
}

/// Fails unless `c` is given the basis, said to be hidden, in an answer no shared cache
/// keeps.
async fn given_to(c: &mut Client, at: (u64, u64), form: Form, who: &str) {
    let r = json_of(c, at).await;
    let part = &r.body["parts"][form.basis()];
    assert_eq!(part["state"], "hidden", "{who}: {}", r.body);
    assert_eq!(part["value"]["reason"], REASON, "{who}: {}", r.body);
    assert_eq!(part["value"]["authority"], AUTHORITY, "{who}: {}", r.body);
    assert_eq!(r.body["withheld"], json!([]), "{who}");
    let cache = kept_by(&r);
    assert!(
        cache.contains("private") && !cache.contains("public") && !cache.contains("s-maxage"),
        "{who}: kept by `{cache}`"
    );
    bytes_say_nothing(c, at, who).await;
}

/// 0006 §7 (A80); 0016 §6 (A58); 09 §6.6: an `erase` record in each partition a tenant
/// publishes, `pages`, `local`, `config` and an entity source's, of which the last two have
/// no row in the feed. A reader with no account and one without the right are given what it
/// erased and not why, in JSON and in the record's bytes; a holder of `ts-viewerasures` is
/// given why, in JSON alone and in a private answer. A record from before the basis had a
/// part is read the same way, its whole content withheld. What the record is about does not
/// matter: a page that stands, one that is deleted and one that is gone.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn why_something_was_erased_is_given_to_its_holders_alone() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, mut anon) = erasing("erasebasis").await;
    let mut bob = account(&alice.router, "Bob", "bob-password-1234").await;
    let mut carol = account(&alice.router, "Carol", "carol-password-1234").await;
    grant(&app, "Bob", "sysop").await;
    let db = direct(&database).await;
    loaded_source(&database).await;
    drain(&database).await;
    let t = enc(&token);
    let mut records: Vec<(&str, Form, (u64, u64))> = Vec::new();

    // `pages`: a revision by its offset, a page's comments by subject, a page whole, and the
    // comments of one that is deleted.
    let first = save(&mut alice, &token, "Project:Based", "Based first.").await;
    let second = save(&mut alice, &token, "Project:Based", "Based second.").await;
    save(&mut alice, &token, "Project:Based", "Based third.").await;
    let whole = save(&mut alice, &token, "Project:Based whole", "Based whole.").await;
    let deleted = save(&mut alice, &token, "Project:Based deleted", "Deleted.").await;
    let first = record_of(&mut alice, first).await;
    let second = record_of(&mut alice, second).await;
    let whole_at = record_of(&mut alice, whole).await;
    let deleted_at = record_of(&mut alice, deleted).await;
    let based = page_id(&mut alice, "Project:Based").await;
    let whole = page_id(&mut alice, "Project:Based whole").await;
    let deleted = page_id(&mut alice, "Project:Based deleted").await;
    let r = alice
        .api_post(&format!("action=delete&pageid={deleted}&token={t}"))
        .await;
    assert!(r.get("error").is_none(), "{r}");
    let pages = first.0;
    let comments = || Some(json!(["comment"]));
    let by_offset = |at: (u64, u64)| format!("/record/{}/{}/erase", at.0, at.1);
    for (what, path, parts) in [
        ("a revision", by_offset(first), None),
        (
            "a page's comments",
            format!("/page/{based}/erase"),
            comments(),
        ),
        ("a page", format!("/page/{whole}/erase"), None),
        (
            "a deleted page's comments",
            format!("/page/{deleted}/erase"),
            comments(),
        ),
    ] {
        let at = erased_by(&mut alice, pages, &path, asked(&token, parts)).await;
        records.push((what, Form::Now, at));
    }
    for (what, offset, page_id) in [
        ("a revision", second.1, None),
        ("a page that is gone", whole_at.1, Some(whole)),
        ("a deleted page's comments", deleted_at.1, Some(deleted)),
    ] {
        let old = Old {
            partition: pages,
            offsets: &[offset],
            key: None,
            parts: &["comment"],
            page_id,
        };
        records.push((
            what,
            Form::Before,
            erased_as_before(&database, &app, old).await,
        ));
    }

    // `local`: an entity whole, by its key.
    let mut items = Vec::new();
    for label in ["Based item", "Based item before"] {
        items.push(item(&mut alice, label, &t).await);
    }
    let local = partition_named(&db, "local").await;
    let at = erased_by(
        &mut alice,
        local,
        &format!("/entity/{}/erase", items[0]),
        asked(&token, None),
    )
    .await;
    records.push(("an entity", Form::Now, at));
    let old = Old {
        partition: local,
        offsets: &under(&db, local, &items[1]).await,
        key: Some(&items[1]),
        parts: &["content", "comment", "attestation"],
        page_id: None,
    };
    let at = erased_as_before(&database, &app, old).await;
    records.push(("an entity", Form::Before, at));

    // `config`: a setting's record.
    let setting = a_setting(&mut alice, &db, &token).await;
    let at = erased_by(
        &mut alice,
        setting.0,
        &by_offset(setting),
        asked(&token, Some(json!(["content"]))),
    )
    .await;
    records.push(("a setting", Form::Now, at));
    let setting = a_setting(&mut alice, &db, &token).await;
    let old = Old {
        partition: setting.0,
        offsets: &[setting.1],
        key: None,
        parts: &["content"],
        page_id: None,
    };
    let at = erased_as_before(&database, &app, old).await;
    records.push(("a setting", Form::Before, at));

    // An entity source: an item's takedown.
    let source = partition_named(&db, "source/lb").await;
    erased_by_takedown(&mut alice, &token, LOADED).await;
    let old = Old {
        partition: source,
        offsets: &under(&db, source, LOADED_OPEN).await,
        key: Some(LOADED_OPEN),
        parts: &["content", "comment", "attestation"],
        page_id: None,
    };
    let old = erased_as_before(&database, &app, old).await;
    let takedown: i64 = db
        .query_one(
            "SELECT min(\"offset\") FROM log.record WHERE partition = $1 AND payload_type = $2",
            &[&scatter_log_postgres::ids::partition_to_db(source), &ERASE],
        )
        .await
        .unwrap()
        .get(0);
    let takedown = (source, u64::try_from(takedown).unwrap());
    assert_ne!(takedown, old);
    records.push(("a source's item", Form::Now, takedown));
    records.push(("a source's item", Form::Before, old));
    drain(&database).await;

    // The two partitions whose erasures the feed does not list, so the log alone tells them.
    for partition in [setting.0, source] {
        let rows: i64 = db
            .query_one(
                "SELECT count(*) FROM view.activity a JOIN log.record r USING (partition, \"offset\")
                  WHERE a.partition = $1 AND r.payload_type = $2",
                &[&scatter_log_postgres::ids::partition_to_db(partition), &ERASE],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(rows, 0);
    }

    for &(what, form, at) in &records {
        let named = |who: &str| format!("{who}, {what}, {form:?}");
        kept_from(&mut anon, at, form, &named("no account")).await;
        assert!(
            kept_by(&json_of(&mut anon, at).await).contains("public"),
            "what anyone is given may be kept"
        );
        kept_from(&mut carol, at, form, &named("an account")).await;
        given_to(&mut bob, at, form, &named("a sysop")).await;
        given_to(&mut alice, at, form, &named("the owner")).await;
    }

    // A page's text is named as well (01 §2.2), beside the three parts every record has.
    let last = save(&mut alice, &token, "Project:Based", "Based last.").await;
    let last = record_of(&mut alice, last).await;
    let r = anon
        .rest("GET", &format!("/record/{}/{}", last.0, last.1), None)
        .await;
    let names: Vec<&Value> = r.body["parts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| &p["name"])
        .collect();
    assert_eq!(names, ["content", "comment", "attestation", "text"]);

    // Nothing erases a basis (01 §5.1): a request that names one is refused.
    let standing = item(&mut alice, "Based and standing", &t).await;
    for path in [
        by_offset(last),
        by_offset(records[0].2),
        by_offset(at_of(&records, "a setting")),
        format!("/page/{based}/erase"),
        format!("/entity/{standing}/erase"),
    ] {
        let r = alice
            .rest("POST", &path, Some(asked(&token, Some(json!(["basis"])))))
            .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{path}: {}", r.body);
        assert!(
            matches!(
                r.body["code"].as_str(),
                Some("ts-erase-part" | "ts-erase-not-revision")
            ),
            "{path}: {}",
            r.body
        );
    }
    // Nor does the name of a revision's fourth part reach it.
    let path = by_offset(at_of(&records, "a setting"));
    let r = alice
        .rest("POST", &path, Some(asked(&token, Some(json!(["text"])))))
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    assert_eq!(r.body["code"], "ts-erase-part", "{}", r.body);
}

/// The `erase` record, in the form written now, of one of the erasures by its name.
fn at_of(records: &[(&str, Form, (u64, u64))], what: &str) -> (u64, u64) {
    records
        .iter()
        .find(|(w, form, _)| *w == what && *form == Form::Now)
        .expect("the erasure")
        .2
}

/// A takedown of an item of an entity source.
pub(super) async fn erased_by_takedown(alice: &mut Client, token: &str, id: &str) {
    let r = alice
        .rest(
            "POST",
            &format!("/entity/{id}/mirror/erase"),
            Some(asked(token, None)),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
}

/// 0006 §7 (A80); 0016 §6 (A58); 09 §6.3, §6.6: a hiding of an `erase` record leaves what it
/// hides to the group it names, and the basis is not its to leave. A member of the group
/// without `ts-viewerasures` is given what the record erased and not why. A holder of the
/// right who is not in the group is given why, unless the record holds it in the content
/// that is hidden: then only one who is both is.
#[tokio::test(flavor = "multi_thread")]
async fn a_hidden_erasure_leaves_its_basis_to_no_group() {
    const GROUP: &str = "deleters";
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, mut anon) = erasing("erasebasishidden").await;
    // The tenant's deletion group, which holds a deleter's rights and not the right to read
    // why something was erased.
    let r = alice
        .rest(
            "PUT",
            &format!("/group/{GROUP}"),
            Some(
                json!({"permissions": ["deleterevision", "deletedhistory", "deletedtext"],
                        "token": token}),
            ),
        )
        .await;
    assert!(r.status.is_success(), "{}", r.body);
    set_setting(&database, "moderation.delete_group", GROUP).await;
    let db = direct(&database).await;
    let mut bob = account(&alice.router, "Bob", "bob-password-1234").await;
    let mut carol = account(&alice.router, "Carol", "carol-password-1234").await;
    grant(&app, "Bob", "sysop").await;
    grant(&app, "Carol", GROUP).await;
    let mut revisions = Vec::new();
    for text in ["First.", "Second.", "Third."] {
        let revid = save(&mut alice, &token, "Project:Hid", text).await;
        revisions.push(record_of(&mut alice, revid).await);
    }
    let r = erase(&mut alice, revisions[0], asked(&token, None)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let now = (revisions[0].0, r.body["erase"]["offset"].as_u64().unwrap());
    let old = Old {
        partition: revisions[1].0,
        offsets: &[revisions[1].1],
        key: None,
        parts: &["comment"],
        page_id: None,
    };
    let before = erased_as_before(&database, &app, old).await;
    drain(&database).await;

    // Nothing is hidden yet: the group has nothing of either.
    for (at, form) in [(now, Form::Now), (before, Form::Before)] {
        kept_from(&mut carol, at, form, "the group").await;
        given_to(&mut bob, at, form, "a sysop").await;
    }

    for (partition, offset) in [now, before] {
        let event: i64 = db
            .query_one(
                "SELECT logid FROM view.activity
                  WHERE tenant = $1 AND partition = $2 AND \"offset\" = $3",
                &[
                    &TENANT,
                    &scatter_log_postgres::ids::partition_to_db(partition),
                    &i64::try_from(offset).unwrap(),
                ],
            )
            .await
            .unwrap()
            .get(0);
        let r = alice
            .api_post(&format!(
                "action=revisiondelete&type=logging&ids={event}&hide=content%7Ccomment&token={}",
                enc(&token)
            ))
            .await;
        assert_eq!(r["revisiondelete"]["items"][0]["status"], "Success", "{r}");
    }
    drain(&database).await;

    // The parts each is given, by their states: `h` hidden, and so given; `w` withheld;
    // `p` present.
    let read = async |c: &mut Client, at: (u64, u64), form: Form, who: &str| {
        let r = json_of(c, at).await;
        let told = says(r.body.to_string().as_bytes()) || says(&bytes_in(&r));
        let given = r.body["parts"][form.basis()]["state"] == "hidden";
        assert_eq!(told, given, "{who}, {form:?}: {}", r.body);
        let private = kept_by(&r).contains("private");
        let states: String = states(&r).iter().filter_map(|s| s.chars().next()).collect();
        assert!(
            private || !states.contains('h'),
            "{who}, {form:?}: a hidden part is given in an answer kept by `{}`",
            kept_by(&r)
        );
        states
    };
    for (form, at, anon_reads, carol_reads, bob_reads, alice_reads) in [
        (Form::Now, now, "wwpw", "hhpw", "wwph", "hhph"),
        (Form::Before, before, "wwp", "whp", "wwp", "hhp"),
    ] {
        for (c, reads, who) in [
            (&mut anon, anon_reads, "no account"),
            (&mut carol, carol_reads, "the group"),
            (&mut bob, bob_reads, "a holder of the right"),
            (&mut alice, alice_reads, "both"),
        ] {
            assert_eq!(read(c, at, form, who).await, reads, "{who}, {form:?}");
        }
    }
}

/// 0006 §7 (A80); 09 §4.7, §6.6; 01 §8.4: the `erase` record of a confidential page is its
/// leaf alone to all but the page's group, as every record of the page is, a holder of
/// `ts-viewerasures` outside the group included. In the group the right decides, and it is
/// the same for both forms.
#[tokio::test(flavor = "multi_thread")]
async fn a_confidential_pages_erasure_is_its_leaf_to_an_outsider() {
    const TITLE: &str = "Project:Closed";
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, mut anon) = erasing("erasebasisclosed").await;
    let mut bob = account(&alice.router, "Bob", "bob-password-1234").await;
    grant(&app, "Bob", "sysop").await;
    let first = save(&mut alice, &token, TITLE, "Closed first.").await;
    let first = record_of(&mut alice, first).await;
    save(&mut alice, &token, TITLE, "Closed second.").await;
    let page = page_id(&mut alice, TITLE).await;
    let now = erased_by(
        &mut alice,
        first.0,
        &format!("/page/{page}/erase"),
        asked(&token, Some(json!(["comment"]))),
    )
    .await;
    let old = Old {
        partition: first.0,
        offsets: &[first.1],
        key: None,
        parts: &["comment"],
        page_id: Some(page),
    };
    let before = erased_as_before(&database, &app, old).await;
    let r = alice
        .api_post(&format!(
            "action=protect&title={TITLE}&protections=read%3Downer&expiry=infinite&token={}",
            enc(&token)
        ))
        .await;
    assert!(r.get("error").is_none(), "{r}");
    drain(&database).await;
    for (at, form) in [(now, Form::Now), (before, Form::Before)] {
        for (c, who) in [(&mut anon, "no account"), (&mut bob, "a sysop")] {
            let r = c
                .rest("GET", &format!("/record/{}/{}", at.0, at.1), None)
                .await;
            assert_eq!(r.status, StatusCode::OK, "{who}: {}", r.body);
            assert!(r.body["leaf"].is_string(), "{who}: {}", r.body);
            let said = r.body.to_string();
            assert!(!says(said.as_bytes()), "{who}, {form:?}: {said}");
            assert!(!said.contains(PUBLIC), "{who}, {form:?}: {said}");
            assert!(r.body["parts"].is_null(), "{who}, {form:?}: {said}");
        }
        given_to(&mut alice, at, form, "the owner").await;
    }
}

/// 0006 §7, §9.2 (A80); 21 §4.4: the `records` export of a page and an entity whose
/// comments were erased holds each `erase` record without its basis, though the owner, who
/// may read it, asks for the export: the file is made to be handed on. A log that holds
/// both forms rebuilds to the same views, and the two leave the same rows.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn an_owners_export_and_a_rebuild_know_both_forms() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, _anon) = erasing("erasebasisexport").await;
    let db = direct(&database).await;
    let t = enc(&token);
    let local = partition_named(&db, "local").await;
    let mut titles = Vec::new();
    let mut expected = std::collections::BTreeMap::new();
    let mut rows = Vec::new();
    for form in [Form::Now, Form::Before] {
        let title = format!("Project:Exported {form:?}");
        let revid = save(&mut alice, &token, &title, "Exported.").await;
        let at = record_of(&mut alice, revid).await;
        let page = page_id(&mut alice, &title).await;
        let id = item(&mut alice, &format!("Exported {form:?}"), &t).await;
        let pair = match form {
            Form::Now => {
                let asked = || asked(&token, Some(json!(["comment"])));
                [
                    erased_by(&mut alice, at.0, &format!("/page/{page}/erase"), asked()).await,
                    erased_by(&mut alice, local, &format!("/entity/{id}/erase"), asked()).await,
                ]
            }
            Form::Before => {
                let page = Old {
                    partition: at.0,
                    offsets: &[at.1],
                    key: None,
                    parts: &["comment"],
                    page_id: Some(page),
                };
                let offsets = under(&db, local, &id).await;
                let entity = Old {
                    partition: local,
                    offsets: &offsets,
                    key: Some(&id),
                    parts: &["comment"],
                    page_id: None,
                };
                [
                    erased_as_before(&database, &app, page).await,
                    erased_as_before(&database, &app, entity).await,
                ]
            }
        };
        expected.extend(pair.map(|at| (at, form.basis())));
        titles.extend([title, format!("Item:{id}")]);
        rows.push(pair);
    }
    drain(&database).await;

    // What the feed says of the one form it says of the other.
    let mut said = Vec::new();
    for (partition, offset) in rows.into_iter().flatten() {
        let row = db
            .query_one(
                "SELECT kind, log_type, log_action, target_kind, params->'parts', visibility,
                        actor_key, comment
                   FROM view.activity WHERE tenant = $1 AND partition = $2 AND \"offset\" = $3",
                &[
                    &TENANT,
                    &scatter_log_postgres::ids::partition_to_db(partition),
                    &i64::try_from(offset).unwrap(),
                ],
            )
            .await
            .unwrap();
        said.push((
            (
                row.get::<_, String>(0),
                row.get::<_, Option<String>>(1),
                row.get::<_, Option<String>>(2),
                row.get::<_, Option<i16>>(3),
            ),
            (
                row.get::<_, Value>(4),
                row.get::<_, i16>(5),
                row.get::<_, Option<String>>(6),
                row.get::<_, Option<String>>(7),
            ),
        ));
    }
    assert_eq!(said[0], said[2]);
    assert_eq!(said[1], said[3]);
    assert_eq!(said[0].1.0, json!(["comment"]));

    signed(&database).await;
    let mut request = Request::builder()
        .method("POST")
        .uri(format!("{REST}/export"))
        .header(header::HOST, HOST)
        .header(header::CONTENT_TYPE, "application/json")
        .header(
            header::COOKIE,
            format!("triplespace_session={}", alice.cookie.as_deref().unwrap()),
        )
        .body(Body::from(
            json!({"format": "records", "pages": titles, "history": true, "token": token})
                .to_string(),
        ))
        .unwrap();
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([203, 0, 113, 9], 50000))));
    let response = alice.router.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    assert!(!says(&bytes), "the export says why something was erased");
    let file = std::env::temp_dir().join(format!("ts-erasebasis-{}.cbor", std::process::id()));
    std::fs::write(&file, &bytes).unwrap();
    let (export, reports) = triplespace_cli::log_bundle::verify_records(&file, None).unwrap();
    let _ = std::fs::remove_file(&file);
    for r in &reports {
        assert!(r.is_clean(), "{:?}", r.problems);
    }
    let mut found = std::collections::BTreeMap::new();
    for p in &export.partitions {
        for e in &p.entries {
            if let scatter_integrity::records::Shown::Record { record, withheld } = &e.shown
                && record.header().payload_type == ERASE
            {
                assert_eq!(withheld.len(), 1, "{withheld:?}");
                assert!(!record.body().part(ATTESTATION).unwrap().is_erased());
                found.insert((p.partition, e.offset), withheld[0]);
            }
        }
    }
    assert_eq!(found, expected);

    rebuilds_alike(&database).await;
}

/// 0006 §7 (A80); 03 §9.6, §9.9: migration `0100_erasure_basis` takes back what the instance
/// keeps of an `erase` record it published whole. The kept exports of the tenant that has
/// one are void, its answers are purged and no L1 entry from before is asked for; another
/// tenant's exports are left, and where no tenant has one nothing is touched. The row of an
/// erased record of a thread is given its thread, as one written now has (09 §6.6; A81).
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn what_was_published_of_an_erasure_is_taken_back() {
    const MIGRATION: &str = "0100_erasure_basis";
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, _anon) = erasing("erasebasisbefore").await;
    let _berta = second_tenant(&database, "erasebasisbefore").await;
    let db = direct(&database).await;
    let revid = save(&mut alice, &token, "Project:Before", "Before.").await;
    let at = record_of(&mut alice, revid).await;
    save(&mut alice, &token, "Project:Before", "Before and after.").await;
    drain(&database).await;
    let epochs = async || {
        let cache: i64 = db
            .query_one("SELECT epoch FROM ops.cache_epoch", &[])
            .await
            .unwrap()
            .get(0);
        let mut out = vec![u64::try_from(cache).unwrap()];
        for tenant in [TENANT, "beta"] {
            out.push(
                triplespace_projections::export_epoch::current(&db, tenant)
                    .await
                    .unwrap(),
            );
        }
        out
    };
    let run = async || {
        db.execute("DELETE FROM ops.migration WHERE name = $1", &[&MIGRATION])
            .await
            .unwrap();
        let mut client = direct(&database).await;
        let applied = triplespace_db::migrator()
            .apply(&mut client)
            .await
            .expect("the migration");
        let ours = ("triplespace-db".to_string(), MIGRATION.to_string());
        assert_eq!(applied.applied, [ours]);
    };

    let (was, since) = (epochs().await, purge_mark(&db).await);
    run().await;
    assert_eq!(epochs().await, was, "nothing was erased yet");
    assert!(queued_since(&db, since).await.is_empty());

    let old = Old {
        partition: at.0,
        offsets: &[at.1],
        key: None,
        parts: &["comment"],
        page_id: None,
    };
    erased_as_before(&database, &app, old).await;
    let (was, since) = (epochs().await, purge_mark(&db).await);
    run().await;
    assert_eq!(epochs().await, [was[0] + 1, was[1] + 1, was[2]]);
    assert_eq!(
        queued_since(&db, since).await,
        [format!("tenant:{TENANT}")].into()
    );
    let elsewhere: i64 = db
        .query_one(
            "SELECT count(*) FROM ops.purge WHERE id > $1 AND tenant <> $2",
            &[&since, &TENANT],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(elsewhere, 0);

    let (thread, posts, _) = a_thread(&mut alice, &token).await;
    // A post's author hidden, whose event is restricted with the thread through `of`.
    let r = alice
        .api_post(&format!(
            "action=revisiondelete&type=revision&ids={}&hide=user&token={}",
            posts[0],
            enc(&token)
        ))
        .await;
    assert_eq!(r["revisiondelete"]["status"], "Success", "{r}");
    let every = json!(["content", "text", "comment", "attestation"]);
    let path = format!("/page/{thread}/erase");
    erased_by(&mut alice, at.0, &path, asked(&token, Some(every))).await;
    drain(&database).await;
    let rows = async || common::views(&database, TENANT).await;
    let written = rows().await;
    let untold = db
        .execute(
            "UPDATE view.activity SET target_kind = NULL, target_id = NULL
              WHERE kind = 'erased' AND target_kind = 2 AND target_id = $1",
            &[&thread.to_string()],
        )
        .await
        .unwrap();
    assert_eq!(untold, posts.len() as u64);
    let events = db
        .execute(
            "UPDATE view.activity SET params = params - 'of'
              WHERE target_kind = 5 AND params -> 'of' ->> 'id' = $1",
            &[&thread.to_string()],
        )
        .await
        .unwrap();
    assert_eq!(events, 1);
    run().await;
    common::alike(&written, &rows().await);
}
