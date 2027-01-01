//! An entity of an entity source that was edited here is of the type its source declares
//! (05 §6.2; 0078 A13), however it came to be, and a restriction on that type's namespace
//! hides it as it hides the wiki's own (09 §4.4): in both forms of the read model, in every
//! list, after it was erased whole, and on an instance that wrote it with the source's name
//! for its type.

use std::collections::{BTreeMap, BTreeSet};

use triplespace_cli::source;
use triplespace_projections::acl_read::{
    ENTITY_NAMESPACES, Held, Hidden, entity_namespace, of_type, row_of_type,
};

use super::erasure::{drain, erase, partition_named, rebuilds_alike, record_of};
use super::erasure_basis::{Old, asked, erased_as_before, erased_by, under};
use super::gone::{a_board_group, board_only, unhurried};
use super::marker::{LOADED, LOADED_OPEN, bind, load_from_source, loaded_source, updates_on};
use super::*;

/// The source of these tests, beside the loaded `lb`: nothing of it is mirrored. It gives
/// its items two prefixes, one of them no letter of an item's here, and has a type with no
/// namespace of its own.
const TYPES: [&str; 6] = [
    "Q=item",
    "P=property",
    "L=lexeme",
    "X=item",
    "Y=property",
    "M=mediainfo",
];

async fn declare(database: &str) {
    source::run(source::SourceCommand::Add(source::Add {
        which: which(database),
        label: "Miraheze Communities".into(),
        types: TYPES.map(str::to_string).to_vec(),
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

fn which(database: &str) -> source::Which {
    source::Which {
        at: source::At {
            key_file: key_file(database),
            database: database.to_string(),
            tenant: TENANT.into(),
        },
        name: "mhc".into(),
        reason: "the source types tests".into(),
    }
}

/// Labels an entity, which for an ID nothing holds is its first edit; the revision.
async fn label(c: &mut Client, token: &str, id: &str, text: &str) -> u64 {
    let data = json!({"labels": {"en": {"language": "en", "value": text}}}).to_string();
    let r = c
        .api_post(&format!(
            "action=wbeditentity&id={}&data={}&summary={}&token={}",
            enc(id),
            enc(&data),
            enc(&format!("{text} said")),
            enc(token)
        ))
        .await;
    r["entity"]["lastrevid"]
        .as_u64()
        .unwrap_or_else(|| panic!("{id}: {r}"))
}

/// A new property of a data type.
async fn a_property(c: &mut Client, token: &str, datatype: &str) -> String {
    let labels = json!({"en": {"language": "en", "value": "related"}});
    let data = json!({"labels": labels, "datatype": datatype}).to_string();
    let r = c
        .api_post(&format!(
            "action=wbeditentity&new=property&data={}&token={token}",
            enc(&data)
        ))
        .await;
    r["entity"]["id"].as_str().expect("a property").to_string()
}

/// The type of each entity whose ID has a colon or is a provider's, by its row.
async fn types(db: &tokio_postgres::Client) -> BTreeMap<String, String> {
    db.query(
        "SELECT id, type FROM view.entity WHERE tenant = $1 AND id LIKE '%:%'",
        &[&TENANT],
    )
    .await
    .unwrap()
    .iter()
    .map(|r| (r.get(0), r.get(1)))
    .collect()
}

/// Each entity's type as `wbgetentities` and its JSON export give it.
async fn given(c: &mut Client, ids: impl Iterator<Item = &String>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for id in ids {
        let of = |v: &Value| v["entities"][id]["type"].as_str().unwrap_or("").to_string();
        let got = c
            .api(&format!("action=wbgetentities&ids={}", enc(id)))
            .await;
        let data = format!("/wiki/Special:EntityData/{id}.json");
        let data = c.send("GET", &data, None, None, &[]).await;
        assert_eq!(of(&got), of(&data.body), "{id}: {got} and {}", data.body);
        out.insert(id.clone(), of(&got));
    }
    out
}

/// 05 §6.2 (0078 A13): the type a source declares is what an entity of it has, whatever made
/// the entity: an edit to one the mirror does not hold or to one it does, a statement, a
/// link, a rollback, a deletion and its undoing, an erasure of its first change set; of its
/// items, properties and lexemes and of a lexeme's parts. It has it still once the source is
/// retired, and after a rebuild.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn an_entity_of_a_source_is_of_its_declared_type_however_it_came_to_be() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, _app, mut alice, token, _anon) = unhurried("srctypes").await;
    loaded_source(&database).await;
    declare(&database).await;
    let db = direct(&database).await;
    let t = enc(&token);

    let mut expected: BTreeMap<String, String> = [(LOADED, "item")]
        .map(|(id, t)| (id.to_string(), t.to_string()))
        .into();
    for (id, of) in [
        ("mhc:Q1", "item"),
        ("mhc:X4", "item"),
        ("mhc:P31", "property"),
        ("mhc:Y2", "property"),
        ("mhc:L3", "lexeme"),
        ("mhc:L3-F1", "form"),
        ("mhc:L3-S1", "sense"),
        // Beside a mirrored one, and one of the same source the mirror does not hold.
        (LOADED_OPEN, "item"),
        ("lb:Q9", "item"),
        ("lb:P9", "property"),
    ] {
        label(&mut alice, &token, id, &format!("Label of {id}")).await;
        expected.insert(id.into(), of.into());
    }
    // A statement is the first that is said of one.
    let property = a_property(&mut alice, &t, "wikibase-item").await;
    let value = json!({"entity-type": "item", "id": "mhc:Q1"}).to_string();
    for (module, subject) in [("item", "mhc:Q2"), ("keyed", "domain:example.org")] {
        let r = alice
            .api_post(&format!(
                "action=wbcreateclaim&entity={}&property={property}&snaktype=value&value={}&token={t}",
                enc(subject),
                enc(&value)
            ))
            .await;
        assert_eq!(r["success"], 1, "{module}: {r}");
    }
    expected.insert("mhc:Q2".into(), "item".into());
    expected.insert("domain:example.org".into(), "domain".into());
    // A link names it before anything is said of it, and it is a member of a cluster.
    let r = alice
        .api_post(&format!(
            "action=wbeditentity&new=item&data={}&ts-sameas=mhc:Q5&token={t}",
            enc(r#"{"labels":{"en":{"language":"en","value":"Linked"}}}"#)
        ))
        .await;
    assert_eq!(r["success"], 1, "{r}");
    label(&mut alice, &token, "mhc:Q5", "Said after the link").await;
    expected.insert("mhc:Q5".into(), "item".into());

    // Put back by a rollback, by an undeletion, and from what an erasure left.
    let mut bob = account(&alice.router, "Bob", "bob-secret-1234").await;
    let bobs = bob.csrf().await;
    let first = label(&mut alice, &token, "mhc:Q6", "First").await;
    label(&mut bob, &bobs, "mhc:Q6", "Taken back").await;
    let r = alice.api("action=query&meta=tokens&type=rollback").await;
    let rollback = enc(r["query"]["tokens"]["rollbacktoken"].as_str().unwrap());
    let r = alice
        .api_post(&format!(
            "action=rollback&title=Item:mhc:Q6&user=Bob&token={rollback}"
        ))
        .await;
    assert!(r.get("error").is_none(), "{r}");
    expected.insert("mhc:Q6".into(), "item".into());
    label(&mut alice, &token, "mhc:P7", "Gone and back").await;
    for act in ["delete", "undelete"] {
        let title = enc("Property:mhc:P7");
        let r = alice
            .api_post(&format!("action={act}&title={title}&reason=r&token={t}"))
            .await;
        assert!(r.get("error").is_none(), "{act}: {r}");
    }
    expected.insert("mhc:P7".into(), "property".into());
    let record = record_of(&mut alice, first).await;
    let body = json!({"parts": ["content"], "reason": "legal", "authority": "notice:3",
                      "token": token});
    let r = erase(&mut alice, record, body).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);

    drain(&database).await;
    assert_eq!(types(&db).await, expected);
    assert_eq!(given(&mut alice, expected.keys()).await, expected);

    // A source that is retired gives its entities their types still.
    source::run(source::SourceCommand::Retire(which(&database)))
        .await
        .expect("source retire");
    label(&mut alice, &token, "mhc:P31", "After it was retired").await;
    drain(&database).await;
    assert_eq!(types(&db).await, expected);
    rebuilds_alike(&database).await;
    drain(&database).await;
    assert_eq!(types(&db).await, expected);
    assert_eq!(given(&mut alice, expected.keys()).await, expected);
}

/// What the tenant's update stream shows of every entity, as its next deltas are taken from:
/// a restriction on a namespace begins the stream again, and a fill writes this.
async fn streamed(db: &tokio_postgres::Client) -> String {
    let shown: Vec<String> = db
        .query(
            "SELECT entity_id, triples FROM view.rdf_shown WHERE tenant = $1 ORDER BY 1",
            &[&TENANT],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| {
            let triples = String::from_utf8_lossy(r.get::<_, &[u8]>(1)).into_owned();
            format!("{} {triples}", r.get::<_, &str>(0))
        })
        .collect();
    shown.join("\n")
}

/// What a reader with no account is given of `ids`, each of which says the word in its label
/// and its summary: the answers that have it.
async fn told(
    db: &tokio_postgres::Client,
    anon: &mut Client,
    hub: &str,
    ids: &BTreeMap<String, String>,
) -> BTreeMap<String, BTreeSet<&'static str>> {
    let mut answers: Vec<(&'static str, String)> = Vec::new();
    for (name, query) in [
        (
            "recentchanges",
            "action=query&list=recentchanges&rclimit=500&rctype=edit|new|log\
             &rcprop=comment|ids|title|loginfo|user",
        ),
        (
            "logevents",
            "action=query&list=logevents&lelimit=500&leprop=ids|title|type|user|comment|details",
        ),
    ] {
        answers.push((name, anon.api(query).await.to_string()));
    }
    for (name, path) in [
        ("activity", "/activity?limit=500".to_string()),
        ("referrers", format!("/entity/{hub}/referrers?limit=100")),
    ] {
        answers.push((name, anon.rest("GET", &path, None).await.body.to_string()));
    }
    answers.push(("updates", streamed(db).await));

    let mut out = BTreeMap::new();
    for (id, word) in ids {
        let quoted = format!("\"{id}\"");
        let mut has: BTreeSet<&'static str> = answers
            .iter()
            .filter(|(name, text)| match *name {
                "referrers" => text.contains(&quoted),
                _ => text.contains(word),
            })
            .map(|(name, _)| *name)
            .collect();
        let e = enc(id);
        for (name, query) in [
            ("entities", format!("action=wbgetentities&ids={e}")),
            (
                "history",
                format!(
                    "action=query&prop=revisions&titles=Item:{e}&rvprop=ids|comment|content\
                     &rvslots=main"
                ),
            ),
            (
                "search",
                format!("action=query&list=search&srsearch={word}&srnamespace=120|122|146"),
            ),
        ] {
            let text = anon.api(&query).await;
            let hit = match name {
                "search" => text["query"]["search"].to_string().contains(id.as_str()),
                _ => text.to_string().contains(word),
            };
            if hit {
                has.insert(name);
            }
        }
        for of in ["item", "property", "lexeme"] {
            let found = anon
                .api(&format!(
                    "action=wbsearchentities&search={word}&language=en&type={of}"
                ))
                .await;
            if found["search"].to_string().contains(&quoted) {
                has.insert("suggestions");
            }
        }
        for (name, path) in [
            ("data", format!("/wiki/Special:EntityData/{id}.json")),
            ("rdf", format!("/wiki/Special:EntityData/{id}.ttl")),
            ("record", format!("{REST}/entity/{e}/history")),
        ] {
            let r = anon.send("GET", &path, None, None, &[]).await;
            if r.body.to_string().contains(word) {
                has.insert(name);
            }
        }
        out.insert(id.clone(), has);
    }
    out
}

/// 09 §4.4, §9.2 (0078 A13): a restriction on Item, Property or Lexeme hides a source's entity
/// of the type that was edited here wherever it hides the wiki's own, and the others stay
/// as they were; after they are erased whole the same, whether or not the `erase` record
/// says the type. The source's own namespace, which holds no page, takes no restriction.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn a_restriction_on_a_type_reaches_what_a_source_declares_to_be_of_it() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, mut anon) = unhurried("srchidden").await;
    a_board_group(&app, &mut alice, &token).await;
    let db = direct(&database).await;
    updates_on(&mut alice, &db).await;
    drain(&database).await;
    declare(&database).await;
    let t = enc(&token);

    let property = a_property(&mut alice, &t, "wikibase-domain").await;
    // What they all refer to, in a namespace no one restricts.
    let hub = "domain:example.org";
    // The wiki's own beside the source's, each with a word nothing else has.
    let own = item(&mut alice, "The wiki's own", &t).await;
    let mut ids = BTreeMap::new();
    let mut places = BTreeMap::new();
    for (id, word, ns) in [
        (own.as_str(), "zzownitem", 120),
        ("mhc:Q1", "zzsourceitem", 120),
        ("mhc:X4", "zzotherprefix", 120),
        ("mhc:P31", "zzsourceproperty", 122),
        ("mhc:Y2", "zzotherproperty", 122),
        ("mhc:L3", "zzsourcelexeme", 146),
        ("mhc:L3-F1", "zzsourceform", 146),
    ] {
        label(&mut alice, &token, id, word).await;
        ids.insert(id.to_string(), word.to_string());
        places.insert(id.to_string(), ns);
    }
    let value = json!({"entity-type": "domain", "id": hub}).to_string();
    for id in ids.keys() {
        let r = alice
            .api_post(&format!(
                "action=wbcreateclaim&entity={}&property={property}&snaktype=value&value={}&token={t}",
                enc(id),
                enc(&value)
            ))
            .await;
        assert_eq!(r["success"], 1, "{id}: {r}");
    }
    drain(&database).await;

    let open = told(&db, &mut anon, hub, &ids).await;
    for (id, has) in &open {
        for answer in [
            "recentchanges",
            "activity",
            "updates",
            "referrers",
            "entities",
            "history",
            "data",
            "rdf",
        ] {
            assert!(has.contains(answer), "{id} is in {answer}: {has:?}");
        }
    }
    for id in [&own, "mhc:Q1", "mhc:P31"] {
        for answer in ["search", "suggestions"] {
            assert!(open[id].contains(answer), "{id} is in {answer}");
        }
    }
    let source_ns: i32 = db
        .query_one(
            "SELECT (config #>> '{namespace,id}')::int FROM view.registry
              WHERE tenant = $1 AND kind = 'entity-source' AND code = 'mhc'",
            &[&TENANT],
        )
        .await
        .unwrap()
        .get(0);
    let body = json!({"restrictions": {"read": {"group": "board"}}, "token": token});
    let path = format!("/acl/namespace/{source_ns}");
    let refused = alice.rest("PUT", &path, Some(body)).await;
    assert_eq!(refused.body["code"], "ts-no-target", "{}", refused.body);
    let none = BTreeSet::new();
    for ns in [120, 122, 146] {
        let target = format!("namespace/{ns}");
        board_only(&mut alice, &token, &target, true).await;
        drain(&database).await;
        let now = told(&db, &mut anon, hub, &ids).await;
        for id in ids.keys() {
            let expected = if places[id] == ns { &none } else { &open[id] };
            assert_eq!(&now[id], expected, "{id} under {target}");
        }
        board_only(&mut alice, &token, &target, false).await;
        drain(&database).await;
        assert_eq!(
            told(&db, &mut anon, hub, &ids).await,
            open,
            "{target} lifted"
        );
    }

    // Each erased whole, and one as a server from before the record said the type did it.
    let local = partition_named(&db, "local").await;
    let before = "mhc:P31";
    let mut events = BTreeMap::new();
    for (id, word) in &ids {
        let at = if id == before {
            let offsets = under(&db, local, id).await;
            erased_as_before(
                &database,
                &app,
                Old {
                    partition: local,
                    offsets: &offsets,
                    key: Some(id),
                    parts: &["content", "comment", "attestation"],
                    page_id: None,
                },
            )
            .await
        } else {
            let mut body = asked(&token, Some(json!(["content", "comment", "attestation"])));
            body["comment"] = json!(format!("{word} gone"));
            let path = format!("/entity/{}/erase", enc(id));
            erased_by(&mut alice, local, &path, body).await
        };
        events.insert(id.clone(), at);
    }
    drain(&database).await;
    for rebuilt in [false, true] {
        if rebuilt {
            rebuilds_alike(&database).await;
        }
        for ns in [0, 120, 122, 146] {
            let target = format!("namespace/{ns}");
            if ns != 0 {
                board_only(&mut alice, &token, &target, true).await;
            }
            let events_now = anon
                .rest("GET", "/activity?limit=500", None)
                .await
                .body
                .to_string();
            let log = anon
                .api("action=query&list=logevents&lelimit=500&letype=erase&leprop=ids|comment|details")
                .await
                .to_string();
            for (id, at) in &events {
                let hidden = places[id] == ns;
                let when = format!("{id} under {target}, rebuilt {rebuilt}");
                let path = format!("/record/{}/{}", at.0, at.1);
                let record = anon.rest("GET", &path, None).await;
                assert_eq!(
                    !record.body["parts"].is_array(),
                    hidden,
                    "{when}: its record"
                );
                if id != before {
                    let word = format!("{} gone", ids[id]);
                    assert_eq!(!events_now.contains(&word), hidden, "{when}: activity");
                    assert_eq!(!log.contains(&word), hidden, "{when}: the log");
                }
            }
            if ns != 0 {
                board_only(&mut alice, &token, &target, false).await;
            }
        }
    }
}

/// 09 §9.2 (0078 A13): the two forms of the read model place an entity in one namespace. For an
/// ID of each shape, held by a row of each type there is, by none, or only remembered by
/// its erasure, and declared or not, what a chain restricts and what each form of the
/// index's SQL leaves out are the same; and every one of them is in some namespace, so that
/// no ID is outside every restriction.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn both_forms_of_the_read_model_place_an_entity_in_one_namespace() {
    const IDS: [&str; 24] = [
        "Q9001",
        "P9001",
        "L9001",
        "L9001-F1",
        "WDQ9001",
        "WDP9001",
        "WDL9001-S2",
        "LBQ9001",
        "WDE9001",
        "mhc:Q9001",
        "mhc:q9001",
        "mhc:X9001",
        "mhc:P9001",
        "mhc:Y9001",
        "mhc:L9001",
        "mhc:L9001-F1",
        "mhc:Z9001",
        "nope:Q9001",
        "nope:P9001",
        "nope:L9001-F3",
        "my-nope:x",
        "domain:p9001",
        "notation:udc:P9001",
        "remote:github.com:9001",
    ];
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, _app, _alice) = instance("srcforms").await;
    declare(&database).await;
    let db = direct(&database).await;
    let mut types: Vec<Option<&str>> = ENTITY_NAMESPACES.iter().map(|(t, _)| Some(*t)).collect();
    // Types with no namespace of their own, and what the source's own name was for one.
    types.extend([
        None,
        Some("form"),
        Some("mediainfo"),
        Some("entityschema"),
        Some("mhc"),
    ]);
    let restricted: BTreeSet<i32> = ENTITY_NAMESPACES.iter().map(|(_, ns)| *ns).collect();
    let mut placed: BTreeMap<(&str, Option<&str>, Option<&str>), i32> = BTreeMap::new();
    for row in &types {
        for gone in [None, Some("property"), Some("mhc")] {
            db.batch_execute("DELETE FROM view.entity; DELETE FROM view.gone")
                .await
                .unwrap();
            for (page, id) in (1_i64..).zip(IDS) {
                if let Some(of) = row {
                    db.execute(
                        "INSERT INTO view.entity (tenant, id, type, page_id, canonical_id, first_seen,
                                                  resolved_version, resolved_kind, resolved_size)
                         VALUES ($1, $2, $3, $4, $2, now(), 0, 'source', 0)",
                        &[&TENANT, &id, &of, &page],
                    )
                    .await
                    .unwrap();
                }
                if let Some(of) = gone {
                    db.execute(
                        "INSERT INTO view.gone (tenant, kind, id, entity_type, namespaces)
                         VALUES ($1, 1, $2, $3, '{}')",
                        &[&TENANT, &id, &of],
                    )
                    .await
                    .unwrap();
                }
            }
            if row.is_some() {
                let case = format!("a row of {row:?}, gone as {gone:?}");
                talk_pages_beside(&database, &db, &IDS, &case).await;
            }
            for ns in &restricted {
                let hidden = Hidden {
                    namespaces: BTreeSet::from([*ns]),
                    ..Hidden::default()
                };
                let listed = db
                    .query(
                        &format!(
                            "SELECT i.id, {}, CASE WHEN e.id IS NOT NULL THEN {} END
                               FROM unnest($3::text[]) WITH ORDINALITY AS i(id, at)
                               LEFT JOIN view.entity e ON e.tenant = $1 AND e.id = i.id
                              ORDER BY i.at",
                            of_type("i.id", "$1", "$2"),
                            row_of_type("e", "$2")
                        ),
                        &[&TENANT, &hidden.entity_types(), &IDS.as_slice()],
                    )
                    .await
                    .unwrap();
                for (id, r) in IDS.iter().zip(&listed) {
                    assert_eq!(r.get::<_, &str>(0), *id);
                    let held = Held::read(&db, TENANT, id).await.unwrap();
                    let chain = hidden.entity(id, &held);
                    let case = format!("{id}, a row of {row:?}, gone as {gone:?}, under {ns}");
                    assert_eq!(r.get::<_, bool>(1), chain, "{case}: by its ID");
                    if let Some(listed) = r.get::<_, Option<bool>>(2) {
                        assert_eq!(listed, chain, "{case}: by its row");
                    }
                    if chain {
                        let twice = placed.insert((id, *row, gone), *ns);
                        assert_eq!(twice, None, "{case}: it is in one namespace");
                    }
                }
            }
        }
    }
    assert_eq!(placed.len(), IDS.len() * types.len() * 3, "each is in one");
    // What nothing holds is where its source's declaration says, or else its letters.
    for id in IDS {
        let expected = match id {
            "mhc:X9001" => 120,
            "mhc:Y9001" => 122,
            other => entity_namespace(other),
        };
        for row in [None, Some("mhc")] {
            assert_eq!(placed[&(id, row, None)], expected, "{id}, {row:?}");
        }
    }
}

/// Each entity's talk page stands beside it (14 §1.3): a thread that is begun on one, and the
/// migration for one begun before, name the talk namespace of the namespace it is in.
async fn talk_pages_beside(database: &str, db: &tokio_postgres::Client, ids: &[&str], case: &str) {
    db.batch_execute(
        "DELETE FROM view.page; DELETE FROM view.talk_page; DELETE FROM view.talk_page_thread;
         INSERT INTO view.talk_page (tenant, page_id, target_kind, target_id)
         SELECT tenant, 1000 + page_id, 1, page_id::text FROM view.entity;
         INSERT INTO view.talk_page_thread (tenant, talk_page_id, thread_id, latest_offset,
                                            latest_revid, latest_at)
         SELECT tenant, 1000 + page_id, 2000 + page_id, 1, 1, now() FROM view.entity",
    )
    .await
    .unwrap();
    migrate(database, &[TALK_MIGRATION]).await;
    for (page, id) in (1_u64..).zip(ids) {
        let held = Held::read(db, TENANT, id).await.unwrap();
        let ns = held.namespace(id);
        let title = match id.split_once(':') {
            Some(("domain" | "notation" | "remote", key)) => key,
            _ => id,
        };
        // The next odd number (10 §1.3 rule 2).
        let beside = Some((ns + 1, title.to_string()));
        let target = triplespace_projections::threads::talk_title(
            db,
            TENANT,
            &scatter_threads::Target::Page(page),
        )
        .await
        .unwrap();
        assert_eq!(target, beside, "{id}, {case}: a thread begun now");
        let row = db
            .query_opt(
                "SELECT ns, title FROM view.page WHERE tenant = $1 AND page_id = $2",
                &[&TENANT, &i64::try_from(1000 + page).unwrap()],
            )
            .await
            .unwrap()
            .map(|r| (r.get(0), r.get(1)));
        assert_eq!(row, beside, "{id}, {case}: one begun before");
    }
}

const TALK_MIGRATION: &str = "0112_talk_untitled";
const MIGRATION: &str = "0113_source_types";

/// Runs migrations again, as an upgrade to this server does.
async fn migrate(database: &str, names: &[&str]) {
    let mut client = direct(database).await;
    client
        .execute("DELETE FROM ops.migration WHERE name = ANY($1)", &[&names])
        .await
        .unwrap();
    let applied = triplespace_db::migrator()
        .apply(&mut client)
        .await
        .expect("the migrations");
    let ours: Vec<(String, String)> = names
        .iter()
        .map(|n| ("triplespace-db".to_string(), (*n).to_string()))
        .collect();
    assert_eq!(applied.applied, ours);
}

/// Gives the stored states of the sources' entities the type a server from before this one
/// gave them, the source's name, and their rows too but for those of `known`: one that was
/// mirrored or linked had the right type in its row.
async fn named_after_the_source(db: &tokio_postgres::Client, known: &[&str]) {
    use triplespace_projections::revision_state::{decode, encode};
    for table in ["graph_state", "entity_revision"] {
        let rows = db
            .query(
                &format!(
                    "SELECT ctid::text, state, split_part(entity_id, ':', 1) FROM view.{table}
                      WHERE entity_id ~ '^(mhc|lb):' AND state IS NOT NULL"
                ),
                &[],
            )
            .await
            .unwrap();
        assert!(!rows.is_empty(), "{table}");
        for r in rows {
            let mut state = decode(r.get::<_, &[u8]>(1)).unwrap();
            if let Some(entity) = &mut state.entity {
                entity.entity_type = scatter_wikibase_model::entity::EntityType::parse(r.get(2));
            }
            db.execute(
                &format!("UPDATE view.{table} SET state = $2 WHERE ctid = $1::text::tid"),
                &[&r.get::<_, &str>(0), &encode(&state)],
            )
            .await
            .unwrap();
        }
    }
    db.execute(
        "UPDATE view.entity SET type = 'mhc' WHERE id LIKE 'mhc:%' AND id <> ALL($1)",
        &[&known],
    )
    .await
    .unwrap();
}

/// 05 §6.2; 09 §4.4 (0078 A13): an instance whose server typed a source's entities by the source's
/// name. Nothing there is shown past a restriction once this server reads it, and the
/// migration has each of them composed again and takes back what the restriction had not
/// reached: the exports kept, the answers cached and the update stream. Run again it has the
/// same done again, and a rebuild derives the same. Where there is none it does nothing.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn an_instance_that_named_a_sources_entities_after_it_is_put_right() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, mut anon) = unhurried("srcbefore").await;
    a_board_group(&app, &mut alice, &token).await;
    let db = direct(&database).await;
    updates_on(&mut alice, &db).await;
    drain(&database).await;
    let migrate = async || migrate(&database, &[MIGRATION]).await;
    // What is queued for the worker, and the epochs of what an instance keeps of a tenant.
    let state = async || {
        let queued: Vec<String> = db
            .query(
                "SELECT projection || ' ' || key FROM ops.projection_work ORDER BY 1",
                &[],
            )
            .await
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect();
        let r = db
            .query_one(
                "SELECT (SELECT coalesce(max(epoch), 0) FROM ops.cache_epoch),
                        (SELECT coalesce(max(epoch), 0) FROM ops.export_epoch WHERE tenant = $1),
                        (SELECT filled FROM ops.tenant_epoch WHERE tenant = $1)",
                &[&TENANT],
            )
            .await
            .unwrap();
        let (cache, export): (i64, i64) = (r.get(0), r.get(1));
        (queued, cache, export, r.get::<_, bool>(2))
    };
    // No source, and then no restriction: there is nothing to put right.
    board_only(&mut alice, &token, "namespace/120", true).await;
    drain(&database).await;
    let before = state().await;
    migrate().await;
    assert_eq!(state().await, before, "no source is declared here");
    board_only(&mut alice, &token, "namespace/120", false).await;
    declare(&database).await;
    drain(&database).await;
    let before = state().await;
    migrate().await;
    assert_eq!(state().await, before, "nothing is restricted");

    for (id, word) in [
        ("mhc:Q1", "zzbeforeitem"),
        ("mhc:Q2", "zzbeforegone"),
        ("mhc:P31", "zzbeforeproperty"),
    ] {
        label(&mut alice, &token, id, word).await;
    }
    let local = partition_named(&db, "local").await;
    let offsets = under(&db, local, "mhc:Q2").await;
    let old = Old {
        partition: local,
        offsets: &offsets,
        key: Some("mhc:Q2"),
        parts: &["content", "comment", "attestation"],
        page_id: None,
    };
    let gone = erased_as_before(&database, &app, old).await;
    drain(&database).await;
    db.batch_execute(
        "CREATE TEMP TABLE stored AS SELECT * FROM view.rdf_shown WHERE entity_id = 'mhc:Q1'",
    )
    .await
    .unwrap();
    board_only(&mut alice, &token, "namespace/120", true).await;
    drain(&database).await;
    let written = common::views(&database, TENANT).await;
    let right = BTreeMap::from([
        ("mhc:P31".to_string(), "property".to_string()),
        ("mhc:Q1".to_string(), "item".to_string()),
    ]);
    assert_eq!(types(&db).await, right);

    // As the older server left it, the stream's rows of the hidden item too.
    named_after_the_source(&db, &[]).await;
    assert!(!streamed(&db).await.contains("zzbeforeitem"));
    let n = db
        .execute("INSERT INTO view.rdf_shown SELECT * FROM stored", &[])
        .await
        .unwrap();
    assert!(n > 0, "the stream's rows of the item");
    assert!(streamed(&db).await.contains("zzbeforeitem"));
    // A reader does not wait for the worker.
    let hidden = async |anon: &mut Client| {
        let e = anon.api("action=wbgetentities&ids=mhc:Q1").await;
        assert!(!e.to_string().contains("zzbeforeitem"), "{e}");
        let feed = anon.rest("GET", "/activity?limit=500", None).await.body;
        let feed = feed.to_string();
        assert!(
            !feed.contains("zzbeforeitem") && !feed.contains("mhc:Q2"),
            "{feed}"
        );
        assert!(feed.contains("zzbeforeproperty"), "{feed}");
        let path = format!("/record/{}/{}", gone.0, gone.1);
        let r = anon.rest("GET", &path, None).await;
        assert!(!r.body["parts"].is_array(), "{}", r.body);
    };
    hidden(&mut anon).await;

    let before = state().await;
    assert_eq!(before.0, Vec::<String>::new());
    migrate().await;
    let after = state().await;
    assert_eq!(
        after.0,
        ["entity mhc:P31", "entity mhc:Q1", "rdf_delta 0:*"]
    );
    assert!(after.1 > before.1 && after.2 > before.2, "{after:?}");
    assert!(!after.3, "a fill is waited for");
    let purged: i64 = db
        .query_one(
            "SELECT count(*) FROM ops.purge WHERE tenant = $1 AND tag = 'tenant:' || $1
                AND reason = 'acl' AND id > (SELECT max(id) - 2 FROM ops.purge)",
            &[&TENANT],
        )
        .await
        .unwrap()
        .get(0);
    assert!(purged > 0, "what a cache in front holds of the tenant");
    hidden(&mut anon).await;
    // Twice before the worker ran, it queues the same once.
    migrate().await;
    assert_eq!(state().await.0, after.0);
    drain(&database).await;
    assert_eq!(types(&db).await, right);
    assert_eq!(given(&mut alice, right.keys()).await, right);
    hidden(&mut anon).await;
    assert!(!streamed(&db).await.contains("zzbeforeitem"));
    migrate().await;
    assert_eq!(state().await.0, after.0, "the same, done again");
    drain(&database).await;
    assert_eq!(types(&db).await, right);

    common::rebuild(&database).await;
    drain(&database).await;
    common::alike(&written, &common::views(&database, TENANT).await);
    assert_eq!(given(&mut alice, right.keys()).await, right);
    hidden(&mut anon).await;
}

/// A statement whose value is an item.
async fn claim(c: &mut Client, token: &str, subject: &str, property: &str, item: &str) {
    let value = json!({"entity-type": "item", "id": item}).to_string();
    let r = c
        .api_post(&format!(
            "action=wbcreateclaim&entity={}&property={property}&snaktype=value&value={}&token={}",
            enc(subject),
            enc(&value),
            enc(token)
        ))
        .await;
    assert_eq!(r["success"], 1, "{subject}: {r}");
}

/// The thread on each entity and the talk namespace it is in; with each of them closed in
/// turn, a reader with no account is refused exactly the threads in it, at their own
/// addresses and in the feed.
async fn closed_by_its_talk_namespace(
    alice: &mut Client,
    anon: &mut Client,
    token: &str,
    threads: &BTreeMap<&str, (u64, i32)>,
) {
    let all: BTreeSet<i32> = threads.values().map(|(_, ns)| *ns).collect();
    for closed in all {
        board_only(alice, token, &format!("namespace/{closed}"), true).await;
        let feed = anon.rest("GET", "/activity?limit=500", None).await.body;
        for (id, (thread, ns)) in threads {
            let case = format!("the thread on {id}, with {closed} closed");
            let r = anon.rest("GET", &format!("/thread/{thread}"), None).await;
            let expected = if *ns == closed {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::OK
            };
            assert_eq!(r.status, expected, "{case}: {}", r.body);
            let listed = feed.to_string().contains(&format!("About {id}."));
            assert_eq!(listed, *ns != closed, "{case}: in the feed");
        }
        board_only(alice, token, &format!("namespace/{closed}"), false).await;
    }
}

/// 05 §6.2; 14 §1.3 (0078 A13): what a server from before this one made of a source's
/// entities is, after the migrations and the worker, what a rebuild makes of it. The talk
/// page of each, and of a keyed entity, has its row, so a restriction on its namespace
/// reaches a thread begun before; the statements and triples that follow from the local
/// graph of one that is mirrored or linked, whose row had the right type, are there; and
/// what the worker had given up is done.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn an_upgraded_wiki_is_what_its_rebuild_is() {
    // What is served beside what `common::views` reads.
    async fn views(
        database: &str,
        db: &tokio_postgres::Client,
    ) -> Vec<(&'static str, Vec<String>)> {
        let mut out = common::views(database, TENANT).await;
        for q in [
            "SELECT to_jsonb(p)::text FROM view.projected_statement p WHERE tenant = $1 ORDER BY 1",
            "SELECT concat_ws('|', entity_id, graph, convert_from(triples, 'UTF8'))
             FROM view.rdf_shown WHERE tenant = $1 ORDER BY 1",
            "SELECT concat_ws('|', id, type) FROM view.entity WHERE tenant = $1 ORDER BY 1",
        ] {
            let rows = db.query(q, &[&TENANT]).await.unwrap();
            out.push((q, rows.iter().map(|r| r.get(0)).collect()));
        }
        out
    }
    const LINKED: &str = "mhc:Q5";
    /// Whose talk page is deleted.
    const DELETED: &str = "mhc:X4";
    const KEYED: &str = "domain:example.org";
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, mut anon) = unhurried("srcupgrade").await;
    a_board_group(&app, &mut alice, &token).await;
    loaded_source(&database).await;
    declare(&database).await;
    let db = direct(&database).await;
    updates_on(&mut alice, &db).await;
    let t = enc(&token);

    // *Part of* and its inverse, and the whole that each of them is part of.
    let part = a_property(&mut alice, &t, "wikibase-item").await;
    let whole_of = a_property(&mut alice, &t, "wikibase-item").await;
    let inverse = a_property(&mut alice, &t, "wikibase-property").await;
    let value = json!({"entity-type": "property", "id": whole_of}).to_string();
    let r = alice
        .api_post(&format!(
            "action=wbcreateclaim&entity={part}&property={inverse}&snaktype=value&value={}\
             &token={t}",
            enc(&value)
        ))
        .await;
    assert_eq!(r["success"], 1, "{r}");
    bind(&database, "inverse-property", &inverse).await;
    let made = async |alice: &mut Client, more: &str| {
        let r = alice
            .api_post(&format!(
                "action=wbeditentity&new=item&data={}{more}&token={t}",
                enc(r#"{"labels":{"en":{"language":"en","value":"One"}}}"#)
            ))
            .await;
        r["entity"]["id"].as_str().expect("an item").to_string()
    };
    let whole = made(&mut alice, "").await;
    made(&mut alice, &format!("&ts-sameas={LINKED}")).await;
    let parts = [
        ("mhc:Q1", "item", 121),
        (DELETED, "item", 121),
        (LINKED, "item", 121),
        (LOADED_OPEN, "item", 121),
        ("mhc:M7", "mediainfo", 121),
        ("mhc:Y2", "property", 123),
        ("mhc:L3-F1", "form", 147),
        (KEYED, "domain", 211),
    ];
    let mut threads: BTreeMap<&str, (u64, i32)> = BTreeMap::new();
    for (id, _, ns) in parts {
        claim(&mut alice, &token, id, &part, &whole).await;
        let page: i64 = db
            .query_one("SELECT page_id FROM view.entity WHERE id = $1", &[&id])
            .await
            .unwrap()
            .get(0);
        let body = json!({"target": {"kind": "page", "id": page}, "token": token,
                          "subject": format!("About {id}."), "text": "A post."});
        let r = alice.rest("POST", "/thread", Some(body)).await;
        assert_eq!(r.status, StatusCode::CREATED, "{id}: {}", r.body);
        threads.insert(id, (r.body["thread"].as_u64().unwrap(), ns));
    }
    let wholes = async |alice: &mut Client| {
        let r = alice
            .api(&format!("action=wbgetentities&ids={whole}"))
            .await;
        let claims = &r["entities"][&whole]["claims"][&whole_of];
        claims.as_array().map_or(0, Vec::len)
    };
    drain(&database).await;
    // The inverse is of an item, as its data type says.
    let inverses = wholes(&mut alice).await;
    assert_eq!(
        inverses,
        parts.iter().filter(|(_, of, _)| *of == "item").count()
    );
    let named_talks = async || -> BTreeMap<String, i32> {
        db.query(
            "SELECT p.title, p.ns FROM view.page p
              WHERE p.tenant = $1 AND p.content_model = 'triplespace-talk'",
            &[&TENANT],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect()
    };
    let titles = named_talks().await;
    assert_eq!(
        titles,
        threads
            .iter()
            .map(|(id, (_, ns))| (id.trim_start_matches("domain:").to_string(), *ns))
            .collect()
    );
    let (thread, _) = threads.remove(DELETED).unwrap();
    let read = alice.rest("GET", &format!("/thread/{thread}"), None).await;
    let r = alice
        .api_post(&format!(
            "action=delete&pageid={}&reason=r&token={t}",
            read.body["home"]["talk_page_id"]
        ))
        .await;
    assert!(r.get("error").is_none(), "{r}");
    drain(&database).await;
    let written = views(&database, &db).await;
    closed_by_its_talk_namespace(&mut alice, &mut anon, &token, &threads).await;
    // A keyed entity's is found by its title.
    let r = alice
        .api("action=query&titles=Domain%20talk:example.org")
        .await;
    assert_eq!(r["query"]["pages"][0]["title"], "Domain talk:example.org");
    assert!(r["query"]["pages"][0]["pageid"].is_u64(), "{r}");

    // As the older server left it: with the types it gave, no row for a talk page whose
    // entity's type had none, and none of what it could not make of a local graph.
    board_only(&mut alice, &token, "namespace/121", true).await;
    drain(&database).await;
    named_after_the_source(&db, &[LINKED]).await;
    db.batch_execute(
        "DELETE FROM view.page p USING view.talk_page k, view.entity e
          WHERE k.tenant = p.tenant AND k.page_id = p.page_id AND k.target_kind = 1
            AND e.tenant = k.tenant AND e.page_id::text = k.target_id
            AND e.type NOT IN ('item', 'property', 'lexeme');
         DELETE FROM view.projected_statement WHERE source_id LIKE '%:%';
         UPDATE view.rdf_shown
            SET triples = convert_to(regexp_replace(convert_from(triples, 'UTF8'),
                  '[^\n]*rdf-syntax-ns#type> <http://wikiba.se/ontology#(Item|Property)> [^\n]*\n?',
                  '', 'g'), 'UTF8')
          WHERE entity_id ~ '^(mhc|lb):' AND graph = 'local'",
    )
    .await
    .unwrap();
    let queue = "INSERT INTO ops.projection_work (projection, tenant, partition, \"offset\", key,
                                                 attempts, last_error, failed_at)
                 SELECT 'entity', $1, 0, 0, k, $3, $4,
                        CASE WHEN $4::text IS NOT NULL THEN now() END FROM unnest($2::text[]) k";
    db.execute(queue, &[&TENANT, &vec![&whole], &0, &None::<&str>])
        .await
        .unwrap();
    drain(&database).await;
    assert!(wholes(&mut alice).await < inverses);
    // What the worker had given up: one of the source's, and one of the wiki's own that was
    // in the batch that failed.
    let refused = Some("projected statements of `mhc:P5`: a property has a datatype");
    let given_up = vec!["mhc:Q1", whole.as_str()];
    db.execute(queue, &[&TENANT, &given_up, &5, &refused])
        .await
        .unwrap();
    triplespace_projections::common::bump_l0_epoch(&db, TENANT)
        .await
        .unwrap();
    for id in ["mhc:Q1", "mhc:M7"] {
        let r = anon
            .rest("GET", &format!("/thread/{}", threads[id].0), None)
            .await;
        assert_eq!(r.status, StatusCode::OK, "{id}: it was open before");
    }
    let kept = async || {
        let r = db
            .query_one(
                "SELECT (SELECT epoch FROM ops.cache_epoch),
                        (SELECT coalesce(max(epoch), 0) FROM ops.export_epoch WHERE tenant = $1),
                        (SELECT count(*) FROM ops.purge WHERE tag = 'tenant:' || $1),
                        (SELECT filled FROM ops.tenant_epoch WHERE tenant = $1)",
                &[&TENANT],
            )
            .await
            .unwrap();
        let (cache, export, purged): (i64, i64, i64) = (r.get(0), r.get(1), r.get(2));
        (cache, export, purged, r.get::<_, bool>(3))
    };
    let before = kept().await;

    migrate(&database, &[TALK_MIGRATION, MIGRATION]).await;
    let after = kept().await;
    assert!(
        after.0 > before.0 && after.1 > before.1 && after.2 > before.2,
        "what was given of a thread is taken back: {before:?}, {after:?}"
    );
    assert!(before.3 && after.3, "the stream has no thread to take back");
    assert_eq!(named_talks().await, titles);
    for (id, (thread, ns)) in &threads {
        let r = anon.rest("GET", &format!("/thread/{thread}"), None).await;
        assert_eq!(r.status == StatusCode::OK, *ns != 121, "{id}: {}", r.body);
    }
    drain(&database).await;
    let left: i64 = db
        .query_one("SELECT count(*) FROM ops.projection_work", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(left, 0, "what was given up is done");
    // Before the restriction is lifted, which has every entity composed again.
    assert_eq!(wholes(&mut alice).await, inverses);
    // The stored states keep the source's name, which is settled where they are read; and
    // the activity has the restriction on Item talk, which came after.
    let served = |views: &[(&'static str, Vec<String>)]| -> Vec<(&'static str, Vec<String>)> {
        let apart = ["view.graph_state", "view.entity_revision", "view.activity"];
        let of = |q: &str| !apart.iter().any(|a| q.contains(a));
        views.iter().filter(|(q, _)| of(q)).cloned().collect()
    };
    let upgraded = views(&database, &db).await;
    common::alike(&served(&written), &served(&upgraded));
    board_only(&mut alice, &token, "namespace/121", false).await;
    closed_by_its_talk_namespace(&mut alice, &mut anon, &token, &threads).await;

    common::rebuild(&database).await;
    drain(&database).await;
    let rebuilt = views(&database, &db).await;
    common::alike(&served(&upgraded), &served(&rebuilt));
    closed_by_its_talk_namespace(&mut alice, &mut anon, &token, &threads).await;
}

/// 09 §4.4, §6.6; 14 §1.3 (0078 A13; 0126 A85): the talk page of an entity that is gone is
/// beside where the entity was, titled by its ID, and deleted where it had been: live, after
/// the migration on an instance that had given it no row, and after a rebuild. Whether the
/// entity was the wiki's own, a source's or a keyed one, and was erased whole or record by
/// record, which names it nowhere but in the log.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn the_talk_page_of_an_entity_that_is_gone_is_beside_where_it_was() {
    const KEYED: &str = "domain:example.org";
    /// How an entity goes, and whether its talk page had been deleted.
    #[derive(Clone, Copy)]
    struct Goes {
        whole: bool,
        deleted: bool,
    }
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, _) = unhurried("gonetalks").await;
    a_board_group(&app, &mut alice, &token).await;
    declare(&database).await;
    let db = direct(&database).await;
    let t = enc(&token);
    let related = a_property(&mut alice, &t, "wikibase-item").await;
    let mut own = Vec::new();
    for _ in 0..3 {
        let data = enc(r#"{"labels":{"en":{"language":"en","value":"One"}}}"#);
        let form = format!("action=wbeditentity&new=item&data={data}&token={t}");
        let r = alice.api_post(&form).await;
        own.push(r["entity"]["id"].as_str().expect("an item").to_string());
    }
    let gone = |whole, deleted| Goes { whole, deleted };
    let all = [
        (own[0].as_str(), 121, gone(true, false)),
        (own[1].as_str(), 121, gone(true, true)),
        (own[2].as_str(), 121, gone(false, false)),
        ("mhc:Q1", 121, gone(true, false)),
        ("mhc:Q2", 121, gone(true, true)),
        ("mhc:Q3", 121, gone(false, true)),
        ("mhc:M7", 121, gone(true, false)),
        ("mhc:Y2", 123, gone(true, false)),
        (KEYED, 211, gone(false, false)),
    ];
    let log = partition_named(&db, "local").await;
    let mut expected = BTreeMap::new();
    for (id, ns, goes) in all {
        claim(&mut alice, &token, id, &related, &own[0]).await;
        let of = "SELECT page_id FROM view.entity WHERE id = $1";
        let page: i64 = db.query_one(of, &[&id]).await.unwrap().get(0);
        let body = json!({"target": {"kind": "page", "id": page}, "token": token,
                          "subject": format!("About {id}."), "text": "A post."});
        let r = alice.rest("POST", "/thread", Some(body)).await;
        assert_eq!(r.status, StatusCode::CREATED, "{id}: {}", r.body);
        let thread = r.body["thread"].as_u64().unwrap();
        let read = alice.rest("GET", &format!("/thread/{thread}"), None).await;
        let talk = read.body["home"]["talk_page_id"].as_i64().unwrap();
        let title = id.trim_start_matches("domain:").to_string();
        expected.insert(talk, (page, ns, title, goes));
    }
    let parts = json!(["content", "comment", "attestation"]);
    for (id, _, goes) in all {
        let (talk, (page, ..)) = expected
            .iter()
            .find(|(_, (.., title, _))| id.trim_start_matches("domain:") == title)
            .unwrap();
        if goes.deleted {
            let form = format!("action=delete&pageid={talk}&reason=r&token={t}");
            let r = alice.api_post(&form).await;
            assert!(r.get("error").is_none(), "{id}: {r}");
        }
        if goes.whole {
            let body = asked(&token, Some(parts.clone()));
            erased_by(&mut alice, log, &format!("/entity/{id}/erase"), body).await;
            continue;
        }
        let of = "SELECT \"offset\" FROM log.record WHERE partition = $1 AND page_id = $2";
        let rows = db.query(of, &[&log.cast_signed(), page]).await.unwrap();
        for offset in rows.iter().map(|r| r.get::<_, i64>(0).cast_unsigned()) {
            let body = asked(&token, Some(parts.clone()));
            let r = erase(&mut alice, (log, offset), body).await;
            assert_eq!(r.status, StatusCode::OK, "{id}: {}", r.body);
        }
    }
    drain(&database).await;
    let left = "SELECT id FROM view.entity WHERE tenant = $1 AND id <> $2";
    let left = db.query(left, &[&TENANT, &related]).await.unwrap();
    assert!(left.is_empty(), "{left:?}");
    let stands = async |when: &str| {
        for (talk, (_, ns, title, goes)) in &expected {
            let of = "SELECT ns, title, deleted FROM view.page WHERE page_id = $1";
            let row = db.query_opt(of, &[talk]).await.unwrap();
            let row = row.map(|r| (r.get(0), r.get(1), r.get(2)));
            assert_eq!(
                row,
                Some((*ns, title.clone(), goes.deleted)),
                "{title}, {when}"
            );
        }
    };
    stands("live").await;

    // As an older server left it: no row of the talk pages, and of the entities at most that
    // one is gone, with the graph only where its ID is the wiki's own.
    let talks: Vec<i64> = expected.keys().copied().collect();
    db.execute("DELETE FROM view.page WHERE page_id = ANY($1)", &[&talks])
        .await
        .unwrap();
    db.execute(
        "UPDATE view.gone SET entity_type = NULL,
                graphs = CASE WHEN id LIKE '%:%' THEN '{}' ELSE graphs END
          WHERE kind = 1",
        &[],
    )
    .await
    .unwrap();
    migrate(&database, &[TALK_MIGRATION]).await;
    stands("after the migration").await;
    common::rebuild(&database).await;
    drain(&database).await;
    stands("after a rebuild").await;
}

/// 09 §6.6; 0126 A85: a discussion here on an item that its source deleted keeps its talk page's
/// title, and gets it back on an instance that had given it none. The item has no row by then
/// and nothing erased it, so only the source's own log says which it was.
#[tokio::test(flavor = "multi_thread")]
async fn a_talk_page_is_named_after_what_a_source_deleted() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, _app, mut alice, token, _) = unhurried("sourcedeleted").await;
    loaded_source(&database).await;
    let db = direct(&database).await;
    let of = "SELECT page_id FROM view.entity WHERE id = $1";
    let page: i64 = db.query_one(of, &[&LOADED]).await.unwrap().get(0);
    let body = json!({"target": {"kind": "page", "id": page}, "token": token,
                      "subject": "About it.", "text": "A post."});
    let r = alice.rest("POST", "/thread", Some(body)).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let path = format!("/thread/{}", r.body["thread"]);
    let talk = alice.rest("GET", &path, None).await.body["home"]["talk_page_id"].clone();
    let talk = talk.as_i64().expect("a talk page");
    let left = [(LOADED_OPEN, "An open loaded item")];
    load_from_source(&database, TENANT, "without", &left, true).await;
    drain(&database).await;
    assert!(db.query_opt(of, &[&LOADED]).await.unwrap().is_none());
    let named = async |when: &str| {
        let of = "SELECT ns, title FROM view.page WHERE page_id = $1";
        let row = db.query_opt(of, &[&talk]).await.unwrap();
        let row = row.map(|r| (r.get::<_, i32>(0), r.get::<_, String>(1)));
        assert_eq!(row, Some((121, LOADED.to_string())), "{when}");
    };
    named("live").await;
    db.execute("DELETE FROM view.page WHERE page_id = $1", &[&talk])
        .await
        .unwrap();
    migrate(&database, &[TALK_MIGRATION]).await;
    named("after the migration").await;
    common::rebuild(&database).await;
    drain(&database).await;
    named("after a rebuild").await;
}

/// 03 §4.3; 05 §6.4 (0078 A13): an item that was deleted here stays deleted when it has a row
/// again, one whose own went with its mirror: when it is edited, in the migration on an
/// instance that had lost the mark, and in a rebuild. No search finds what it is called.
#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_entity_is_deleted_still_when_its_row_is_made_again() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, _app, mut alice, token, mut anon) = unhurried("deletedagain").await;
    loaded_source(&database).await;
    let db = direct(&database).await;
    let form = format!(
        "action=delete&title=Item:{LOADED_OPEN}&reason=r&token={}",
        enc(&token)
    );
    let r = alice.api_post(&form).await;
    assert!(r.get("error").is_none(), "{r}");
    let path = format!("/entity/{LOADED_OPEN}/mirror/erase");
    let r = alice.rest("POST", &path, Some(asked(&token, None))).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    label(&mut alice, &token, LOADED_OPEN, "Unspeakable").await;
    drain(&database).await;
    let mut hidden = async |when: &str| {
        let of = "SELECT deleted FROM view.entity WHERE tenant = $1 AND id = $2";
        let row = db.query_one(of, &[&TENANT, &LOADED_OPEN]).await.unwrap();
        assert!(row.get::<_, bool>(0), "{when}");
        let form = "action=wbsearchentities&type=item&language=en&search=Unspeak";
        let r = anon.api(form).await;
        assert_eq!(r["search"], json!([]), "{when}: {r}");
    };
    hidden("edited").await;
    db.execute("UPDATE view.entity SET deleted = false", &[])
        .await
        .unwrap();
    migrate(&database, &[MIGRATION]).await;
    drain(&database).await;
    hidden("migrated").await;
    common::rebuild(&database).await;
    drain(&database).await;
    hidden("rebuilt").await;
}
