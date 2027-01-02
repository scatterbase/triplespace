//! A deletion with `deletetalk` takes the talk page of an entity as it takes a page's, and a
//! deleted talk page can be undeleted whatever took it (09 §4.4, §5.2, §6.2; 0023 A35, A36):
//! in every place where threads are read, live, rebuilt and upgraded.

use std::collections::{BTreeMap, BTreeSet};

use triplespace_cli::source;

use super::battery::ok;
use super::erasure::{drain, partition_named, rebuilds_alike};
use super::erasure_basis::{asked, erased_by};
use super::gone::{What, a_board_group, a_page, a_thread_on, unhurried};
use super::put_back::{ask_revert, reverted, run_job};
use super::who_reads::streamed;
use super::*;

const MIGRATION: &str = "0115_entity_talk";

/// What a discussion is about, and the discussion.
#[derive(Debug, Clone)]
struct About {
    /// The title `action=delete` takes.
    title: String,
    /// The ACL target of it, as `/acl/{target}` names it.
    target: String,
    page: u64,
    thread: u64,
    talk: u64,
    /// The title of the discussion, by which a search finds it.
    named: String,
    /// The word its subject and its post say, and nothing else does.
    word: String,
}

impl About {
    /// The title of the talk page, while it has one.
    fn talk_title(&self) -> String {
        self.title.replacen(':', " talk:", 1)
    }

    /// What `action=undelete` names the talk page by: its title, or its ID where the title
    /// does not lead to it, as that of a source's entity does not yet.
    fn talk_named(&self) -> String {
        if self.title.contains("mhc:") {
            format!("&pageid={}", self.talk)
        } else {
            format!("&title={}", enc(&self.talk_title()))
        }
    }
}

/// A wiki with a discussion on a document page and on each kind of entity that can be
/// deleted: what the page's says to whom is what the others' must.
struct Wiki {
    database: String,
    app: App,
    /// Reads what is deleted, is in `board` and may suppress.
    alice: Client,
    token: String,
    /// Takes part in every discussion, and has no right to delete.
    carol: Client,
    anon: Client,
    db: tokio_postgres::Client,
    all: Vec<About>,
}

impl Wiki {
    async fn new(name: &str) -> Self {
        let (database, app, mut alice, token, anon) = unhurried(name).await;
        a_board_group(&app, &mut alice, &token).await;
        grant(&app, "Alice", "sysop").await;
        let carol = account(&alice.router, "Carol", "carol-secret-1234").await;
        let db = direct(&database).await;
        Self {
            database,
            app,
            alice,
            token,
            carol,
            anon,
            db,
            all: Vec::new(),
        }
    }

    /// [`Self::new`], with the discussions: on a page, an item, a property, an item and
    /// a lexeme of a source, and a domain.
    async fn with_all(name: &str) -> Self {
        let mut w = Self::new(name).await;
        w.declare().await;
        a_page(&mut w.alice, &w.token, "Help:Plain").await;
        w.begin("Help:Plain", None).await;
        let t = enc(&w.token);
        let made = [
            (
                "item",
                json!({"labels": {"en": {"language": "en", "value": "One"}}}),
            ),
            (
                "property",
                json!({"labels": {"en": {"language": "en", "value": "two"}}, "datatype": "string"}),
            ),
        ];
        let mut ids = Vec::new();
        for (kind, data) in made {
            let data = enc(&data.to_string());
            let form = format!("action=wbeditentity&new={kind}&data={data}&token={t}");
            let r = w.alice.api_post(&form).await;
            ids.push(
                r["entity"]["id"]
                    .as_str()
                    .unwrap_or_else(|| panic!("{r}"))
                    .to_string(),
            );
        }
        ids.extend(["mhc:Q1", "mhc:L1", "domain:example.org"].map(String::from));
        // What is not here yet is made by a statement about it.
        for id in &ids[2..] {
            let form = format!(
                "action=wbcreateclaim&entity={}&property={}&snaktype=somevalue&token={t}",
                enc(id),
                ids[1]
            );
            ok(&w.alice.api_post(&form).await);
        }
        for (ns, id) in ["Item", "Property", "Item", "Lexeme", "Domain"]
            .iter()
            .zip(&ids)
        {
            let own = id.trim_start_matches("domain:");
            w.begin(&format!("{ns}:{own}"), Some(id)).await;
        }
        w
    }

    /// An entity source, whose items are edited here (05 §6.2).
    async fn declare(&self) {
        source::run(source::SourceCommand::Add(source::Add {
            which: source::Which {
                at: source::At {
                    key_file: key_file(&self.database),
                    database: self.database.clone(),
                    tenant: TENANT.into(),
                },
                name: "mhc".into(),
                reason: "the talk pages of entities".into(),
            },
            label: "Miraheze Communities".into(),
            types: ["Q=item", "L=lexeme"].map(String::from).to_vec(),
            iri: "https://mhc.example/entity/{upstream_id}".into(),
            api: None,
            entity_data: None,
            revision_ids: false,
            licence: None,
            namespace: None,
            namespace_aliases: vec![],
        }))
        .await
        .expect("source add");
    }

    /// Alice begins a discussion on a page or an entity, and Carol answers it.
    async fn begin(&mut self, title: &str, entity: Option<&str>) {
        let of = "SELECT page_id FROM view.entity WHERE tenant = $1 AND id = $2";
        let page = match entity {
            Some(id) => {
                let row = self.db.query_one(of, &[&TENANT, &id]).await.unwrap();
                row.get::<_, i64>(0).cast_unsigned()
            }
            None => super::waits::page_id(&mut self.alice, title).await,
        };
        let word = format!("zz{}zz", title.to_lowercase().replace([':', '.', '/'], ""));
        let body = json!({"target": {"kind": "page", "id": page}, "token": self.token,
                          "subject": format!("About {word}"), "text": format!("It is {word}.")});
        let r = self.alice.rest("POST", "/thread", Some(body)).await;
        assert_eq!(r.status, StatusCode::CREATED, "{title}: {}", r.body);
        let thread = r.body["thread"].as_u64().unwrap();
        let path = format!("/thread/{thread}");
        let read = self.carol.rest("GET", &path, None).await.body;
        let token = self.carol.csrf().await;
        let body = json!({"text": format!("Is it {word}?"), "base": read["base"],
                          "inReplyTo": read["posts"][0]["id"], "token": token});
        let r = self
            .carol
            .rest("POST", &format!("{path}/post"), Some(body))
            .await;
        assert!(r.status.is_success(), "{title}: {}", r.body);
        let body = json!({"text": format!("Yes, {word}."), "inReplyTo": r.body["revid"],
                          "base": r.body["base"], "token": self.token});
        let r = self
            .alice
            .rest("POST", &format!("{path}/post"), Some(body))
            .await;
        assert!(r.status.is_success(), "{title}: {}", r.body);
        let form = format!("action=query&prop=info&pageids={thread}");
        let named = self.alice.api(&form).await["query"]["pages"][0]["title"].clone();
        self.all.push(About {
            title: title.to_string(),
            target: match entity {
                Some(id) => format!("entity/{id}"),
                None => format!("page/{page}"),
            },
            page,
            thread,
            talk: read["home"]["talk_page_id"].as_u64().unwrap(),
            named: named.as_str().unwrap().to_string(),
            word,
        });
        self.app.catch_up_async().await.expect("addressing");
        drain(&self.database).await;
    }

    async fn act(&mut self, form: &str) -> Value {
        let form = format!("{form}&token={}", enc(&self.token));
        self.alice.api_post(&form).await
    }

    async fn delete(&mut self, a: &About, more: &str) {
        let form = format!("action=delete&title={}&reason=Gone{more}", enc(&a.title));
        let r = self.act(&form).await;
        assert!(ok(&r)["delete"]["logid"].is_number(), "{r}");
    }

    async fn undelete(&mut self, title: &str) -> Value {
        let r = self
            .act(&format!("action=undelete&title={}", enc(title)))
            .await;
        assert!(r.get("error").is_none(), "{title}: {r}");
        r["undelete"].clone()
    }

    async fn acl(&mut self, method: &str, target: &str, mut body: Value) -> Reply {
        body["token"] = json!(self.token);
        self.alice
            .rest(method, &format!("/acl/{target}"), Some(body))
            .await
    }

    /// The ACL of a target as it is stored.
    async fn stored(&self, target: &str) -> Value {
        let of = "SELECT jsonb_build_object('read', restrictions->'read'->>'group', 'kind',
                         read_kind) || coalesce(extra, '{}') FROM view.acl WHERE tenant = $1 AND target = $2";
        let key = format!("acl:{}", target.replacen('/', ":", 1));
        let row = self.db.query_opt(of, &[&TENANT, &key]).await.unwrap();
        row.map_or(Value::Null, |r| r.get(0))
    }

    /// Where nobody in particular, and Carol, are told of each discussion, by what each is
    /// about. Both forms of the read model are asked: each list and each chain.
    async fn told(&mut self) -> BTreeMap<String, BTreeSet<String>> {
        let all = self.all.clone();
        let mut out = BTreeMap::new();
        for (who, c) in [("anyone", &mut self.anon), ("Carol", &mut self.carol)] {
            let lists = lists(c).await;
            for a in &all {
                let mut told: BTreeSet<String> = lists
                    .iter()
                    .filter(|(_, said)| said.contains(&a.word))
                    .map(|(list, _)| format!("{who}: {list}"))
                    .collect();
                for (place, path, said) in places(a) {
                    let r = match path.strip_prefix("/w/") {
                        Some(query) => c.api(query).await,
                        None => c.rest("GET", &path, None).await.body,
                    };
                    if r.to_string().to_lowercase().contains(&said) {
                        told.insert(format!("{who}: {place}"));
                    }
                }
                out.entry(a.title.clone())
                    .or_insert_with(BTreeSet::new)
                    .extend(told);
            }
        }
        for a in &all {
            for page in [a.thread, a.talk] {
                let refused = What::Page(page).refused(&self.db).await;
                let open = out[&a.title].contains("anyone: the thread");
                assert_eq!(!refused, open, "{}: the chain of {page}", a.title);
            }
        }
        out
    }

    /// Fails unless every discussion is told where the page's is, and that is everywhere
    /// (`open`) or nowhere.
    async fn check(&mut self, when: &str, open: bool) {
        let told = self.told().await;
        let page = &told["Help:Plain"];
        for (title, places) in &told {
            assert_eq!(places, page, "{when}: {title}");
        }
        if open {
            // Seven lists and eleven addresses; nobody in particular has no notifications.
            assert_eq!(page.len(), 2 * (7 + 11) - 1, "{when}: {page:?}");
        } else {
            assert_eq!(page.len(), 0, "{when}: {page:?}");
        }
        // Whoever reads what is deleted reads it still.
        for a in self.all.clone() {
            let path = format!("/thread/{}", a.thread);
            let r = self.alice.rest("GET", &path, None).await;
            assert_eq!(r.status, StatusCode::OK, "{when}: {}: {}", a.title, r.body);
        }
    }

    /// Erases an entity whole.
    async fn erase(&mut self, id: &str) {
        let log = partition_named(&self.db, "local").await;
        let body = asked(
            &self.token,
            Some(json!(["content", "comment", "attestation"])),
        );
        erased_by(&mut self.alice, log, &format!("/entity/{id}/erase"), body).await;
        drain(&self.database).await;
    }

    /// Merges an item into another, as an adopted history does.
    async fn merge(&self, item: &About, from: &str, to: &str) {
        use scatter_log::cbor::Value as Cbor;
        let local = partition_named(&self.db, "local").await;
        let store = self.app.store();
        let mut cx = scatter_projection::Backend::begin(store).await.unwrap();
        let draft = scatter_log::store::Draft {
            appended_at: triplespace_api_action::edit::now_micros(),
            payload_type: triplespace_projections::common::PAYLOAD_CHANGESET.into(),
            key: Some(from.into()),
            revid: None,
            logid: None,
            page_id: Some(item.page),
            body: scatter_log::body::Body::core(
                &Cbor::from_json(&json!({"op": "redirect", "from": from, "to": to})),
                &Cbor::text("Merged"),
                &Cbor::map(vec![(Cbor::text("actor"), Cbor::text("local:1"))]),
            )
            .unwrap(),
        };
        let none = scatter_projection::Budget::NONE;
        scatter_ingest::write::append_projected(
            store,
            self.app.pipeline(),
            &mut cx,
            local,
            draft,
            none,
        )
        .await
        .unwrap();
        scatter_projection::Backend::commit(store, cx)
            .await
            .unwrap();
        drain(&self.database).await;
        let row = "SELECT count(*) FROM view.entity WHERE tenant = $1 AND id = $2";
        let row = self.db.query_one(row, &[&TENANT, &from]).await.unwrap();
        assert_eq!(row.get::<_, i64>(0), 0, "an alias has no row");
    }

    /// The talk pages that are marked as deleted.
    async fn marked(&self) -> BTreeSet<u64> {
        let of = "SELECT page_id::text FROM view.page WHERE tenant = $1 AND deleted
                   UNION SELECT id FROM view.gone WHERE tenant = $1 AND kind = 2 AND deleted";
        let rows = self.db.query(of, &[&TENANT]).await.unwrap();
        let marked: BTreeSet<u64> = rows
            .iter()
            .map(|r| r.get::<_, String>(0).parse().unwrap())
            .collect();
        self.all
            .iter()
            .map(|a| a.talk)
            .filter(|t| marked.contains(t))
            .collect()
    }
}

/// What each list says to a reader, in lower case.
async fn lists(c: &mut Client) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    for (list, query) in [
        (
            "recent changes",
            "list=recentchanges&rclimit=500&rcprop=title%7Ccomment%7Cids",
        ),
        (
            "contributions",
            "list=usercontribs&ucuser=Carol&uclimit=500&ucprop=title%7Ccomment",
        ),
        (
            "the log",
            "list=logevents&lelimit=500&leprop=title%7Ccomment%7Cdetails",
        ),
        ("all pages", "list=allpages&aplimit=500&apnamespace=214"),
        (
            "notifications",
            "meta=notifications&notprop=list%7Ccount&notlimit=50",
        ),
    ] {
        let r = c.api(&format!("action=query&{query}")).await;
        out.push((list, r.to_string().to_lowercase()));
    }
    let r = c.rest("GET", "/activity?limit=500", None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    out.push(("activity", r.body.to_string().to_lowercase()));
    let rows = Value::from(streamed(c).await);
    out.push(("the stream", rows.to_string().to_lowercase()));
    out
}

/// Where a discussion is read by its own address, and what it says there.
fn places(a: &About) -> Vec<(&'static str, String, String)> {
    let About { thread, talk, .. } = a;
    let revisions = "action=query&prop=revisions&rvlimit=50&rvslots=main&rvprop=content";
    let mut out: Vec<(&'static str, String, String)> = [
        ("the thread", format!("/thread/{thread}")),
        ("the talk page's threads", format!("/page/{talk}/threads")),
        ("its activity", format!("/activity?target=page%3A{thread}")),
        ("its revisions", format!("/w/{revisions}&pageids={thread}")),
        (
            "the talk page's revisions",
            format!("/w/{revisions}&pageids={talk}"),
        ),
        ("it drawn", format!("/w/action=parse&pageid={thread}")),
        (
            "the talk page drawn",
            format!("/w/action=parse&pageid={talk}"),
        ),
        (
            "its XML export",
            format!("/w/action=query&export=1&pageids={thread}"),
        ),
    ]
    .into_iter()
    .map(|(place, path)| (place, path, a.word.clone()))
    .collect();
    for (place, list) in [
        ("a search", "search&srnamespace=*&srsearch"),
        (
            "a search by prefix",
            "prefixsearch&psnamespace=214&pssearch",
        ),
    ] {
        let path = format!("/w/action=query&list={list}={}", enc(&a.named));
        out.push((place, path, a.word.clone()));
    }
    // By the talk page's title, where it leads there, and else by the thread's.
    let title = if a.title.contains("mhc:") {
        a.named.clone()
    } else {
        a.talk_title()
    };
    let path = format!("/w/action=query&list=logevents&letitle={}", enc(&title));
    out.push(("its log", path, a.word.clone()));
    out
}

/// 09 §4.4, §5.5, §6.2 (0023 A35): the talk page of an entity goes with it where the deletion
/// says so, for an item, a property, an item and a lexeme of a source, and a keyed entity: each
/// discussion is told nowhere that a page's is not, live and after a rebuild. It comes back
/// with the entity, and one that was deleted without it is read all along.
#[tokio::test(flavor = "multi_thread")]
async fn a_deletion_takes_the_talk_page_of_an_entity() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let mut w = Wiki::with_all("entitytalk").await;
    w.check("before", true).await;
    for a in w.all.clone() {
        w.delete(&a, "").await;
    }
    for a in w.all.clone() {
        let path = format!("/thread/{}", a.thread);
        let r = w.anon.rest("GET", &path, None).await;
        assert_eq!(r.status, StatusCode::OK, "without: {}: {}", a.title, r.body);
        w.undelete(&a.title).await;
    }
    for a in w.all.clone() {
        w.delete(&a, "&deletetalk=1").await;
    }
    w.check("deleted", false).await;
    let talks: BTreeSet<u64> = w.all.iter().map(|a| a.talk).collect();
    assert_eq!(w.marked().await, talks);
    drain(&w.database).await;
    rebuilds_alike(&w.database).await;
    w.check("deleted, rebuilt", false).await;
    // A talk page that its subject took stays deleted whatever else is written of it, and
    // whatever else is written of its subject.
    for a in w.all.clone() {
        let body = json!({"restrictions": {"edit": {"group": "sysop"}}});
        let r = w.acl("PUT", &format!("page/{}", a.talk), body).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    }
    w.check("protected", false).await;
    assert_eq!(w.marked().await, talks, "protected");
    for a in w.all.clone() {
        let r = w
            .acl("DELETE", &format!("page/{}", a.talk), json!({}))
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        if a.target.starts_with("entity/") {
            let form = format!(
                "action=protect&title={}&protections=edit%3Dsysop",
                enc(&a.title)
            );
            ok(&w.act(&form).await);
        }
    }
    w.check("lifted", false).await;
    assert_eq!(w.marked().await, talks, "lifted");
    for a in w.all.clone() {
        w.undelete(&a.title).await;
    }
    w.check("undeleted", true).await;
    assert_eq!(w.marked().await, BTreeSet::new());
    drain(&w.database).await;
    rebuilds_alike(&w.database).await;
    w.check("undeleted, rebuilt", true).await;
}

/// 09 §5.2, §6.2 (0023 A35; 0056 A24): a confidential restriction that took the talk page of
/// an entity keeps it through a deletion, which took it too or did not, and is as it was once
/// the entity is undeleted, as a page's is. It hides the talk page from a sysop outside its
/// group as it hides the entity: as if neither were there.
#[tokio::test(flavor = "multi_thread")]
async fn a_restriction_keeps_the_talk_page_of_an_entity_through_a_deletion() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let mut w = Wiki::with_all("entitytalkkept").await;
    let mut bob = account(&w.alice.router, "Bob", "bob-secret-1234").await;
    grant(&w.app, "Bob", "sysop").await;
    let absent = async |w: &Wiki, bob: &mut Client, when: &str| {
        for a in &w.all {
            for page in [
                format!("/thread/{}", a.thread),
                format!("/page/{}/threads", a.talk),
            ] {
                let r = bob.rest("GET", &page, None).await;
                assert_eq!(
                    r.status,
                    StatusCode::NOT_FOUND,
                    "{when}: {}: {}",
                    a.title,
                    r.body
                );
            }
        }
    };
    let confidential = json!({"read": "board", "kind": "confidential", "talk": true});
    for a in w.all.clone() {
        let body = json!({"restrictions": {"read": {"group": "board"}}, "talk": true});
        let r = w.acl("PUT", &a.target, body).await;
        assert_eq!(r.status, StatusCode::OK, "{}: {}", a.title, r.body);
        assert_eq!(w.stored(&a.target).await, confidential, "{}", a.title);
    }
    w.check("confidential", false).await;
    absent(&w, &mut bob, "confidential").await;
    for (more, when) in [("", "deleted without"), ("&deletetalk=1", "deleted with")] {
        for a in w.all.clone() {
            w.delete(&a, more).await;
            let stored = w.stored(&a.target).await;
            assert_eq!(stored["kind"], "moderation", "{when}: {stored}");
            assert_eq!(stored["talk"] == true, !more.is_empty(), "{when}: {stored}");
            assert_eq!(stored["confidential_talk"], true, "{when}: {stored}");
        }
        w.check(when, false).await;
        absent(&w, &mut bob, when).await;
        drain(&w.database).await;
        rebuilds_alike(&w.database).await;
        w.check(when, false).await;
        for a in w.all.clone() {
            w.undelete(&a.title).await;
            assert_eq!(
                w.stored(&a.target).await,
                confidential,
                "{when}: {}",
                a.title
            );
        }
        assert_eq!(w.marked().await, BTreeSet::new(), "{when}");
        w.check("undeleted", false).await;
        absent(&w, &mut bob, "undeleted").await;
    }
    for a in w.all.clone() {
        let r = w.acl("DELETE", &a.target, json!({})).await;
        assert_eq!(r.status, StatusCode::OK, "{}: {}", a.title, r.body);
    }
    w.check("lifted", true).await;
}

/// 09 §5.5 (0056 A29; 0023 A35): the talk page of an entity is a target of the deletion too.
/// One that the caller may not know of is left as it is, and nothing says so; one that keeps
/// `delete` from the caller refuses the request.
#[tokio::test(flavor = "multi_thread")]
async fn an_entitys_talk_page_is_deleted_by_who_may_delete_it() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let mut w = Wiki::new("entitytalkwho").await;
    let t = enc(&w.token);
    a_page(&mut w.alice, &w.token, "Help:Plain").await;
    w.begin("Help:Plain", None).await;
    let id = item(&mut w.alice, "one", &t).await;
    w.begin(&format!("Item:{id}"), Some(&id)).await;
    let mut bob = account(&w.alice.router, "Bob", "bob-secret-1234").await;
    grant(&w.app, "Bob", "sysop").await;
    let bt = enc(&bob.csrf().await);
    for a in w.all.clone() {
        let talk = format!("page/{}", a.talk);
        let form = format!(
            "action=delete&title={}&deletetalk=1&reason=Gone&token={bt}",
            enc(&a.title)
        );
        let body = json!({"restrictions": {"delete": {"group": "board"}}});
        let r = w.acl("PUT", &talk, body).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        let r = bob.api_post(&form).await;
        assert!(r["error"]["code"].is_string(), "{}: {r}", a.title);
        assert_eq!(w.stored(&a.target).await, Value::Null, "{}", a.title);

        let body = json!({"restrictions": {"read": {"group": "board"}}});
        let r = w.acl("PUT", &talk, body).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        let r = bob.api_post(&form).await;
        assert!(ok(&r)["delete"]["logid"].is_number(), "{}: {r}", a.title);
        let stored = w.stored(&a.target).await;
        assert!(stored.get("talk").is_none(), "{}: {stored}", a.title);
        // Whoever reads it reads it, and nobody in particular is told of it.
        let path = format!("/thread/{}", a.thread);
        let r = w.alice.rest("GET", &path, None).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        for c in [&mut bob, &mut w.anon] {
            let r = c.rest("GET", &path, None).await;
            assert_eq!(r.status, StatusCode::NOT_FOUND, "{}: {}", a.title, r.body);
        }
    }
    assert_eq!(w.marked().await, BTreeSet::new());
}

/// 09 §3.2, §5.5 (0023 A35): a group whose rights are within the namespace of the subject
/// takes the talk page with it, an item's as a page's, though the talk page is in another.
#[tokio::test(flavor = "multi_thread")]
async fn a_group_within_a_namespace_deletes_the_talk_pages_of_what_is_in_it() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let mut w = Wiki::new("entitytalkwithin").await;
    let t = enc(&w.token);
    a_page(&mut w.alice, &w.token, "Help:Plain").await;
    w.begin("Help:Plain", None).await;
    let id = item(&mut w.alice, "one", &t).await;
    w.begin(&format!("Item:{id}"), Some(&id)).await;
    let mut bob = account(&w.alice.router, "Bob", "bob-secret-1234").await;
    let body = json!({"permissions": ["delete"], "token": w.token,
                      "within": ["namespace:12", "namespace:120"]});
    let r = w.alice.rest("PUT", "/group/curators", Some(body)).await;
    assert!(r.status.is_success(), "{}", r.body);
    grant(&w.app, "Bob", "curators").await;
    let bt = enc(&bob.csrf().await);
    for a in w.all.clone() {
        let form = format!("&deletetalk=1&reason=Gone&token={bt}");
        let r = bob
            .api_post(&format!("action=delete&title={}{form}", enc(&a.title)))
            .await;
        assert!(ok(&r)["delete"]["logid"].is_number(), "{}: {r}", a.title);
        let stored = w.stored(&a.target).await;
        assert_eq!(stored["talk"], true, "{}: {stored}", a.title);
    }
    w.check("deleted within", false).await;
}

/// 09 §6.1, §8.6 (0023 A35; 0047 §7): a batch of deletions taken back brings back the talk
/// pages of entities that it took, and the confidential restriction that covered one; and
/// Nuke takes the talk page of an item it deletes, and its revert gives it back.
#[tokio::test(flavor = "multi_thread")]
async fn a_job_takes_and_gives_back_the_talk_page_of_an_entity() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let mut w = Wiki::new("entitytalkjobs").await;
    let t = enc(&w.token);
    a_page(&mut w.alice, &w.token, "Help:Plain").await;
    w.begin("Help:Plain", None).await;
    let id = item(&mut w.alice, "one", &t).await;
    w.begin(&format!("Item:{id}"), Some(&id)).await;
    let form = "action=delete&deletetalk=1&reason=Gone&batch=sweep";
    let mut batch = 0;
    for a in w.all.clone() {
        let r = w.act(&format!("{form}&title={}", enc(&a.title))).await;
        batch = ok(&r)["batch"].as_u64().unwrap_or_else(|| panic!("{r}"));
    }
    w.check("a batch", false).await;
    let revert = ask_revert(&mut w.alice, &w.token, batch).await;
    run_job(&w.app).await;
    assert_eq!(reverted(&mut w.alice, revert).await, (2, Vec::new()));
    w.check("the batch taken back", true).await;
    for a in w.all.clone() {
        assert_eq!(w.stored(&a.target).await, Value::Null, "{}", a.title);
    }

    // Confidential, with the talk page.
    let form = "action=delete&deletetalk=1&reason=Gone&batch=second";
    for a in w.all.clone() {
        let body = json!({"restrictions": {"read": {"group": "board"}}, "talk": true});
        let r = w.acl("PUT", &a.target, body).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        let r = w.act(&format!("{form}&title={}", enc(&a.title))).await;
        batch = ok(&r)["batch"].as_u64().unwrap_or_else(|| panic!("{r}"));
    }
    let revert = ask_revert(&mut w.alice, &w.token, batch).await;
    run_job(&w.app).await;
    assert_eq!(reverted(&mut w.alice, revert).await, (2, Vec::new()));
    w.check("confidential still", false).await;
    for a in w.all.clone() {
        let confidential = json!({"read": "board", "kind": "confidential", "talk": true});
        assert_eq!(w.stored(&a.target).await, confidential, "{}", a.title);
        let r = w.acl("DELETE", &a.target, json!({})).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    }
    w.check("lifted", true).await;

    // What one account made, with discussions others began there.
    w.all.clear();
    let mut nell = account(&w.alice.router, "Nell", "nell-secret-1234").await;
    let nt = nell.csrf().await;
    a_page(&mut nell, &nt, "Help:Plain two").await;
    let id = item(&mut nell, "two", &enc(&nt)).await;
    w.begin("Help:Plain two", None).await;
    w.begin(&format!("Item:{id}"), Some(&id)).await;
    for (deletetalk, open) in [(false, true), (true, false)] {
        let body = json!({"target": "Nell", "reason": "Spam", "deletetalk": deletetalk,
                          "token": w.token});
        let r = w.alice.rest("POST", "/nuke", Some(body)).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        let job = r.body["job"].as_u64().expect("a job");
        run_job(&w.app).await;
        let path = format!("/wiki/Item:{id}");
        assert_eq!(
            w.stored(&format!("entity/{id}")).await["kind"],
            "moderation",
            "{path}"
        );
        for a in w.all.clone() {
            let r = w
                .anon
                .rest("GET", &format!("/thread/{}", a.thread), None)
                .await;
            assert_eq!(r.status == StatusCode::OK, open, "{}: {}", a.title, r.body);
        }
        let marked = w.marked().await.len();
        assert_eq!(marked, if open { 0 } else { 2 });
        let revert = ask_revert(&mut w.alice, &w.token, job).await;
        run_job(&w.app).await;
        assert_eq!(reverted(&mut w.alice, revert).await, (2, Vec::new()));
        assert_eq!(w.marked().await, BTreeSet::new());
        for a in w.all.clone() {
            let r = w
                .anon
                .rest("GET", &format!("/thread/{}", a.thread), None)
                .await;
            assert_eq!(r.status, StatusCode::OK, "{}: {}", a.title, r.body);
        }
    }
    drain(&w.database).await;
    rebuilds_alike(&w.database).await;
}

/// 09 §4.4, §6.6 (0023 A35; 0126 A85): the discussion on an entity that was deleted with its
/// talk page stays where it is once the entity is erased whole, and so does one that a
/// confidential restriction took; live and after a rebuild. The talk page can be undeleted
/// by itself.
#[tokio::test(flavor = "multi_thread")]
async fn an_erased_entitys_talk_page_stays_as_hidden_as_it_was() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let mut w = Wiki::with_all("entitytalkgone").await;
    w.all.remove(0);
    // A keyed entity is not erased by subject yet.
    w.all.pop();
    let entities = w.all.clone();
    let (removed, closed) = entities.split_at(3);
    for a in removed {
        w.delete(a, "&deletetalk=1").await;
    }
    for a in closed {
        let body = json!({"restrictions": {"read": {"group": "board"}}, "talk": true});
        let r = w.acl("PUT", &a.target, body).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    }
    for a in &entities {
        w.erase(a.target.trim_start_matches("entity/")).await;
    }
    let taken: BTreeSet<u64> = removed.iter().map(|a| a.talk).collect();
    for rebuilt in [false, true] {
        if rebuilt {
            rebuilds_alike(&w.database).await;
        }
        for (title, places) in w.told().await {
            assert_eq!(places.len(), 0, "{title}: {places:?}");
        }
        assert_eq!(w.marked().await, taken);
    }
    for a in removed {
        ok(&w.act(&format!("action=undelete{}", a.talk_named())).await);
    }
    for a in closed {
        let r = w.acl("DELETE", &a.target, json!({})).await;
        assert_eq!(r.status, StatusCode::OK, "{}: {}", a.title, r.body);
    }
    for rebuilt in [false, true] {
        if rebuilt {
            drain(&w.database).await;
            rebuilds_alike(&w.database).await;
        }
        for (title, places) in w.told().await {
            assert!(places.contains("anyone: the thread"), "{title}: {places:?}");
        }
        assert_eq!(w.marked().await, BTreeSet::new());
    }
}

/// 04 §4.1 (0004 A30); 09 §4.4 (0023 A35): an item that is merged into another is an alias
/// with no row of its own, and the discussion about it is as hidden as it was, by the ACL
/// that took it, until that is lifted.
#[tokio::test(flavor = "multi_thread")]
async fn a_merged_items_talk_page_stays_as_hidden_as_it_was() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let mut w = Wiki::with_all("entitytalkmerged").await;
    w.all.truncate(2);
    let item = w.all[1].clone();
    let id = item.target.trim_start_matches("entity/").to_string();
    let data = enc(&json!({"labels": {"en": {"language": "en", "value": "Kept"}}}).to_string());
    let r = w
        .act(&format!("action=wbeditentity&new=item&data={data}"))
        .await;
    let kept = r["entity"]["id"].as_str().unwrap().to_string();
    for a in w.all.clone() {
        let body = json!({"restrictions": {"read": {"group": "board"}}, "talk": true});
        let r = w.acl("PUT", &a.target, body).await;
        assert_eq!(r.status, StatusCode::OK, "{}: {}", a.title, r.body);
    }
    w.check("confidential", false).await;
    w.merge(&item, &id, &kept).await;
    w.check("merged", false).await;
    rebuilds_alike(&w.database).await;
    w.check("merged and rebuilt", false).await;
    for a in w.all.clone() {
        let r = w.acl("DELETE", &a.target, json!({})).await;
        assert_eq!(r.status, StatusCode::OK, "{}: {}", a.title, r.body);
    }
    let told = w.told().await;
    assert!(told[&item.title].contains("anyone: the thread"), "{told:?}");
}

/// 09 §4.4 (0023 A35): the talk page of an entity that was deleted with it before the read
/// model took the record at its word is hidden once the instance is upgraded, as a rebuild
/// has it, whether the entity stands or was erased since.
#[tokio::test(flavor = "multi_thread")]
async fn an_upgrade_hides_what_an_older_deletion_asked_for() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let mut w = Wiki::with_all("entitytalkolder").await;
    for a in w.all.clone() {
        w.delete(&a, "&deletetalk=1").await;
    }
    for a in w.all.clone().iter().skip(1).step_by(2).take(2) {
        w.erase(a.target.trim_start_matches("entity/")).await;
    }
    drain(&w.database).await;
    let talks: BTreeSet<u64> = w.all.iter().map(|a| a.talk).collect();
    // As an older server left them: the page's alone is marked.
    let plain = w.all[0].talk.cast_signed();
    for older in [
        "UPDATE view.page SET deleted = false WHERE page_id = ANY($1)",
        "UPDATE view.gone SET deleted = false WHERE kind = 2 AND id = ANY($1::bigint[]::text[])",
    ] {
        let others: Vec<i64> = talks.iter().map(|t| t.cast_signed()).collect();
        let others: Vec<i64> = others.into_iter().filter(|t| *t != plain).collect();
        w.db.execute(older, &[&others]).await.unwrap();
    }
    assert_eq!(w.marked().await, BTreeSet::from([plain.cast_unsigned()]));
    let epoch = async |db: &tokio_postgres::Client| -> i64 {
        let of = "SELECT coalesce(max(epoch), 0)::bigint FROM ops.export_epoch WHERE tenant = $1";
        db.query_one(of, &[&TENANT]).await.unwrap().get(0)
    };
    let before = epoch(&w.db).await;
    // Twice, since it may run again.
    for _ in 0..2 {
        let ran = "DELETE FROM ops.migration WHERE name = $1";
        w.db.execute(ran, &[&MIGRATION]).await.unwrap();
        let mut client = direct(&w.database).await;
        let applied = triplespace_db::migrator().apply(&mut client).await;
        let ours = ("triplespace-db".to_string(), MIGRATION.to_string());
        assert_eq!(applied.expect("the migration").applied, [ours]);
        assert_eq!(w.marked().await, talks);
    }
    assert!(
        epoch(&w.db).await > before,
        "the kept exports are made again"
    );
    drain(&w.database).await;
    rebuilds_alike(&w.database).await;
    w.check("upgraded", false).await;
}

/// 09 §6.2 (0023 A36): a deleted talk page comes back with its threads, by `title` or by
/// `pageid`, whether its own deletion took it, its subject's, a page's or an entity's, or
/// both, and a subject that was deleted stays so. The answer is an undeletion's, with the
/// revisions of its threads for its own. It comes back whole or not at all.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn a_deleted_talk_page_is_undeleted_whatever_took_it() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let mut w = Wiki::with_all("talkundeleted").await;
    for a in w.all.clone() {
        let form = format!("action=delete&pageid={}&reason=Off+topic", a.talk);
        ok(&w.act(&form).await);
    }
    w.check("deleted by themselves", false).await;
    for a in w.all.clone() {
        let title = a.talk_title();
        // Its revisions are its threads', three here, as the deleted ones are listed.
        let of = "SELECT revid FROM view.post WHERE thread_id = $1 ORDER BY revid DESC";
        let rows = w.db.query(of, &[&a.thread.cast_signed()]).await.unwrap();
        let revs: Vec<u64> = rows
            .iter()
            .map(|r| r.get::<_, i64>(0).cast_unsigned())
            .collect();
        assert_eq!(revs.len(), 3, "{title}");
        if a.talk_named().starts_with("&title") {
            let list = "action=query&prop=deletedrevisions&drvprop=ids&drvlimit=50&titles=";
            let r = w.alice.api(&format!("{list}{}", enc(&title))).await;
            let listed = &r["query"]["pages"][0]["deletedrevisions"];
            let listed = listed.as_array().unwrap_or_else(|| panic!("{title}: {r}"));
            let listed: Vec<u64> = listed
                .iter()
                .map(|r| r["revid"].as_u64().unwrap())
                .collect();
            assert_eq!(listed, revs, "{title}");
        }
        // Without the right, and in part.
        let token = enc(&w.carol.csrf().await);
        let form = format!("action=undelete{}", a.talk_named());
        let r = w.carol.api_post(&format!("{form}&token={token}")).await;
        assert_eq!(r["error"]["code"], "permissiondenied", "{title}: {r}");
        for part in [format!("{}", revs[0]), format!("{}%7C{}", revs[0], revs[1])] {
            let r = w.act(&format!("{form}&revisions={part}")).await;
            assert_eq!(r["error"]["code"], "cantundelete", "{title}: {r}");
        }
        let all = revs.iter().map(u64::to_string).collect::<Vec<_>>();
        let named = if a.target.starts_with("page/") {
            form
        } else {
            format!("{form}&revisions={}", all.join("%7C"))
        };
        let r = w.act(&format!("{named}&reason=On+topic")).await;
        let expected = json!({"title": title, "pageid": a.talk, "revisions": 3, "fileversions": 0,
                              "reason": "On topic", "ts-kept": []});
        assert_eq!(ok(&r)["undelete"], expected, "{r}");
        let r = w.act(&format!("action=undelete{}", a.talk_named())).await;
        assert_eq!(r["error"]["code"], "cantundelete", "{title}, twice: {r}");
    }
    w.check("undeleted", true).await;
    assert_eq!(w.marked().await, BTreeSet::new());

    // Taken by its subject's deletion, and by both its own and its subject's.
    for both in [false, true] {
        for a in w.all.clone() {
            if both {
                let form = format!("action=delete&pageid={}", a.talk);
                ok(&w.act(&form).await);
            }
            w.delete(&a, "&deletetalk=1").await;
        }
        w.check("taken", false).await;
        for (n, a) in w.all.clone().into_iter().enumerate() {
            let r = if n % 2 == 0 {
                let r = w.act(&format!("action=undelete{}", a.talk_named())).await;
                ok(&r)["undelete"].clone()
            } else {
                // With no title to name it by.
                let r = w.act(&format!("action=undelete&pageid={}", a.talk)).await;
                ok(&r)["undelete"].clone()
            };
            assert_eq!(r["title"], a.talk_title(), "{r}");
            assert_eq!(r["revisions"], 3, "{r}");
            let stored = w.stored(&a.target).await;
            assert_eq!(stored["kind"], "moderation", "{}: {stored}", a.title);
            assert!(stored.get("talk").is_none(), "{}: {stored}", a.title);
            // The deletion of the subject is the last one of it still.
            let form = "action=query&list=logevents&letype=delete&lelimit=1&leprop=type%7Ccomment";
            let r = w
                .alice
                .api(&format!("{form}&letitle={}", enc(&a.title)))
                .await;
            let event = &r["query"]["logevents"][0];
            assert_eq!(event["action"], "delete", "{r}");
            let why = event["comment"].as_str().unwrap();
            assert!(why.ends_with("Gone"), "{r}");
        }
        w.check("given back", true).await;
        assert_eq!(w.marked().await, BTreeSet::new());
        drain(&w.database).await;
        rebuilds_alike(&w.database).await;
        w.check("given back, rebuilt", true).await;
        for a in w.all.clone() {
            w.undelete(&a.title).await;
            assert_eq!(w.stored(&a.target).await, Value::Null, "{}", a.title);
        }
        w.check("as before", true).await;
    }

    // Its subject deleted alone, and after it: the one undeletion leaves the other.
    for a in w.all.clone() {
        ok(&w.act(&format!("action=delete&pageid={}", a.talk)).await);
        w.delete(&a, "").await;
        ok(&w.act(&format!("action=undelete{}", a.talk_named())).await);
        assert_eq!(
            w.stored(&a.target).await["kind"],
            "moderation",
            "{}",
            a.title
        );
    }
    w.check("its subject deleted since", true).await;
}

/// 09 §5.3, §6.2 (0023 A36): a talk page that a confidential page's deletion took is undeleted
/// by who reads the page, and is then as confidential as it was; to anyone else there is
/// nothing to undelete, and nothing says that the page is there. One that a restriction of its
/// own protects keeps that.
#[tokio::test(flavor = "multi_thread")]
async fn a_talk_page_is_undeleted_as_confidential_as_it_was() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let mut w = Wiki::new("talkundeletedwho").await;
    let t = enc(&w.token);
    a_page(&mut w.alice, &w.token, "Help:Plain").await;
    w.begin("Help:Plain", None).await;
    let id = item(&mut w.alice, "one", &t).await;
    w.begin(&format!("Item:{id}"), Some(&id)).await;
    let mut bob = account(&w.alice.router, "Bob", "bob-secret-1234").await;
    grant(&w.app, "Bob", "sysop").await;
    let bt = enc(&bob.csrf().await);
    for a in w.all.clone() {
        let undelete = format!("action=undelete&title={}&token={bt}", enc(&a.talk_title()));
        let none = format!("action=undelete&title=Help+talk:None&token={bt}");
        let none = bob.api_post(&none).await["error"].clone();
        let edit = json!({"restrictions": {"edit": {"group": "sysop"}}});
        let r = w.acl("PUT", &format!("page/{}", a.talk), edit).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        for talk in [true, false] {
            let body = json!({"restrictions": {"read": {"group": "board"}}, "talk": talk});
            let r = w.acl("PUT", &a.target, body).await;
            assert_eq!(r.status, StatusCode::OK, "{}", r.body);
            w.delete(&a, "&deletetalk=1").await;
            let r = bob.api_post(&undelete).await;
            assert_eq!(r["error"], none, "{}, talk {talk}: {r}", a.title);
            w.undelete(&a.talk_title()).await;
            let stored = w.stored(&a.target).await;
            assert_eq!(stored["kind"], "moderation", "{stored}");
            let path = format!("/thread/{}", a.thread);
            for c in [&mut bob, &mut w.anon] {
                let r = c.rest("GET", &path, None).await;
                assert_eq!(r.status == StatusCode::OK, !talk, "{}: {}", a.title, r.body);
            }
            w.undelete(&a.title).await;
            let stored = w.stored(&a.target).await;
            assert_eq!(stored["kind"], "confidential", "{stored}");
            assert_eq!(stored["talk"] == true, talk, "{stored}");
            let own = w.acl("GET", &format!("page/{}", a.talk), json!({})).await;
            assert_eq!(own.status, StatusCode::OK, "{}", own.body);
            assert_eq!(
                own.body["acl"]["restrictions"]["edit"]["group"], "sysop",
                "{}",
                own.body
            );
        }
    }
}

/// 09 §6.2, §6.6 (0023 A36; 0126 A85): a deleted talk page whose page was erased whole has no
/// title to be named by, and is undeleted by `pageid`, live and after a rebuild. So are a
/// user's talk page and a board by their titles, and no page that stands.
#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_talk_page_without_a_title_is_undeleted_by_its_id() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let mut w = Wiki::new("talkundeletedid").await;
    for title in [
        "Project:Own",
        "Project:Taken",
        "Project:Both",
        "Project:Stands",
    ] {
        a_page(&mut w.alice, &w.token, title).await;
        w.begin(title, None).await;
    }
    let [own, taken, both, stands] = w.all.clone().try_into().unwrap();
    for a in [&own, &both] {
        ok(&w.act(&format!("action=delete&pageid={}", a.talk)).await);
    }
    for a in [&taken, &both] {
        w.delete(a, "&deletetalk=1").await;
    }
    let pages = partition_named(&w.db, "pages").await;
    for a in [&own, &taken, &both, &stands] {
        let body = asked(&w.token, Some(json!(super::gone::ALL)));
        erased_by(
            &mut w.alice,
            pages,
            &format!("/page/{}/erase", a.page),
            body,
        )
        .await;
    }
    drain(&w.database).await;
    rebuilds_alike(&w.database).await;
    for a in [&own, &taken, &both] {
        let r = w
            .act(&format!("action=undelete&title={}", enc(&a.talk_title())))
            .await;
        assert_eq!(r["error"]["code"], "cantundelete", "{r}");
        let carols = enc(&w.carol.csrf().await);
        let form = format!("action=undelete&pageid={}", a.talk);
        let r = w.carol.api_post(&format!("{form}&token={carols}")).await;
        assert_eq!(r["error"]["code"], "permissiondenied", "{r}");
        let r = w.act(&form).await;
        let expected = json!({"pageid": a.talk, "revisions": 3, "fileversions": 0, "reason": "",
                              "ts-kept": []});
        assert_eq!(ok(&r)["undelete"], expected, "{r}");
        let r = w.act(&form).await;
        assert_eq!(r["error"]["code"], "cantundelete", "twice: {r}");
        let r = w
            .anon
            .rest("GET", &format!("/thread/{}", a.thread), None)
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    }
    for id in [stands.talk, stands.thread, stands.page, 999_999] {
        let r = w.act(&format!("action=undelete&pageid={id}")).await;
        assert_eq!(r["error"]["code"], "cantundelete", "{id}: {r}");
    }
    assert_eq!(w.marked().await, BTreeSet::new());
    drain(&w.database).await;
    rebuilds_alike(&w.database).await;

    // A user's talk page, and a board, which is its own.
    super::moves::save(&mut w.alice, &w.token, "Board:Here", "{}").await;
    let board = super::waits::page_id(&mut w.alice, "Board:Here").await;
    for (title, target) in [
        ("User talk:Carol", json!({"kind": "actor", "name": "Carol"})),
        ("Board:Here", json!({"kind": "page", "id": board})),
    ] {
        let (thread, home) = a_thread_on(&mut w.alice, &w.token, target).await;
        let path = format!("/thread/{thread}");
        ok(&w.act(&format!("action=delete&title={}", enc(title))).await);
        let r = w.anon.rest("GET", &path, None).await;
        assert_eq!(r.status, StatusCode::GONE, "{title}: {}", r.body);
        let r = w.undelete(title).await;
        assert_eq!(
            (&r["title"], &r["pageid"]),
            (&json!(title), &json!(home)),
            "{r}"
        );
        assert_eq!(r["revisions"], 1, "{r}");
        let r = w.anon.rest("GET", &path, None).await;
        assert_eq!(r.status, StatusCode::OK, "{title}: {}", r.body);
    }
}
