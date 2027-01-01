//! The general import job (0008 §9, A48; 10 §6) against the in-memory store: new pages
//! under minted IDs with their original timestamps and authors, merging onto a title
//! that exists by timestamp with the skip rule and the restoring edit, and a second run
//! that writes nothing twice.

use std::collections::BTreeMap;
use std::sync::Mutex;

use mwdump::sha1_base36;
use scatter_ingest::IngestError;
use scatter_ingest::adopt::Author;
use scatter_ingest::import::{
    AtWrite, HeldPage, HeldRevision, Import, ImportHost, ImportPage, ImportRevision, PAYLOAD_PAGE,
    RESTORE_COMMENT, run_import, run_import_then,
};
use scatter_ingest::memory::{MemoryCx, MemoryIngest};
use scatter_ingest::write::{Attestation, RawRecord, Request, write_raw};
use scatter_log::cbor::Value;
use scatter_log::record::Record;
use scatter_projection::{Backend as _, Pipeline};
use serde_json::json;

const TENANT: &str = "lb";
const PAGES: u64 = 0x12;
const TENANT_LOG: u64 = 0x13;
const ACTORS: u64 = 0x14;
const NOW: u64 = 1_790_000_000_000_000;
const DAY: u64 = 86_400_000_000;

fn setup() -> (MemoryIngest, Pipeline<MemoryIngest>) {
    let store = MemoryIngest::new();
    store.create_partition(PAGES, TENANT, "pages");
    store.create_partition(TENANT_LOG, TENANT, "log");
    store.create_partition(ACTORS, TENANT, "actors");
    store.create_partition(0x21, "", "log");
    (store, Pipeline::new())
}

/// A timestamp in 2026-01, day `d`, as the file writes it, and its µs.
fn stamp(d: u64) -> (String, u64) {
    (
        format!("2026-01-{d:02}T00:00:00Z"),
        1_767_225_600_000_000 + (d - 1) * DAY,
    )
}

fn micros_of(stamp: &str) -> u64 {
    let d: u64 = stamp[8..10].parse().unwrap();
    1_767_225_600_000_000 + (d - 1) * DAY
}

fn revision(id: u64, day: u64, text: &str, author: Author) -> ImportRevision {
    let (source_time, time) = stamp(day);
    ImportRevision {
        source_revid: id,
        source_parentid: (id > 1).then(|| id - 1),
        source_time,
        time,
        model: "wikitext".into(),
        text: Some(text.into()),
        sha1: sha1_base36(text),
        minor: false,
        comment: Some(format!("edit {id}")),
        withheld: Vec::new(),
        author,
    }
}

/// The surface's title index, read from the store's own records.
struct Host;

fn page_json(r: &Record) -> Option<serde_json::Value> {
    r.body().content().value().ok().flatten()?.to_json().ok()
}

fn text_of(r: &Record) -> Option<String> {
    match r.body().part(3)?.value().ok().flatten()? {
        Value::Text(t) => Some(t),
        _ => None,
    }
}

impl ImportHost<MemoryIngest> for Host {
    async fn existing(
        &self,
        _store: &MemoryIngest,
        cx: &mut MemoryCx,
        _tenant: &str,
        ns: i32,
        title: &str,
    ) -> Result<Option<HeldPage>, IngestError> {
        let records = &cx.state.partitions[&PAGES].records;
        let mut by_key: BTreeMap<String, Vec<&Record>> = BTreeMap::new();
        for r in records {
            if r.header().payload_type == PAYLOAD_PAGE {
                by_key
                    .entry(r.header().key.clone().unwrap_or_default())
                    .or_default()
                    .push(r);
            }
        }
        for (key, recs) in by_key {
            let mut current_title = None;
            let mut model = String::new();
            let mut revisions = Vec::new();
            let mut current_text = None;
            for r in &recs {
                let c = page_json(r).unwrap();
                if c["op"] == "create" || c["op"] == "move" {
                    current_title = Some((
                        i32::try_from(c["ns"].as_i64().unwrap()).unwrap(),
                        c["title"].as_str().unwrap().to_string(),
                    ));
                }
                if let Some(m) = c["model"].as_str() {
                    model = m.to_string();
                }
                if c["op"] == "create" || c["op"] == "edit" {
                    let text = text_of(r);
                    revisions.push(HeldRevision {
                        time: c["source_time"]
                            .as_str()
                            .map_or(r.header().appended_at, micros_of),
                        sha1: text.as_deref().map(sha1_base36).unwrap_or_default(),
                        erased: false,
                    });
                    current_text = text;
                }
            }
            if current_title == Some((ns, title.to_string())) {
                return Ok(Some(HeldPage {
                    page_id: key.parse().unwrap(),
                    model,
                    revisions,
                    current_text,
                    newest: recs.last().map(|r| r.header().offset).unwrap_or_default(),
                }));
            }
        }
        Ok(None)
    }

    async fn erased_before(
        &self,
        _store: &MemoryIngest,
        _cx: &mut MemoryCx,
        _tenant: &str,
        _ns: i32,
        _title: &str,
    ) -> Result<Vec<u64>, IngestError> {
        Ok(Vec::new())
    }

    async fn at_write(
        &self,
        _store: &MemoryIngest,
        cx: &mut MemoryCx,
        _tenant: &str,
        page: &HeldPage,
    ) -> Result<AtWrite, IngestError> {
        let key = page.page_id.to_string();
        let newest = cx.state.partitions[&PAGES]
            .records
            .iter()
            .rev()
            .find(|r| r.header().key.as_deref() == Some(key.as_str()))
            .map(|r| r.header().offset);
        Ok(if newest == Some(page.newest) {
            AtWrite::Unchanged
        } else {
            AtWrite::Changed
        })
    }
}

/// [`Host`], a page standing as it is told to, the first answer first, and then as it is.
struct Told(Mutex<Vec<AtWrite>>);

impl ImportHost<MemoryIngest> for Told {
    async fn existing(
        &self,
        store: &MemoryIngest,
        cx: &mut MemoryCx,
        tenant: &str,
        ns: i32,
        title: &str,
    ) -> Result<Option<HeldPage>, IngestError> {
        Host.existing(store, cx, tenant, ns, title).await
    }

    async fn erased_before(
        &self,
        store: &MemoryIngest,
        cx: &mut MemoryCx,
        tenant: &str,
        ns: i32,
        title: &str,
    ) -> Result<Vec<u64>, IngestError> {
        Host.erased_before(store, cx, tenant, ns, title).await
    }

    async fn at_write(
        &self,
        store: &MemoryIngest,
        cx: &mut MemoryCx,
        tenant: &str,
        page: &HeldPage,
    ) -> Result<AtWrite, IngestError> {
        let told = self.0.lock().unwrap().pop();
        match told {
            Some(s) => Ok(s),
            None => Host.at_write(store, cx, tenant, page).await,
        }
    }
}

/// [`Host`], with the texts of the revisions of these times erased, and those of a page
/// deleted under every title.
struct Erased {
    here: Vec<u64>,
    before: Vec<u64>,
}

impl ImportHost<MemoryIngest> for Erased {
    async fn existing(
        &self,
        store: &MemoryIngest,
        cx: &mut MemoryCx,
        tenant: &str,
        ns: i32,
        title: &str,
    ) -> Result<Option<HeldPage>, IngestError> {
        let mut page = Host.existing(store, cx, tenant, ns, title).await?;
        for r in page.iter_mut().flat_map(|p| &mut p.revisions) {
            if self.here.contains(&r.time) {
                r.erased = true;
                r.sha1.clear();
            }
        }
        Ok(page)
    }

    async fn erased_before(
        &self,
        _store: &MemoryIngest,
        _cx: &mut MemoryCx,
        _tenant: &str,
        _ns: i32,
        _title: &str,
    ) -> Result<Vec<u64>, IngestError> {
        Ok(self.before.clone())
    }

    async fn at_write(
        &self,
        store: &MemoryIngest,
        cx: &mut MemoryCx,
        tenant: &str,
        page: &HeldPage,
    ) -> Result<AtWrite, IngestError> {
        Host.at_write(store, cx, tenant, page).await
    }
}

fn import() -> Import {
    Import {
        source: "upload".into(),
        version: Some("pages.xml".into()),
        history: true,
        summary: None,
        job_id: None,
        left_out: Vec::new(),
        keep_model: std::collections::BTreeSet::new(),
    }
}

/// One page record: (op, source_revid, text, actor, comment).
type Row = (
    String,
    Option<u64>,
    Option<String>,
    Option<String>,
    Option<String>,
);

/// The page records of a title, in order.
fn history(store: &MemoryIngest, page_id: u64) -> Vec<Row> {
    store
        .records(PAGES)
        .iter()
        .filter(|r| r.header().key.as_deref() == Some(&page_id.to_string()))
        .map(|r| {
            let c = page_json(r).unwrap();
            let att = r
                .body()
                .part(2)
                .and_then(|p| p.value().ok().flatten())
                .and_then(|v| v.to_json().ok())
                .unwrap_or_default();
            let comment = r
                .body()
                .part(1)
                .and_then(|p| p.value().ok().flatten())
                .and_then(|v| v.to_json().ok())
                .and_then(|v| v.as_str().map(str::to_string));
            (
                c["op"].as_str().unwrap().to_string(),
                c["source_revid"].as_u64(),
                text_of(r),
                att["actor"].as_str().map(str::to_string),
                comment,
            )
        })
        .collect()
}

fn events(store: &MemoryIngest) -> Vec<(String, serde_json::Value)> {
    store
        .records(TENANT_LOG)
        .iter()
        .filter_map(page_json)
        .map(|c| {
            (
                c["action"].as_str().unwrap().to_string(),
                c["params"].clone(),
            )
        })
        .collect()
}

#[test]
#[allow(clippy::too_many_lines)]
fn an_import_mints_ids_keeps_timestamps_and_attributes_authors() {
    pollster::block_on(async {
        let (store, pipeline) = setup();
        let pages = vec![
            ImportPage {
                ns: 0,
                title: "Alpha".into(),
                revisions: vec![
                    // Out of order in the file; the job orders them by timestamp.
                    revision(
                        1002,
                        3,
                        "two",
                        Author::Surrogate {
                            kind: "imported".into(),
                            raw: "wp>Jane".into(),
                        },
                    ),
                    revision(1001, 1, "one", Author::Actor("lb:7".into())),
                    revision(
                        1003,
                        5,
                        "three",
                        Author::Surrogate {
                            kind: "imported".into(),
                            raw: "wp>Jane".into(),
                        },
                    ),
                ],
            },
            ImportPage {
                ns: 4,
                title: "About".into(),
                revisions: vec![revision(9, 2, "about", Author::Hidden)],
            },
            ImportPage {
                ns: 0,
                title: "Empty".into(),
                revisions: vec![],
            },
        ];
        let out = run_import(
            &store,
            &pipeline,
            &Host,
            TENANT,
            Attestation::by("lb:1"),
            import(),
            pages,
            NOW,
        )
        .await
        .unwrap();
        assert_eq!(
            (
                out.counts.created,
                out.counts.revisions,
                out.counts.rejected
            ),
            (2, 4, 1)
        );
        assert_eq!(out.rejects.len(), 1);
        assert!(out.rejects[0].reason.contains("no revisions"));
        let created: Vec<_> = out.pages.iter().filter(|p| p.created).collect();
        assert_eq!(created.len(), 2);
        let alpha = created[0].page_id;
        assert_eq!((created[0].ns, created[0].title.as_str()), (0, "Alpha"));
        assert_ne!(alpha, created[1].page_id);
        assert_eq!((created[0].revisions, created[0].present), (3, 0));

        let h = history(&store, alpha);
        assert_eq!(h.len(), 3);
        assert_eq!(h[0].0, "create");
        assert_eq!(
            (h[0].1, h[1].1, h[2].1),
            (Some(1001), Some(1002), Some(1003)),
            "in timestamp order"
        );
        assert_eq!(h[0].2.as_deref(), Some("one"));
        assert_eq!(
            h[0].3.as_deref(),
            Some("lb:7"),
            "a registered issuer's account"
        );
        assert_eq!(h[1].3.as_deref(), Some("actor:1"), "an imported surrogate");
        assert_eq!(
            h[2].3.as_deref(),
            Some("actor:1"),
            "the same raw value, once"
        );
        assert_eq!(h[0].4.as_deref(), Some("edit 1001"));
        // The content keeps the source's revision ID, parent and time; the record's own
        // revision ID is the tenant's.
        let first = store
            .records(PAGES)
            .into_iter()
            .find(|r| r.header().key.as_deref() == Some(&alpha.to_string()))
            .unwrap();
        let c = page_json(&first).unwrap();
        assert_eq!(c["source_time"], "2026-01-01T00:00:00Z");
        assert_eq!(c["source_revid"], 1001);
        assert_eq!(c["ns"], 0);
        assert_eq!(c["title"], "Alpha");
        assert_eq!(c["model"], "wikitext");
        assert_eq!(first.header().revid, Some(1), "the tenant's own sequence");
        let second = &store.records(PAGES)[1];
        assert_eq!(page_json(second).unwrap()["source_parentid"], 1001);
        // The surrogate's record names what it stands for.
        let actors = store.records(ACTORS);
        assert_eq!(actors.len(), 1);
        assert_eq!(
            page_json(&actors[0]).unwrap(),
            json!({"kind": "imported", "status": "active", "raw": "wp>Jane"})
        );
        // A hidden author: no actor.
        let about = history(&store, created[1].page_id);
        assert_eq!(about[0].3, None);
        // The job's records.
        let ev = events(&store);
        assert_eq!(ev[0].0, "start");
        assert_eq!(ev[0].1["mode"], "import");
        assert_eq!(ev[0].1["graph"], "pages");
        assert_eq!(ev[0].1["args"]["history"], "full");
        // The rejected lines are in a record of their own, before the finish (0126 A32).
        assert_eq!(ev[1].0, "rejected-lines");
        assert_eq!(ev[1].1["rejects"].as_array().unwrap().len(), 1);
        assert_eq!(ev[2].0, "finish");
        assert_eq!(ev[2].1["import"]["created"], 2);
        assert_eq!(ev[2].1["counts"]["rejected"], 1);
        assert!(ev[2].1.get("rejects").is_none());
    });
}

/// 0008 §9.4 (0126 A67): a page whose current text is hidden is left out where the
/// restoring edit would write that text again, and is taken where the file's own revision
/// becomes the current one; a page that changed while it was being imported is imported
/// from the start, the authors minted with it too, and is left out when it never stands
/// still. Nothing of a page left out is written.
#[test]
fn a_page_is_written_as_it_stands_and_no_hidden_text_twice() {
    pollster::block_on(async {
        let (store, pipeline) = setup();
        let run = |day: u64, told: Vec<AtWrite>| {
            let host = Told(Mutex::new(told));
            let page = ImportPage {
                ns: 0,
                title: "Alpha".into(),
                revisions: vec![revision(
                    day,
                    day,
                    &format!("day {day}"),
                    Author::Surrogate {
                        kind: "imported".into(),
                        raw: format!("wp>Day {day}"),
                    },
                )],
            };
            let (store, pipeline) = (&store, &pipeline);
            async move {
                run_import(
                    store,
                    pipeline,
                    &host,
                    TENANT,
                    Attestation::by("lb:1"),
                    import(),
                    vec![page],
                    NOW,
                )
                .await
                .unwrap()
            }
        };
        let id = run(5, Vec::new()).await.pages[0].page_id;

        let out = run(3, vec![AtWrite::Hidden]).await;
        assert_eq!((out.counts.rejected, out.counts.merged), (1, 0));
        assert!(
            out.rejects[0].reason.contains("hidden"),
            "{:?}",
            out.rejects
        );
        assert_eq!(history(&store, id).len(), 1);

        let out = run(7, vec![AtWrite::Hidden]).await;
        assert_eq!((out.counts.rejected, out.counts.restored), (0, 0));
        assert_eq!(history(&store, id)[1].2.as_deref(), Some("day 7"));

        let minted = store.records(ACTORS).len();
        let out = run(3, vec![AtWrite::Changed; 2]).await;
        assert_eq!((out.counts.rejected, out.counts.restored), (0, 1));
        let h = history(&store, id);
        assert_eq!(h.len(), 4);
        assert_eq!(h[3].2.as_deref(), Some("day 7"));
        let actors = store.records(ACTORS);
        assert_eq!(
            actors.len(),
            minted + 1,
            "what was rolled back is not there"
        );
        assert_eq!(h[2].3, actors.last().unwrap().header().key, "minted again");

        let out = run(2, vec![AtWrite::Changed; 100]).await;
        assert_eq!((out.counts.rejected, out.counts.merged), (1, 0));
        assert_eq!(history(&store, id).len(), 4);
        assert_eq!(store.records(ACTORS).len(), minted + 1);
    });
}

/// 0008 §9.1 (A60): an author minted for a page that is left out went with its unit of
/// work, so the page after it, by the same author, has an actor with a record.
#[test]
fn a_page_left_out_takes_its_authors_along() {
    pollster::block_on(async {
        let (store, pipeline) = setup();
        let page = |title: &str, day: u64, author: Author| ImportPage {
            ns: 0,
            title: title.into(),
            revisions: vec![revision(day, day, &format!("day {day}"), author)],
        };
        let run = async |told: Vec<AtWrite>, pages: Vec<ImportPage>| {
            run_import(
                &store,
                &pipeline,
                &Told(Mutex::new(told)),
                TENANT,
                Attestation::by("lb:1"),
                import(),
                pages,
                NOW,
            )
            .await
            .unwrap()
        };
        let held = page("Alpha", 5, Author::Actor("lb:7".into()));
        run(Vec::new(), vec![held]).await;
        for (name, told) in [
            ("wp>Jane", vec![AtWrite::Hidden]),
            ("wp>Joan", vec![AtWrite::Changed; 9]),
        ] {
            let author = || Author::Surrogate {
                kind: "imported".into(),
                raw: name.into(),
            };
            let pages = vec![page("Alpha", 3, author()), page(name, 1, author())];
            let out = run(told, pages).await;
            assert_eq!((out.counts.rejected, out.counts.created), (1, 1));
            let by = history(&store, out.pages[0].page_id)[0].3.clone();
            let actors: Vec<Option<String>> = store
                .records(ACTORS)
                .iter()
                .filter(|r| page_json(r).unwrap()["raw"] == name)
                .map(|r| r.header().key.clone())
                .collect();
            assert_eq!(actors, [by], "one record of {name}, and the page by it");
        }
    });
}

/// 01 §3.5: no record holds a null character, so a page whose title, text, comment or author
/// does is rejected whole, and the others are imported.
#[test]
fn a_page_with_a_null_character_is_rejected_and_the_rest_imported() {
    pollster::block_on(async {
        let (store, pipeline) = setup();
        let page = |title: &str, text: &str, comment: &str, author: &str| {
            let author = Author::Surrogate {
                kind: "imported".into(),
                raw: author.into(),
            };
            let mut r = revision(1, 1, text, author);
            r.comment = Some(comment.into());
            ImportPage {
                ns: 0,
                title: title.into(),
                revisions: vec![r],
            }
        };
        let mut file = import();
        file.summary = Some("from\0there".into());
        let out = run_import(
            &store,
            &pipeline,
            &Host,
            TENANT,
            Attestation::by("lb:1"),
            file,
            vec![
                page("A\0", "t", "c", "wp>Jane"),
                page("B", "t\0", "c", "wp>Jane"),
                page("C", "t", "c\0", "wp>Jane"),
                page("D", "t", "c", "wp>\0"),
                page("E", "t", "c", "wp>Jane"),
            ],
            NOW,
        )
        .await
        .unwrap();
        assert_eq!((out.counts.rejected, out.counts.created), (4, 1));
        let said = |r: &scatter_ingest::Reject| r.reason.contains("holds the null character");
        assert!(out.rejects.iter().all(said), "{:?}", out.rejects);
        assert_eq!(store.records(PAGES).len(), 1);
    });
}

/// 0008 §9.4 (A60; 0126 A67): a file writes whole seconds, so a revision is present where
/// the page holds one of its second with its text, whatever microsecond it was saved at;
/// where the page holds an erased one of its second, or a page deleted under the title
/// did, whatever its text; and, hidden by its source, where the page holds any.
#[test]
#[allow(clippy::too_many_lines)]
fn a_revision_is_told_by_its_second_and_an_erased_one_by_that_alone() {
    pollster::block_on(async {
        let (store, pipeline) = setup();
        let author = || Author::Actor("lb:7".into());
        let page = |revisions: Vec<ImportRevision>| ImportPage {
            ns: 0,
            title: "Alpha".into(),
            revisions,
        };
        // The first import runs before the edit saved here, and the rest after it.
        let clock = std::cell::Cell::new(stamp(4).1);
        let run = async |here: Vec<u64>, before: Vec<u64>, page: ImportPage| {
            run_import(
                &store,
                &pipeline,
                &Erased { here, before },
                TENANT,
                Attestation::by("lb:1"),
                import(),
                vec![page],
                clock.get(),
            )
            .await
            .unwrap()
        };
        // Two of one second with one text are both written where the page has neither.
        let file = || {
            page(vec![
                revision(1, 1, "one", author()),
                revision(2, 1, "one", author()),
                revision(3, 3, "three", author()),
            ])
        };
        let out = run(Vec::new(), Vec::new(), file()).await;
        assert_eq!((out.counts.revisions, out.counts.present), (3, 0));
        let alpha = out.pages[0].page_id;

        // One saved here, some microseconds into the second its export writes.
        let mut cx = store.begin().await.unwrap();
        write_raw(
            &store,
            &pipeline,
            &mut cx,
            &Request::new(TENANT, Attestation::by("lb:2"), stamp(9).1 + 345_678),
            RawRecord {
                graph: "pages".into(),
                payload_type: PAYLOAD_PAGE.into(),
                key: Some(alpha.to_string()),
                page_id: None,
                content: Value::from_json(&json!({"op": "edit"})),
                extra: vec![Value::text("nine")],
            },
        )
        .await
        .unwrap();
        store.commit(cx).await.unwrap();
        clock.set(NOW);
        let mut hidden = revision(4, 9, "", author());
        (hidden.text, hidden.sha1) = (None, String::new());
        for saved in [revision(4, 9, "nine", author()), hidden] {
            let mut own = file();
            own.revisions.push(saved);
            let out = run(Vec::new(), Vec::new(), own).await;
            assert_eq!(
                (
                    out.counts.revisions,
                    out.counts.present,
                    out.counts.erased,
                    out.counts.restored
                ),
                (0, 4, 0, 0)
            );
        }
        // Another text of that second is another revision, and the page's own stays the
        // current one: the file cannot say which was first.
        let out = run(
            Vec::new(),
            Vec::new(),
            page(vec![revision(5, 9, "another nine", author())]),
        )
        .await;
        assert_eq!((out.counts.revisions, out.counts.restored), (1, 1));
        let written = history(&store, alpha).len();
        assert_eq!(
            history(&store, alpha)[written - 1].2.as_deref(),
            Some("nine")
        );

        // Erased here: present, whatever the file says of that second, and counted.
        let out = run(vec![stamp(1).1], Vec::new(), file()).await;
        assert_eq!(
            (
                out.counts.revisions,
                out.counts.present,
                out.counts.erased,
                out.pages[0].erased
            ),
            (0, 3, 2, 2)
        );
        assert_eq!(history(&store, alpha).len(), written);
        let finish = events(&store).last().unwrap().1["import"].clone();
        assert_eq!(
            (&finish["present"], &finish["erased"]),
            (&json!(3), &json!(2))
        );

        // Erased on a page deleted under the title: the rest is a new page, and a file with
        // nothing else brings none.
        let beta = |mut p: ImportPage| {
            p.title = "Beta".into();
            p
        };
        let before = vec![stamp(1).1 + 7];
        let out = run(Vec::new(), before.clone(), beta(file())).await;
        assert_eq!(
            (out.counts.created, out.counts.revisions, out.counts.erased),
            (1, 1, 2)
        );
        let mut gone = beta(page(vec![revision(1, 1, "one", author())]));
        gone.title = "Gamma".into();
        let out = run(Vec::new(), before, gone).await;
        assert_eq!((out.counts.created, out.counts.rejected), (0, 1));
        assert!(
            out.rejects[0].reason.contains("erased"),
            "{:?}",
            out.rejects
        );
    });
}

#[test]
#[allow(clippy::too_many_lines)]
fn a_second_run_writes_nothing_twice_and_a_merge_goes_by_timestamp() {
    pollster::block_on(async {
        let (store, pipeline) = setup();
        let author = || Author::Actor("lb:7".into());
        let page = || ImportPage {
            ns: 0,
            title: "Alpha".into(),
            revisions: vec![
                revision(1, 1, "one", author()),
                revision(2, 3, "two", author()),
                revision(3, 5, "three", author()),
            ],
        };
        // The first imports run before the edit saved here, and the rest after it.
        let clock = std::cell::Cell::new(stamp(4).1);
        let run = |pages: Vec<ImportPage>| {
            run_import(
                &store,
                &pipeline,
                &Host,
                TENANT,
                Attestation::by("lb:1"),
                import(),
                pages,
                clock.get(),
            )
        };
        let out = run(vec![page()]).await.unwrap();
        assert_eq!(out.counts.revisions, 3);
        let alpha = out.pages[0].page_id;

        // The same file again: every revision is present, nothing is written.
        let out = run(vec![page()]).await.unwrap();
        assert_eq!(
            (
                out.counts.created,
                out.counts.merged,
                out.counts.revisions,
                out.counts.present,
                out.counts.restored
            ),
            (0, 1, 0, 3, 0)
        );
        assert!(!out.pages[0].created);
        assert_eq!(out.pages[0].page_id, alpha);
        assert_eq!(history(&store, alpha).len(), 3);

        // A local edit after the import, then a file with one older revision the page
        // lacks and one newer: the older goes into the history, the newer becomes
        // current; no restoring edit.
        let mut cx = store.begin().await.unwrap();
        let mut request = Request::new(TENANT, Attestation::by("lb:2"), stamp(4).1 + 1);
        request.comment = Some("local".into());
        write_raw(
            &store,
            &pipeline,
            &mut cx,
            &request,
            RawRecord {
                graph: "pages".into(),
                payload_type: PAYLOAD_PAGE.into(),
                key: Some(alpha.to_string()),
                page_id: None,
                content: Value::from_json(&json!({"op": "edit"})),
                extra: vec![Value::text("local text")],
            },
        )
        .await
        .unwrap();
        store.commit(cx).await.unwrap();
        clock.set(NOW);
        let out = run(vec![ImportPage {
            ns: 0,
            title: "Alpha".into(),
            revisions: vec![
                revision(2, 3, "two", author()),
                revision(10, 4, "two and a half", author()),
                revision(11, 40, "much later", author()),
            ],
        }])
        .await
        .unwrap();
        assert_eq!(
            (
                out.counts.merged,
                out.counts.revisions,
                out.counts.present,
                out.counts.restored
            ),
            (1, 2, 1, 0)
        );
        let h = history(&store, alpha);
        assert_eq!(h.len(), 6);
        assert_eq!(h[5].2.as_deref(), Some("much later"));

        // A file whose revisions are all older than the page's current one: they go into
        // the history and the current revision is restored on top, by the job.
        let out = run(vec![ImportPage {
            ns: 0,
            title: "Alpha".into(),
            revisions: vec![revision(12, 6, "six", author())],
        }])
        .await
        .unwrap();
        assert_eq!((out.counts.revisions, out.counts.restored), (1, 1));
        assert!(out.pages[0].restored);
        let h = history(&store, alpha);
        assert_eq!(h.len(), 8);
        assert_eq!(h[6].2.as_deref(), Some("six"));
        assert_eq!(h[7].2.as_deref(), Some("much later"));
        assert_eq!(h[7].1, None, "the restoring edit is the job's own");
        assert_eq!(h[7].3.as_deref(), Some("lb:1"));
        assert_eq!(h[7].4.as_deref(), Some(RESTORE_COMMENT));
        // And once more: nothing to do.
        let out = run(vec![ImportPage {
            ns: 0,
            title: "Alpha".into(),
            revisions: vec![revision(12, 6, "six", author())],
        }])
        .await
        .unwrap();
        assert_eq!(
            (
                out.counts.revisions,
                out.counts.present,
                out.counts.restored
            ),
            (0, 1, 0)
        );
        assert_eq!(history(&store, alpha).len(), 8);
    });
}

#[test]
fn a_hidden_text_is_withheld_and_a_model_change_is_kept() {
    pollster::block_on(async {
        let (store, pipeline) = setup();
        let mut hidden = revision(1, 1, "", Author::Actor("lb:7".into()));
        hidden.text = None;
        hidden.sha1 = String::new();
        hidden.withheld = vec!["text".into(), "comment".into()];
        hidden.comment = None;
        let mut css = revision(2, 2, "body {}", Author::Actor("lb:7".into()));
        css.model = "css".into();
        let out = run_import(
            &store,
            &pipeline,
            &Host,
            TENANT,
            Attestation::by("lb:1"),
            import(),
            vec![ImportPage {
                ns: 2,
                title: "Jane/common.css".into(),
                revisions: vec![hidden, css],
            }],
            NOW,
        )
        .await
        .unwrap();
        assert_eq!(out.counts.revisions, 2);
        let recs: Vec<Record> = store
            .records(PAGES)
            .into_iter()
            .filter(|r| r.header().key.as_deref() == Some(&out.pages[0].page_id.to_string()))
            .collect();
        let first = page_json(&recs[0]).unwrap();
        assert_eq!(first["withheld"], json!(["text", "comment"]));
        assert!(recs[0].body().part(3).is_none(), "no text part");
        let second = page_json(&recs[1]).unwrap();
        assert_eq!(second["op"], "edit");
        assert_eq!(second["model"], "css");
        assert_eq!(text_of(&recs[1]).as_deref(), Some("body {}"));
    });
}

// 0008 §9.4 (A63): an importer who may not change a page's content model takes no page
// that exists to another one: it is left whole and is one of the rejects. A page that
// keeps its model in the end is written, its own newest revision being written again over
// older ones of another model, and so is a new page, whatever model it comes under.
#[test]
fn a_page_keeps_its_model_from_who_may_not_change_it() {
    pollster::block_on(async {
        let (store, pipeline) = setup();
        let by = || Author::Actor("lb:7".into());
        let page = |title: &str, revisions: Vec<ImportRevision>| ImportPage {
            ns: 4,
            title: title.into(),
            revisions,
        };
        let as_css = |id: u64, day: u64| {
            let mut r = revision(id, day, "body {}", by());
            r.model = "css".into();
            r
        };
        let run = async |import: Import, pages: Vec<ImportPage>| {
            run_import(
                &store,
                &pipeline,
                &Host,
                TENANT,
                Attestation::by("lb:1"),
                import,
                pages,
                NOW,
            )
            .await
            .unwrap()
        };
        let first = run(
            import(),
            ["Changed", "Behind", "Same"]
                .map(|t| page(t, vec![revision(5, 5, "Text.", by())]))
                .into(),
        )
        .await;
        let id = |i: usize| first.pages[i].page_id;

        let file = || {
            vec![
                page("Changed", vec![as_css(6, 6)]),
                page("Behind", vec![as_css(2, 2)]),
                page("Same", vec![revision(6, 6, "More.", by())]),
                page("New", vec![revision(1, 1, "Text.", by()), as_css(2, 2)]),
            ]
        };
        let kept = Import {
            keep_model: ["Changed", "Behind", "Same", "New"]
                .map(|t| (4, t.to_string()))
                .into(),
            ..import()
        };
        let out = run(kept, file()).await;
        assert_eq!(
            out.rejects.iter().map(|r| &r.reason).collect::<Vec<_>>(),
            ["`Changed` (ns 4): you may not change its content model"]
        );
        assert_eq!(history(&store, id(0)).len(), 1, "nothing of it is written");
        assert_eq!((out.counts.merged, out.counts.created), (2, 1));
        assert_eq!(out.counts.restored, 1);
        let texts: Vec<_> = history(&store, id(1)).into_iter().map(|r| r.2).collect();
        assert_eq!(
            texts,
            ["Text.", "body {}", "Text."].map(|t| Some(t.to_string()))
        );

        // Who may change it writes the page.
        let out = run(import(), file()).await;
        assert_eq!(out.rejects, []);
        assert_eq!(history(&store, id(0)).len(), 2);
    });
}

// 0104 §4 (A8): work of the job's that follows its pages is done before its finish
// record, which carries what it returns; where it fails, the job fails, and is not left
// finished with the work undone.
#[test]
fn work_after_the_pages_is_the_jobs_too() {
    pollster::block_on(async {
        let page = |title: &str| ImportPage {
            ns: 0,
            title: title.into(),
            revisions: vec![revision(1, 1, "text", Author::Hidden)],
        };
        let (store, pipeline) = setup();
        let out = run_import_then(
            &store,
            &pipeline,
            &Host,
            TENANT,
            Attestation::by("lb:1"),
            import(),
            vec![page("Alpha")],
            NOW,
            async |job| {
                let mut extra = serde_json::Map::new();
                extra.insert("talk".into(), json!({"pages": 2, "job": job}));
                Ok(extra)
            },
        )
        .await
        .unwrap();
        let ev = events(&store);
        assert_eq!(ev.last().unwrap().0, "finish");
        assert_eq!(ev.last().unwrap().1["talk"]["pages"], 2);
        assert_eq!(ev.last().unwrap().1["talk"]["job"], out.job_id);
        assert_eq!(ev.last().unwrap().1["import"]["created"], 1);

        let (store, pipeline) = setup();
        let failed = run_import_then(
            &store,
            &pipeline,
            &Host,
            TENANT,
            Attestation::by("lb:1"),
            import(),
            vec![page("Beta")],
            NOW,
            async |_| {
                Err(IngestError::Store(
                    "the talk pages could not be written".into(),
                ))
            },
        )
        .await;
        assert!(failed.is_err());
        let ev = events(&store);
        assert_eq!(
            ev.iter().map(|e| e.0.as_str()).collect::<Vec<_>>(),
            vec!["start", "fail"]
        );
        assert!(ev[1].1["error"].as_str().unwrap().contains("talk pages"));
    });
}
