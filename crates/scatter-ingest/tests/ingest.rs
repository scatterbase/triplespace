//! The write path, bulk batches, mirror syncs and adoption against the in-memory store.

use std::collections::BTreeMap;

use scatter_ingest::adopt::{
    Adopted, AdoptedItem, AdoptedPage, Adoption, AdoptionOutcome, Author, Floors, run_adoption,
};
use scatter_ingest::memory::{MemoryCx, MemoryIngest};
use scatter_ingest::{
    Attestation, BlockEntry, BlockPayload, IngestError, IngestStore, PageHolder, RawRecord,
    Request, Sequence, SourceIds, SyncItem, run_batch, run_batch_in, run_sync, write_many,
    write_operation, write_raw,
};
use scatter_log::body::Body;
use scatter_log::cbor::Value;
use scatter_log::header::Header;
use scatter_log::record::Record;
use scatter_log::store::Draft;
use scatter_projection::{Applied, Backend, BoxFuture, Pipeline, Projection, Step};
use scatter_providers::Registry;
use scatter_wikibase_changeset::{Graph, JobHeader, Mode, Operation, ProviderOrder, Upstream};
use scatter_wikibase_model::entity::Entity;
use scatter_wikibase_model::id::EntityId;
use scatter_wikibase_model::value::DataType;
use serde_json::json;

const TENANT: &str = "librarybase";
const LOCAL: u64 = 0x11;
const PAGES: u64 = 0x12;
const TENANT_LOG: u64 = 0x13;
const ACTORS: u64 = 0x14;
const INSTANCE_LOG: u64 = 0x21;
const MIRROR_XD: u64 = 0x22;
const NOW: u64 = 1_790_000_000_000_000;

/// A projection that records what it saw, so the inline run is observable.
struct Recorder;

impl Projection<MemoryIngest> for Recorder {
    fn name(&self) -> &'static str {
        "recorder"
    }
    fn step(&self) -> Step {
        Step::Sources
    }
    fn apply<'a>(
        &'a self,
        cx: &'a mut MemoryCx,
        record: &'a Record,
    ) -> BoxFuture<'a, Result<Applied, String>> {
        Box::pin(async move {
            let h = record.header();
            cx.put(
                "seen",
                &format!("{:#x}:{}", h.partition, h.offset),
                h.key.as_deref().unwrap_or("-"),
            );
            Ok(Applied::rows(1))
        })
    }
    fn reset<'a>(
        &'a self,
        _cx: &'a mut MemoryCx,
        _partition: u64,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
}

fn setup() -> (MemoryIngest, Pipeline<MemoryIngest>) {
    let store = MemoryIngest::new();
    store.create_partition(LOCAL, TENANT, "local");
    store.create_partition(PAGES, TENANT, "pages");
    store.create_partition(TENANT_LOG, TENANT, "log");
    store.create_partition(ACTORS, TENANT, "actors");
    store.create_partition(INSTANCE_LOG, "", "log");
    store.create_partition(MIRROR_XD, "", "mirror/internetdomains");
    store.set_datatype(TENANT, "P356", DataType::ExternalId);
    store.set_datatype(TENANT, "P31", DataType::WikibaseItem);
    let pipeline = Pipeline::new().with(Recorder).unwrap();
    (store, pipeline)
}

fn registry() -> &'static Registry {
    Registry::default_registry()
}

fn entity(v: serde_json::Value) -> Entity {
    Entity::from_value(v).unwrap().entity
}

fn string_statement(p: &str, v: &str, datatype: &str) -> serde_json::Value {
    json!({"mainsnak": {"snaktype": "value", "property": p, "datavalue": {"value": v, "type": "string"}, "datatype": datatype},
        "type": "statement", "rank": "normal"})
}

fn item(id: &str, label: &str, claims: &serde_json::Value) -> serde_json::Value {
    json!({"type": "item", "id": id, "labels": {"en": {"language": "en", "value": label}}, "claims": claims})
}

fn op(v: serde_json::Value) -> Operation {
    serde_json::from_value(v).unwrap()
}

fn operation_of(record: &Record) -> Operation {
    scatter_log::cbor::from_value(record.body().content().value().unwrap().unwrap()).unwrap()
}

fn events(store: &MemoryIngest, partition: u64) -> Vec<(String, String)> {
    store
        .records(partition)
        .iter()
        .filter(|r| r.header().payload_type == "scatter:v0/logevent")
        .map(|r| {
            let v = r.body().content().value().unwrap().unwrap();
            (
                v.get("action")
                    .and_then(Value::as_text)
                    .unwrap()
                    .to_string(),
                r.header().key.clone().unwrap(),
            )
        })
        .collect()
}

fn params_of(record: &Record) -> serde_json::Value {
    let mut params = record
        .body()
        .content()
        .value()
        .unwrap()
        .unwrap()
        .get("params")
        .unwrap()
        .to_json()
        .unwrap();
    // A head's root covers the records' salted leaves, so no two runs share it; its size
    // and graph are compared (0006 A36).
    if let Some(heads) = params
        .get_mut("heads")
        .and_then(serde_json::Value::as_array_mut)
    {
        for h in heads {
            if let Some(o) = h.as_object_mut() {
                o.remove("root");
                if let Some(sealed) = o
                    .get_mut("sealed")
                    .and_then(serde_json::Value::as_object_mut)
                {
                    sealed.remove("root");
                }
            }
        }
    }
    params
}

// --- the write path ----------------------------------------------------------------------

#[test]
#[allow(clippy::too_many_lines)]
fn writes_take_ids_keys_and_project_inline() {
    pollster::block_on(async {
        let (store, pipeline) = setup();
        let request = Request::new(TENANT, Attestation::by("librarybase:1"), NOW);
        let mut cx = store.begin().await.unwrap();
        let create =
            op(json!({"op": "create", "id": "Q1", "entity": item("Q1", "One", &json!({}))}));
        let w = write_operation(&store, &pipeline, &mut cx, &request, &create, registry())
            .await
            .unwrap();
        assert_eq!(w.partition, LOCAL);
        let h: &Header = w.record.header();
        assert_eq!(
            (h.offset, h.revid, h.page_id, h.key.as_deref()),
            (0, Some(1), Some(1), Some("Q1"))
        );
        assert_eq!(h.payload_type, "scatter:v0/changeset");
        assert_eq!(w.inline.rows, 1, "the recorder ran inline");
        // A second write to the same key keeps the page ID, takes the next revision.
        let add = op(json!({"op": "add", "id": "Q1", "labels": {"fr": "Un"}}));
        let w2 = write_operation(&store, &pipeline, &mut cx, &request, &add, registry())
            .await
            .unwrap();
        assert_eq!(
            (
                w2.offset(),
                w2.record.header().revid,
                w2.record.header().page_id
            ),
            (1, Some(2), Some(1))
        );
        // A stale base offset is a conflict (0006 §8).
        let mut stale = request.clone();
        stale.base_offset = Some(0);
        let err = write_operation(&store, &pipeline, &mut cx, &stale, &add, registry())
            .await
            .unwrap_err();
        assert!(
            matches!(
                err,
                IngestError::Conflict {
                    base: 0,
                    latest: 1,
                    ..
                }
            ),
            "{err}"
        );
        let mut fresh = request.clone();
        fresh.base_offset = Some(1);
        write_operation(&store, &pipeline, &mut cx, &fresh, &add, registry())
            .await
            .unwrap();
        // A page's statements go to `pages`.
        let page = op(
            json!({"op": "add", "page": 77, "claims": {"P31": [{"mainsnak": {"snaktype": "somevalue", "property": "P31", "datatype": "wikibase-item"}, "type": "statement", "rank": "normal"}]}}),
        );
        let wp = write_operation(&store, &pipeline, &mut cx, &request, &page, registry())
            .await
            .unwrap();
        assert_eq!(wp.partition, PAGES);
        assert_eq!(wp.record.header().key.as_deref(), Some("77"));
        assert_eq!(
            wp.record.header().page_id,
            Some(2),
            "a fresh page ID for a new key"
        );
        // A keyed subject is keyed by a surrogate, minted and recorded in the instance log.
        let domain =
            op(json!({"op": "add", "id": "domain:example.org", "labels": {"en": "Example"}}));
        let wd = write_operation(&store, &pipeline, &mut cx, &request, &domain, registry())
            .await
            .unwrap();
        assert_eq!(wd.record.header().key.as_deref(), Some("domain#1"));
        let again = write_operation(&store, &pipeline, &mut cx, &request, &domain, registry())
            .await
            .unwrap();
        assert_eq!(
            again.record.header().key.as_deref(),
            Some("domain#1"),
            "reused"
        );
        assert_eq!(again.record.header().page_id, wd.record.header().page_id);
        // A mirror put goes to the provider's partition with a provider-ranged revid.
        let put = op(
            json!({"op": "put", "id": "XDQ5", "entity": item("XDQ5", "Five", &json!({})), "upstream": {"revid": 900}}),
        );
        let wm = write_operation(&store, &pipeline, &mut cx, &request, &put, registry())
            .await
            .unwrap();
        assert_eq!(wm.partition, MIRROR_XD);
        let xd = registry().by_slug("internetdomains").unwrap().number;
        assert_eq!(
            wm.record.header().revid,
            Some((u64::from(xd) << 40) | 0x384)
        );
        // Not record-shaped: refused.
        let bulk = op(json!({"op": "retain", "ids": ["Q1"], "policy": "retain"}));
        assert!(
            write_operation(&store, &pipeline, &mut cx, &request, &bulk, registry())
                .await
                .is_err()
        );
        store.commit(cx).await.unwrap();

        let instance_log = store.records(INSTANCE_LOG);
        assert_eq!(instance_log.len(), 1);
        assert_eq!(
            instance_log[0].header().payload_type,
            "scatter:v0/keyed-surrogate"
        );
        assert_eq!(instance_log[0].header().key.as_deref(), Some("domain#1"));
        let mapping = instance_log[0].body().content().value().unwrap().unwrap();
        assert_eq!(
            mapping.get("key").and_then(Value::as_text),
            Some("example.org")
        );
        assert_eq!(store.records(LOCAL).len(), 5);
        assert_eq!(
            store.state().rows.len(),
            8,
            "every record was projected inline"
        );
        // Rollback leaves nothing.
        let mut cx = store.begin().await.unwrap();
        write_operation(&store, &pipeline, &mut cx, &request, &add, registry())
            .await
            .unwrap();
        store.rollback(cx).await.unwrap();
        assert_eq!(store.records(LOCAL).len(), 5);
    });
}

/// One write in a test's unit of work.
/// 01 §2.4; 0015 §1: a signed write is verified by the store against the bytes about to
/// be appended, and a store that holds no keys refuses it, naming those bytes; a block
/// write refuses a signed request rather than drop its signature.
#[test]
fn a_signature_is_verified_or_the_write_refused() {
    use scatter_ingest::write::ClientSignature;
    pollster::block_on(async {
        let (store, pipeline) = setup();
        let mut request = Request::new(TENANT, Attestation::by("librarybase:1"), NOW);
        request.comment = Some("why".into());
        request.signature = Some(ClientSignature {
            key: "k".into(),
            alg: "ed25519".into(),
            sig: vec![0; 64],
        });
        assert_eq!(
            request
                .signature
                .as_ref()
                .unwrap()
                .to_value()
                .encode()
                .unwrap()[0],
            0xa3,
            "`{{key, alg, sig}}`"
        );
        let mut cx = store.begin().await.unwrap();
        let create =
            op(json!({"op": "create", "id": "Q1", "entity": item("Q1", "One", &json!({}))}));
        let err = write_operation(&store, &pipeline, &mut cx, &request, &create, registry())
            .await
            .unwrap_err();
        let scatter_ingest::IngestError::BadSignature {
            content, comment, ..
        } = err
        else {
            panic!("{err}");
        };
        let stated = scatter_log::cbor::decode(&content).unwrap();
        assert_eq!(stated.get("op").and_then(|v| v.as_text()), Some("create"));
        assert_eq!(
            comment,
            scatter_log::cbor::encode(&scatter_log::cbor::Value::text("why")).unwrap()
        );
        assert_eq!(store.partition_size(&mut cx, LOCAL).await.unwrap(), 0);
        let err = scatter_ingest::write::write_many(
            &store,
            &pipeline,
            &mut cx,
            LOCAL,
            &scatter_wikibase_changeset::Graph::Local,
            &[scatter_ingest::BlockEntry {
                request: &request,
                payload: scatter_ingest::BlockPayload::Operation(&create),
            }],
            scatter_projection::Budget::NONE,
            registry(),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(err, scatter_ingest::IngestError::BadSignature { .. }),
            "{err}"
        );
        // Unsigned, the same write goes in.
        request.signature = None;
        write_operation(&store, &pipeline, &mut cx, &request, &create, registry())
            .await
            .unwrap();
    });
}

async fn write(
    (store, pipeline): (&MemoryIngest, &Pipeline<MemoryIngest>),
    cx: &mut MemoryCx,
    request: Request,
    o: Operation,
) -> Result<scatter_ingest::Written, IngestError> {
    write_operation(store, pipeline, cx, &request, &o, registry()).await
}

/// The base check per source graph (01 §7; 0006 §8, A45) and an overwrite's base (0002
/// §8.2, A50): a base in a mirror's range asserts that the key has no local record, an
/// override needs its statement still held, and an overwrite needs a current base.
#[test]
#[allow(clippy::too_many_lines)]
fn bases_are_checked_per_source_graph() {
    use scatter_wikibase_changeset::Problem;
    pollster::block_on(async {
        let (store, pipeline) = setup();
        let request = Request::new(TENANT, Attestation::by("librarybase:1"), NOW);
        let mut cx = store.begin().await.unwrap();
        let s = (&store, &pipeline);
        let create =
            op(json!({"op": "create", "id": "Q1", "entity": item("Q1", "One", &json!({}))}));
        write(s, &mut cx, request.clone(), create).await.unwrap();

        // A mirror base: the key must still have no local record.
        let mut absent = request.clone();
        absent.base_absent = true;
        let add = op(json!({"op": "add", "id": "Q1", "labels": {"fr": "Un"}}));
        let err = write(s, &mut cx, absent.clone(), add).await.unwrap_err();
        assert!(
            matches!(err, IngestError::Conflict { latest: 0, .. }),
            "{err}"
        );
        let other =
            op(json!({"op": "create", "id": "Q2", "entity": item("Q2", "Two", &json!({}))}));
        write(s, &mut cx, absent, other).await.unwrap();

        // An override: its statement must be held by a graph of its entity.
        let mut held = string_statement("P1", "x", "string");
        held["id"] = json!(MIRRORED_STATEMENT);
        let put = op(
            json!({"op": "put", "id": "XDQ1", "entity": item("XDQ1", "One", &json!({"P1": [held]})), "upstream": {"revid": 1}}),
        );
        write(s, &mut cx, request.clone(), put).await.unwrap();
        let held = op(
            json!({"op": "override", "id": "XDQ1", "statement": MIRRORED_STATEMENT, "rank": "deprecated"}),
        );
        write(s, &mut cx, request.clone(), held).await.unwrap();
        let gone = "XDQ1$00000000-0000-0000-0000-000000000000";
        let missing =
            op(json!({"op": "override", "id": "XDQ1", "statement": gone, "rank": "deprecated"}));
        let err = write(s, &mut cx, request.clone(), missing)
            .await
            .unwrap_err();
        assert!(
            matches!(&err, IngestError::Invalid(p) if matches!(p.as_slice(), [Problem::NoSuchStatement(s)] if s.as_str() == gone)),
            "{err}"
        );

        // An overwrite: Q1 is at revision 1 (offset 0); a second record makes it 3.
        let bump = op(json!({"op": "add", "id": "Q1", "labels": {"de": "Eins"}}));
        let bumped = write(s, &mut cx, request.clone(), bump).await.unwrap();
        let current = bumped.record.header().revid.unwrap();
        let overwrite = |baserevid: Option<u64>| {
            let mut o = json!({"op": "add", "id": "Q1", "entity": item("Q1", "Replaced", &json!({})),
                "match": {"P356": "10.1/x"}, "via": "create-or-add", "overwrite": true});
            if let Some(b) = baserevid {
                o["baserevid"] = json!(b);
            }
            op(o)
        };
        let err = write(s, &mut cx, request.clone(), overwrite(None))
            .await
            .unwrap_err();
        assert!(
            matches!(&err, IngestError::Invalid(p) if matches!(p.as_slice(), [Problem::OverwriteNeedsBase])),
            "{err}"
        );
        let err = write(s, &mut cx, request.clone(), overwrite(Some(1)))
            .await
            .unwrap_err();
        assert!(matches!(err, IngestError::Conflict { .. }), "stale: {err}");
        let err = write(s, &mut cx, request.clone(), overwrite(Some(999)))
            .await
            .unwrap_err();
        assert!(
            matches!(&err, IngestError::Invalid(p) if matches!(p.as_slice(), [Problem::NoSuchRevision(999)])),
            "{err}"
        );
        let err = write(s, &mut cx, request.clone(), overwrite(Some(1 << 41)))
            .await
            .unwrap_err();
        assert!(
            matches!(err, IngestError::Conflict { .. }),
            "a mirror base: {err}"
        );
        let w = write(s, &mut cx, request.clone(), overwrite(Some(current)))
            .await
            .unwrap();
        assert!(
            matches!(
                operation_of(&w.record),
                Operation::Add {
                    overwrite: true,
                    baserevid: None,
                    ..
                }
            ),
            "the base is checked, not stored (payloads.md §3.3)"
        );
    });
}

// --- bulk batches ------------------------------------------------------------------------

const BATCH: &str = r#"{"job":{"source":"citation-batch","graph":"local"}}
{"op":"create","ref":"$w1","entity":{"type":"item","id":"$w1","labels":{"en":{"language":"en","value":"A paper"}},"claims":{"P356":[{"mainsnak":{"snaktype":"value","property":"P356","datavalue":{"value":"10.1/new","type":"string"},"datatype":"external-id"},"type":"statement","rank":"normal"}]}}}
{"op":"create-or-add","ref":"$w2","match":{"P356":"10.1/known"},"entity":{"type":"item","id":"$w2","labels":{"fr":{"language":"fr","value":"Connu"}},"claims":{}}}
{"op":"create-or-add","match":{"P356":"10.1/unknown"},"entity":{"type":"item","id":"Q0","labels":{"en":{"language":"en","value":"Unknown"}},"claims":{}}}
{"op":"add","id":"$w2","claims":{"P31":[{"mainsnak":{"snaktype":"value","property":"P31","datavalue":{"value":{"entity-type":"item","id":"$w1"},"type":"wikibase-entityid"},"datatype":"wikibase-item"},"type":"statement","rank":"normal"}]}}
{"op":"retain","ids":["XDQ1","XDQ2"],"policy":"retain"}
{"op":"add","id":"Q9","page":3,"labels":{"en":"both"}}
{"op":"override","statement":"XDQ1$2F1C0000-0000-0000-0000-000000000000","rank":"deprecated"}
"#;

/// A statement of XDQ1's mirror, which `BATCH` overrides.
const MIRRORED_STATEMENT: &str = "XDQ1$2F1C0000-0000-0000-0000-000000000000";

async fn seed_known(store: &MemoryIngest, pipeline: &Pipeline<MemoryIngest>) {
    let request = Request::new(TENANT, Attestation::by("librarybase:1"), NOW);
    let mut cx = store.begin().await.unwrap();
    let known = op(
        json!({"op": "create", "id": "Q5", "entity": item("Q5", "Known", &json!({"P356": [string_statement("P356", "10.1/known", "external-id")]}))}),
    );
    write_operation(store, pipeline, &mut cx, &request, &known, registry())
        .await
        .unwrap();
    // The mirrored statement the batch overrides, which must still be there (0006 §8).
    let mut mirrored = string_statement("P1", "x", "string");
    mirrored["id"] = json!(MIRRORED_STATEMENT);
    let put = op(
        json!({"op": "put", "id": "XDQ1", "entity": item("XDQ1", "One", &json!({"P1": [mirrored]})), "upstream": {"revid": 1}}),
    );
    write_operation(store, pipeline, &mut cx, &request, &put, registry())
        .await
        .unwrap();
    store.commit(cx).await.unwrap();
    // Q5 took item number 1 from the sequence; floor it so minted IDs start at Q6.
    let mut cx = store.begin().await.unwrap();
    store
        .floor(&mut cx, TENANT, &Sequence::Entity("item".into()), 5)
        .await
        .unwrap();
    store.commit(cx).await.unwrap();
}

/// A snak that names no data type takes its property's from the type map, in a `create`
/// and in an `add`'s statements, qualifiers and references (05 §3.7; 0002 A52); one the map does not
/// know stays untyped, and a `put` keeps what its mirror served.
#[test]
fn a_batch_types_the_snaks_that_name_no_datatype() {
    pollster::block_on(async {
        let (store, pipeline) = setup();
        store.set_datatype(TENANT, "P356", DataType::ExternalId);
        let bare = |p: &str, v: &str| json!({"snaktype": "value", "property": p, "datavalue": {"value": v, "type": "string"}});
        let lines = [
            json!({"job": {"source": "citation-batch", "graph": "local"}}),
            json!({"op": "create", "ref": "$w1", "entity": {"type": "item", "id": "$w1", "claims": {
                "P356": [{"mainsnak": bare("P356", "10.1/a"), "type": "statement", "rank": "normal"}],
                "P9": [{"mainsnak": bare("P9", "unknown"), "type": "statement", "rank": "normal"}]}}}),
            json!({"op": "add", "id": "$w1", "claims": {"P356": [{"mainsnak": bare("P356", "10.1/b"),
                "qualifiers": {"P356": [bare("P356", "10.1/q")]},
                "references": [{"snaks": {"P356": [bare("P356", "10.1/r")]}}],
                "type": "statement", "rank": "normal"}]}}),
        ];
        let batch: String = lines.iter().map(|l| l.to_string() + "\n").collect();
        let out = run_batch(
            &store,
            &pipeline,
            TENANT,
            Attestation::by("librarybase:2"),
            &batch,
            &ProviderOrder::default(),
            registry(),
            NOW,
        )
        .await
        .unwrap();
        assert_eq!(out.counts.rejected, 0, "{:?}", out.rejects);
        let ops = store.operations(LOCAL);
        let mut snaks: Vec<(String, Option<DataType>)> = ops
            .iter()
            .flat_map(Operation::statements)
            .flat_map(scatter_wikibase_model::statement::Statement::snaks)
            .map(|s| (s.property.as_str().to_string(), s.datatype.clone()))
            .collect();
        snaks.sort_by(|a, b| a.0.cmp(&b.0));
        let ext = Some(DataType::ExternalId);
        assert_eq!(
            snaks,
            vec![
                ("P356".into(), ext.clone()),
                ("P356".into(), ext.clone()),
                ("P356".into(), ext.clone()),
                ("P356".into(), ext),
                ("P9".into(), None),
            ]
        );
    });
}

#[test]
#[allow(clippy::too_many_lines)]
fn a_streamed_batch_mints_matches_and_records_rejects() {
    pollster::block_on(async {
        let (store, pipeline) = setup();
        seed_known(&store, &pipeline).await;
        let out = run_batch(
            &store,
            &pipeline,
            TENANT,
            Attestation::by("librarybase:2"),
            BATCH,
            &ProviderOrder::default(),
            registry(),
            NOW,
        )
        .await
        .unwrap();
        assert_eq!(out.ids.get("$w1").map(EntityId::as_str), Some("Q6"));
        assert_eq!(
            out.ids.get("$w2").map(EntityId::as_str),
            Some("Q5"),
            "matched by DOI"
        );
        assert_eq!(out.counts.created, 2, "$w1 and the unknown create-or-add");
        assert_eq!(
            out.counts.merged, 2,
            "the matched create-or-add and the add"
        );
        assert_eq!(out.counts.other, 3, "two retains and the override");
        assert_eq!(out.counts.rejected, 1);
        assert_eq!(out.rejects.len(), 1);
        assert_eq!(out.rejects[0].line, 7);
        assert!(
            out.rejects[0]
                .reason
                .contains("exactly one of `id` and `page`"),
            "{}",
            out.rejects[0].reason
        );

        let ops = store.operations(LOCAL);
        assert_eq!(ops.len(), 1 + 7);
        match &ops[1] {
            Operation::Create {
                id: Some(id),
                entity,
                ..
            } => {
                assert_eq!(id.as_str(), "Q6");
                assert_eq!(entity.id.as_str(), "Q6");
            }
            other => panic!("{other:?}"),
        }
        match &ops[2] {
            Operation::Add {
                id: Some(id),
                labels,
                via: Some(_),
                match_key: Some(_),
                ..
            } => {
                assert_eq!(id.as_str(), "Q5");
                assert_eq!(labels["fr"], "Connu");
            }
            other => panic!("{other:?}"),
        }
        match &ops[3] {
            Operation::Create {
                id: Some(id),
                via: Some(_),
                ..
            } => assert_eq!(id.as_str(), "Q7"),
            other => panic!("{other:?}"),
        }
        match &ops[4] {
            Operation::Add {
                id: Some(id),
                claims,
                ..
            } => {
                assert_eq!(id.as_str(), "Q5");
                let s = &claims.first().unwrap().1[0];
                assert_eq!(
                    s.mainsnak
                        .data_value()
                        .unwrap()
                        .entity_id()
                        .unwrap()
                        .as_str(),
                    "Q6"
                );
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(ops[5].key().as_deref(), Some("XDQ1"));
        assert_eq!(ops[6].key().as_deref(), Some("XDQ2"));
        assert_eq!(
            ops[7].key().as_deref(),
            Some("XDQ1"),
            "the override completed from its statement"
        );
        // Every record names the job and the subsidiary.
        for r in store.records(LOCAL).iter().skip(1) {
            let a = r.body().attestation().value().unwrap().unwrap();
            assert_eq!(
                a.get("actor").and_then(Value::as_text),
                Some("librarybase:2")
            );
            assert_eq!(a.get("job").and_then(Value::as_u64), Some(out.job_id));
        }
        // The job's records in the tenant log.
        assert_eq!(
            events(&store, TENANT_LOG),
            vec![
                ("start".to_string(), "1".to_string()),
                ("rejected-lines".to_string(), "1".to_string()),
                ("finish".to_string(), "1".to_string())
            ]
        );
        // The rejected lines are in a record of their own, before the finish (0126 A32).
        let lines = params_of(&store.records(TENANT_LOG)[1]);
        assert_eq!(lines["rejects"][0]["line"], 7);
        let finish = params_of(&store.records(TENANT_LOG)[2]);
        assert_eq!(finish["counts"]["created"], 2);
        assert_eq!(finish["counts"]["rejected"], 1);
        assert!(finish.get("rejects").is_none());
        let start = params_of(&store.records(TENANT_LOG)[0]);
        assert_eq!(start["source"], "citation-batch");
        assert_eq!(start["graph"], "local");
        assert!(
            store
                .records(TENANT_LOG)
                .iter()
                .all(|r| r.header().logid.is_some())
        );
    });
}

/// A projection that fails on a record under one key, so that a write can fail.
struct Tripwire(&'static str);

impl Projection<MemoryIngest> for Tripwire {
    fn name(&self) -> &'static str {
        "tripwire"
    }
    fn step(&self) -> Step {
        Step::Sources
    }
    fn apply<'a>(
        &'a self,
        _cx: &'a mut MemoryCx,
        record: &'a Record,
    ) -> BoxFuture<'a, Result<Applied, String>> {
        Box::pin(async move {
            if record.header().key.as_deref() == Some(self.0) {
                Err(format!("`{}` trips the wire", self.0))
            } else {
                Ok(Applied::rows(0))
            }
        })
    }
    fn reset<'a>(
        &'a self,
        _cx: &'a mut MemoryCx,
        _partition: u64,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
}

/// A batch writes its operations in blocks (0013 A90), and what a streamed or an atomic
/// batch leaves is what it leaves an operation at a time (a block of one): the same
/// records, counts, IDs and rejects. A streamed block in which a write fails is written
/// again an operation at a time: the one that fails is rejected with its line, in batch
/// order with the lines that have problems, and the rest land. An atomic batch in which
/// a write fails lands nothing.
#[test]
fn a_batch_in_blocks_leaves_what_one_operation_at_a_time_leaves() {
    pollster::block_on(async {
        // `tripped` fails every write under that key: Q7 is the unknown create-or-add.
        let run = |block: usize, atomic: bool, tripped: Option<&'static str>| async move {
            let (store, _) = setup();
            let mut pipeline = Pipeline::new().with(Recorder).unwrap();
            if let Some(key) = tripped {
                pipeline = pipeline.with(Tripwire(key)).unwrap();
            }
            seed_known(&store, &pipeline).await;
            let text = if atomic {
                // Without the line that has problems, which fails an atomic batch.
                BATCH
                    .replacen(r#""graph":"local""#, r#""graph":"local","atomic":true"#, 1)
                    .lines()
                    .filter(|l| !l.contains(r#""page":3"#))
                    .fold(String::new(), |mut acc, l| {
                        acc.push_str(l);
                        acc.push('\n');
                        acc
                    })
            } else {
                BATCH.to_string()
            };
            let out = run_batch_in(
                &store,
                &pipeline,
                TENANT,
                Attestation::by("librarybase:2"),
                &text,
                &ProviderOrder::default(),
                registry(),
                NOW,
                block,
            )
            .await;
            let records: Vec<_> = store.records(LOCAL).iter().map(comparable).collect();
            let outcome = out
                .map(|o| (o.counts, o.ids, o.rejects))
                .map_err(|e| e.to_string());
            (outcome, records, events(&store, TENANT_LOG))
        };
        for atomic in [false, true] {
            for tripped in [None, Some("Q7")] {
                let one = run(1, atomic, tripped).await;
                for block in [3, 200] {
                    let blocks = run(block, atomic, tripped).await;
                    assert_eq!(
                        blocks, one,
                        "atomic {atomic}, tripped {tripped:?}, blocks of {block}"
                    );
                }
            }
        }
        // Streamed, the failing write is rejected by itself, before the line with problems.
        let (outcome, records, _) = run(200, false, Some("Q7")).await;
        let (counts, _, rejects) = outcome.unwrap();
        assert_eq!(counts.rejected, 2);
        assert_eq!(
            rejects.iter().map(|r| r.line).collect::<Vec<_>>(),
            vec![4, 7]
        );
        assert!(rejects[0].reason.contains("trips the wire"), "{rejects:?}");
        assert_eq!(
            records.len(),
            1 + 6,
            "all but the rejected operation landed"
        );
        // Atomic, nothing lands but what was there.
        let (outcome, records, _) = run(200, true, Some("Q7")).await;
        assert!(outcome.unwrap_err().contains("trips the wire"));
        assert_eq!(records.len(), 1);
    });
}

/// 06 §4.2 (0026 A15): a batch gives no item a page that another has. What the view says is
/// read with what the batch has done since, which the view does not show yet: a page given
/// on one line is taken on the next, one let go of is free, and one whose line was rejected
/// was never given. A mirror's item has its pages, an item that is the same thing shares
/// them, and the name of a site and its alias are one site. In blocks or one at a time, the
/// outcome is the same.
#[allow(clippy::too_many_lines)]
#[test]
fn a_batch_gives_no_item_another_items_page() {
    let new = |r: &str, site: &str, title: &str| {
        let sitelinks = json!({site: {"site": site, "title": title, "badges": []}});
        json!({"op": "create", "ref": r, "entity": {"type": "item", "id": r, "labels": {},
            "descriptions": {}, "aliases": {}, "claims": {}, "sitelinks": sitelinks}})
    };
    let add = |id: &str, site: &str, title: &str| json!({"op": "add", "id": id, "sitelinks": {site: {"title": title}}});
    let lines = [
        json!({"job": {"source": "links", "graph": "local"}}),
        // 2: a mirror's item has it.
        new("$a", "enwiki", "Mirrored"),
        // 3, 4: free, then taken by the line before, under the host's other name.
        new("$b", "enwiki", "New"),
        new("$c", "en.wikipedia.org", "/wiki/New"),
        // 5, 6: Q5 lets its page go, and another has it.
        json!({"op": "remove", "id": "Q5", "sitelinks": ["en.wikipedia.org"]}),
        new("$d", "enwiki", "Known"),
        // 7, 8: an item moves to another page of the host, and its old one is free.
        add("$d", "en.wikipedia.org", "/wiki/Elsewhere"),
        new("$e", "enwiki", "Known"),
        // 9, 10: the line that would have given `Spare` is rejected for its other link.
        json!({"op": "add", "id": "Q5", "sitelinks":
            {"dewiki": {"title": "Spare"}, "enwiki": {"title": "New"}}}),
        new("$f", "dewiki", "Spare"),
        // 11, 12: the same thing as the mirror's item, said after the link is given.
        new("$g", "enwiki", "Mirrored"),
        json!({"op": "same-as", "ids": ["$g", "WDQ1"]}),
        // 13: two links to one host.
        json!({"op": "add", "id": "Q5", "sitelinks":
            {"frwiki": {"title": "Un"}, "fr.wikipedia.org": {"title": "/wiki/Deux"}}}),
        // 14: Q5's cluster has it already.
        add("Q5", "frwiki", "Partner"),
        // 15: what a local record takes away is not the mirror's link.
        json!({"op": "remove", "id": "WDQ1", "sitelinks": ["enwiki"]}),
        // 16: still WDQ1's, and now $g's.
        new("$h", "enwiki", "Mirrored"),
    ];
    let text = |skip: &[usize], atomic: bool| {
        let mut out = String::new();
        for (i, l) in lines.iter().enumerate() {
            let mut l = l.clone();
            if i == 0 && atomic {
                l["job"]["atomic"] = json!(true);
            }
            if !skip.contains(&(i + 1)) {
                out.push_str(&l.to_string());
                out.push('\n');
            }
        }
        out
    };
    let run = |block: usize, text: String| async move {
        let (store, pipeline) = setup();
        seed_known(&store, &pipeline).await;
        {
            let mut state = store.state();
            let mut holds = |site: &str, title: &str, entity: &str, local: bool| {
                state.sitelinks.insert(
                    (TENANT.into(), site.into(), title.into()),
                    vec![PageHolder {
                        entity: entity.into(),
                        local,
                    }],
                );
            };
            holds("enwiki", "Mirrored", "WDQ1", false);
            holds("enwiki", "Known", "Q5", true);
            holds("frwiki", "Partner", "WDQ5", false);
            state
                .clusters
                .push((TENANT.into(), vec!["Q5".into(), "WDQ5".into()]));
        }
        let before = store.records(LOCAL).len();
        let out = run_batch_in(
            &store,
            &pipeline,
            TENANT,
            Attestation::by("librarybase:2"),
            &text,
            &ProviderOrder::default(),
            registry(),
            NOW,
            block,
        )
        .await
        .map_err(|e| e.to_string());
        (out, store.operations(LOCAL).split_off(before))
    };
    pollster::block_on(async {
        let mut outcomes = Vec::new();
        for block in [1, 3, 200] {
            let (out, ops) = run(block, text(&[], false)).await;
            let out = out.unwrap();
            let rejects: Vec<_> = out
                .rejects
                .iter()
                .map(|r| (r.line, r.reason.clone()))
                .collect();
            assert_eq!(
                rejects.iter().map(|(l, _)| *l).collect::<Vec<_>>(),
                [2, 4, 9, 13, 16],
                "blocks of {block}: {rejects:?}"
            );
            // The reason is kept in the job's record: it names no item and no page.
            assert!(rejects[0].1.contains("sitelink-conflict"), "{rejects:?}");
            assert!(
                !rejects[0].1.contains("WDQ1") && !rejects[0].1.contains("Mirrored"),
                "{rejects:?}"
            );
            assert!(rejects[3].1.contains("fr.wikipedia.org"), "{rejects:?}");
            // A host's name is written as its alias.
            assert!(
                ops.iter()
                    .any(|o| matches!(o, Operation::Add { sitelinks, .. }
                    if sitelinks.get("enwiki").is_some_and(|l| l.title == "Elsewhere"))),
                "{ops:?}"
            );
            outcomes.push((rejects, ops.len()));
        }
        assert!(outcomes.iter().all(|o| *o == outcomes[0]), "{outcomes:?}");

        for block in [1, 3, 200] {
            // An atomic batch fails with the first line that is refused, and lands nothing.
            let (out, ops) = run(block, text(&[2], true)).await;
            let e = out.unwrap_err();
            assert!(
                e.contains("line 3") && e.contains("sitelink-conflict"),
                "blocks of {block}: {e}"
            );
            assert!(ops.is_empty());
            let (out, ops) = run(block, text(&[2, 4, 9, 13, 16], true)).await;
            assert_eq!(out.unwrap().counts.rejected, 0);
            assert_eq!(ops.len(), 10);
        }
    });
}

// 06 §4.4; 0026 §3 (A18): a line that links an item to a host that is not permitted is
// rejected, naming the list, and an atomic batch fails with it.
#[test]
fn a_bulk_line_with_a_denied_host_is_rejected() {
    let text = |atomic: bool| {
        let to = |host: &str| json!({host: {"title": "/x"}});
        [
            json!({"job": {"source": "bulk/test", "graph": "local", "atomic": atomic}}),
            json!({"op": "add", "id": "Q5", "sitelinks": to("museum.example")}),
            json!({"op": "add", "id": "Q5", "sitelinks": to("library.example")}),
        ]
        .map(|l| l.to_string() + "\n")
        .concat()
    };
    let run = |text: String| async move {
        let (store, pipeline) = setup();
        seed_known(&store, &pipeline).await;
        let list = "sitelinks.hosts".to_string();
        store
            .state()
            .denied_hosts
            .insert("museum.example".into(), list);
        run_batch(
            &store,
            &pipeline,
            TENANT,
            Attestation::by("librarybase:2"),
            &text,
            &ProviderOrder::default(),
            registry(),
            NOW,
        )
        .await
        .map_err(|e| e.to_string())
    };
    pollster::block_on(async {
        let out = run(text(false)).await.unwrap();
        assert_eq!(out.rejects.len(), 1, "{:?}", out.rejects);
        assert_eq!(out.rejects[0].line, 2);
        for says in ["museum.example", "`sitelinks.hosts`", "ts-sitelink-denied"] {
            assert!(out.rejects[0].reason.contains(says), "{:?}", out.rejects);
        }
        let e = run(text(true)).await.unwrap_err();
        assert!(e.contains("ts-sitelink-denied"), "{e}");
    });
}

// 0009 A20; 04 §2.1: an ID that no entity can have is refused, and not numbered: by the write
// itself, as a problem and no error of the store's; and as the problem of its line in a batch,
// which a streamed one goes on after and an atomic one fails by.
#[test]
fn an_id_that_no_entity_can_have_is_written_by_nothing() {
    pollster::block_on(async {
        let (store, pipeline) = setup();
        let request = Request::new(TENANT, Attestation::by("librarybase:2"), NOW);
        for (id, says) in [
            ("doi:10.1000/xyz", "`doi` is a resolver"),
            (
                "isbn:9780306406157",
                "it is the ID of no keyed type and of no entity source",
            ),
        ] {
            let add = op(json!({"op": "add", "id": id, "labels": {"en": "x"}}));
            let mut cx = store.begin().await.unwrap();
            let err = write_operation(&store, &pipeline, &mut cx, &request, &add, registry())
                .await
                .unwrap_err();
            store.rollback(cx).await.unwrap();
            let IngestError::Invalid(problems) = &err else {
                panic!("{id}: {err}");
            };
            assert_eq!(problems.len(), 1);
            assert!(err.to_string().contains(says), "{err}");
        }
        assert!(store.records(LOCAL).is_empty());
        assert!(store.records(INSTANCE_LOG).is_empty(), "nothing numbered");

        let lines = [
            r#"{"op":"add","id":"domain:example.org","labels":{"en":"Example"}}"#,
            r#"{"op":"add","id":"doi:10.1000/xyz","labels":{"en":"x"}}"#,
            r#"{"op":"same-as","ids":["Q5","isbn:9780306406157"]}"#,
            r#"{"op":"add","id":"domain:example.net","labels":{"en":"Example"}}"#,
        ];
        let run = async |atomic: bool| {
            let (store, pipeline) = setup();
            let text = format!(
                "{{\"job\":{{\"source\":\"b\",\"graph\":\"local\",\"atomic\":{atomic}}}}}\n{}\n",
                lines.join("\n")
            );
            let out = run_batch(
                &store,
                &pipeline,
                TENANT,
                Attestation::by("librarybase:2"),
                &text,
                &ProviderOrder::default(),
                registry(),
                NOW,
            )
            .await;
            let keys: Vec<String> = store
                .records(LOCAL)
                .iter()
                .filter_map(|r| r.header().key.clone())
                .collect();
            (out, keys)
        };
        let (out, keys) = run(false).await;
        let out = out.unwrap();
        assert_eq!(keys, ["domain#1", "domain#2"], "the other lines land");
        let rejects: Vec<(usize, &str)> = out
            .rejects
            .iter()
            .map(|r| (r.line, r.reason.as_str()))
            .collect();
        assert_eq!(rejects.len(), 2, "{rejects:?}");
        assert_eq!(rejects[0].0, 3);
        assert!(
            rejects[0].1.contains("look up `DOI:10.1000/xyz`"),
            "{rejects:?}"
        );
        assert_eq!(rejects[1].0, 4);
        assert!(
            rejects[1]
                .1
                .contains("`isbn:9780306406157` is not an entity ID")
        );
        let (out, keys) = run(true).await;
        let err = out.unwrap_err().to_string();
        assert!(
            err.contains("line 3: `doi:10.1000/xyz` is not an entity ID"),
            "{err}"
        );
        assert!(keys.is_empty(), "{keys:?}");
    });
}

#[test]
fn an_atomic_batch_fails_as_a_whole() {
    pollster::block_on(async {
        let (store, pipeline) = setup();
        let text = BATCH.replacen(r#""graph":"local""#, r#""graph":"local","atomic":true"#, 1);
        let err = run_batch(
            &store,
            &pipeline,
            TENANT,
            Attestation::by("librarybase:2"),
            &text,
            &ProviderOrder::default(),
            registry(),
            NOW,
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("line 7"), "{err}");
        assert!(store.records(LOCAL).is_empty(), "nothing landed");
        assert_eq!(
            events(&store, TENANT_LOG),
            vec![
                ("start".to_string(), "1".to_string()),
                ("fail".to_string(), "1".to_string())
            ]
        );
        // Without the bad line it goes through in one unit of work.
        let good: String = text.lines().filter(|l| !l.contains(r#""page":3"#)).fold(
            String::new(),
            |mut acc, l| {
                acc.push_str(l);
                acc.push('\n');
                acc
            },
        );
        let out = run_batch(
            &store,
            &pipeline,
            TENANT,
            Attestation::by("librarybase:2"),
            &good,
            &ProviderOrder::default(),
            registry(),
            NOW,
        )
        .await
        .unwrap();
        assert_eq!(out.counts.rejected, 0);
        assert_eq!(store.operations(LOCAL).len(), 7);
        assert_eq!(events(&store, TENANT_LOG).len(), 4);
        // A mirror graph or a mode is not a bulk job's.
        let bad = r#"{"job":{"source":"x","graph":"mirror/internetdomains"}}"#;
        assert!(
            run_batch(
                &store,
                &pipeline,
                TENANT,
                Attestation::by("librarybase:2"),
                bad,
                &ProviderOrder::default(),
                registry(),
                NOW
            )
            .await
            .is_err()
        );
    });
}

// --- mirror sync -------------------------------------------------------------------------

fn xd_state(id: &str, label: &str, revid: u64) -> SyncItem {
    SyncItem::State {
        entity: Box::new(entity(item(
            id,
            label,
            &json!({"P1": [string_statement("P1", "a", "string")]}),
        ))),
        upstream: Upstream::revision(revid, Some("2026-10-01T00:00:00Z")),
        upstream_id: None,
        upstream_aliases: Vec::new(),
    }
}

fn sync_header(mode: Mode) -> JobHeader {
    JobHeader::mirror("internetdomains", "2026-10-01", mode)
}

#[test]
#[allow(clippy::too_many_lines)]
fn a_sync_keeps_the_cursor_and_sweeps_in_snapshot_mode() {
    pollster::block_on(async {
        let (store, pipeline) = setup();
        let actor = Attestation::by("instance:scatter");
        // A domain mapped from Q9, with a bogus upstream hash that the guard counts.
        let mut domain = entity(json!({"type": "domain", "id": "domain:example.org",
            "labels": {"en": {"language": "en", "value": "example.org"}},
            "claims": {"P1": [{"mainsnak": {"snaktype": "value", "property": "P1", "hash": "0000000000000000000000000000000000000000",
                "datavalue": {"value": "a", "type": "string"}, "datatype": "string"}, "type": "statement", "rank": "normal"}]}}));
        domain.id = EntityId::parse("domain:example.org").unwrap();
        let items = vec![
            xd_state("XDQ1", "One", 10),
            xd_state("XDQ2", "Two", 20),
            SyncItem::State {
                entity: Box::new(domain.clone()),
                upstream: Upstream::revision(30, None),
                upstream_id: Some("Q9".into()),
                upstream_aliases: Vec::new(),
            },
            SyncItem::Deleted {
                id: EntityId::parse("XDQ99").unwrap(),
                upstream: Upstream::revision(31, None),
            },
        ];
        let out = run_sync(
            &store,
            &pipeline,
            sync_header(Mode::Upsert),
            actor.clone(),
            items,
            100,
            registry(),
            NOW,
            2,
        )
        .await
        .unwrap();
        assert_eq!(out.counts.created, 3);
        assert_eq!(out.counts.unchanged, 1, "a deletion of nothing");
        let ops = store.operations(MIRROR_XD);
        assert_eq!(ops.len(), 3);
        match &ops[0] {
            Operation::Put {
                prev_upstream,
                first_seen,
                size,
                changes,
                ..
            } => {
                assert!(prev_upstream.is_none());
                assert_eq!(*first_seen, Some(NOW));
                assert!(size.is_some());
                assert_eq!(changes.as_ref().unwrap().labels["en"].added, 1);
            }
            other => panic!("{other:?}"),
        }
        match &ops[2] {
            Operation::Put {
                id,
                upstream_id,
                entity,
                ..
            } => {
                assert_eq!(id.as_str(), "domain:example.org");
                assert_eq!(upstream_id.as_deref(), Some("Q9"));
                assert!(
                    entity
                        .all_statements()
                        .next()
                        .unwrap()
                        .mainsnak
                        .hash
                        .is_some(),
                    "a differing hash is kept"
                );
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            store.records(MIRROR_XD)[2].header().key.as_deref(),
            Some("domain#1")
        );
        let log = store.records(INSTANCE_LOG);
        let kinds: Vec<&str> = log
            .iter()
            .map(|r| r.header().payload_type.as_str())
            .collect();
        assert_eq!(
            kinds,
            vec![
                "scatter:v0/logevent",
                "scatter:v0/keyed-surrogate",
                "scatter:v0/logevent"
            ]
        );
        let finish = params_of(&log[2]);
        assert_eq!(finish["hash_mismatches"]["string"], 1);
        assert_eq!(finish["counts"]["created"], 3);
        assert_eq!(
            finish["mode"],
            serde_json::Value::Null,
            "the finish carries counts; the start carries the mode"
        );
        assert_eq!(params_of(&log[0])["mode"], "upsert");

        // Re-running with the same states changes nothing; a newer state is merged with
        // the previous version and a summary; an older one is skipped.
        let mut two_new = entity(item(
            "XDQ2",
            "Two renamed",
            &json!({"P1": [string_statement("P1", "a", "string"), string_statement("P1", "b", "string")]}),
        ));
        two_new.id = EntityId::parse("XDQ2").unwrap();
        let items = vec![
            xd_state("XDQ1", "One", 10),
            SyncItem::State {
                entity: Box::new(two_new),
                upstream: Upstream::revision(25, None),
                upstream_id: None,
                upstream_aliases: Vec::new(),
            },
            xd_state("XDQ1", "Older", 5),
        ];
        let out = run_sync(
            &store,
            &pipeline,
            sync_header(Mode::Upsert),
            actor.clone(),
            items,
            100,
            registry(),
            NOW + 10,
            50,
        )
        .await
        .unwrap();
        assert_eq!(
            (out.counts.created, out.counts.merged, out.counts.unchanged),
            (0, 1, 2)
        );
        let ops = store.operations(MIRROR_XD);
        match &ops[3] {
            Operation::Put {
                id,
                prev_upstream,
                first_seen,
                prev_size,
                changes,
                upstream,
                ..
            } => {
                assert_eq!(id.as_str(), "XDQ2");
                assert_eq!(prev_upstream.as_ref().unwrap().revid, Some(20));
                assert_eq!(upstream.revid, Some(25));
                assert_eq!(*first_seen, Some(NOW), "carried from the first put");
                assert!(prev_size.is_some());
                let c = changes.as_ref().unwrap();
                assert_eq!(c.labels["en"].changed, 1);
                assert_eq!(c.claims[&EntityId::parse("P1").unwrap()].added, 1);
            }
            other => panic!("{other:?}"),
        }

        // Snapshot mode: what the job did not see is swept, within the threshold.
        let out = run_sync(
            &store,
            &pipeline,
            sync_header(Mode::Snapshot),
            actor.clone(),
            vec![xd_state("XDQ1", "One", 10)],
            5,
            registry(),
            NOW + 20,
            50,
        )
        .await
        .unwrap();
        assert_eq!(out.swept, 2, "XDQ2 and the domain");
        assert_eq!(out.counts.tombstoned, 1, "XDQ2");
        assert_eq!(
            out.counts.cleared, 1,
            "a Domain is cleared, never tombstoned"
        );
        let ops = store.operations(MIRROR_XD);
        assert!(matches!(ops[ops.len() - 2], Operation::Tombstone { .. }));
        match &ops[ops.len() - 1] {
            Operation::Put {
                id,
                entity,
                upstream_id,
                prev_upstream,
                ..
            } => {
                assert_eq!(id.as_str(), "domain:example.org");
                assert!(entity.labels.is_empty() && entity.statements.is_empty());
                assert_eq!(*upstream_id, None);
                assert_eq!(prev_upstream.as_ref().unwrap().revid, Some(30));
            }
            other => panic!("{other:?}"),
        }
        let mut cx = store.begin().await.unwrap();
        let remaining = store
            .entities_of_graph(&mut cx, "", "mirror/internetdomains")
            .await
            .unwrap();
        assert_eq!(
            remaining.len(),
            2,
            "XDQ1, and the cleared Domain, which still exists"
        );
        store.rollback(cx).await.unwrap();
        let finish = params_of(store.records(INSTANCE_LOG).last().unwrap());
        assert_eq!(finish["sweep"]["count"], 2);

        // Over the threshold, the sweep refuses and the job fails.
        let before = store.records(MIRROR_XD).len();
        let err = run_sync(
            &store,
            &pipeline,
            sync_header(Mode::Snapshot),
            actor,
            Vec::<SyncItem>::new(),
            0,
            registry(),
            NOW + 30,
            50,
        )
        .await
        .unwrap_err();
        assert!(
            matches!(
                err,
                IngestError::SweepThreshold {
                    count: 1,
                    threshold: 0
                }
            ),
            "{err}"
        );
        assert_eq!(store.records(MIRROR_XD).len(), before);
        let last = events(&store, INSTANCE_LOG).pop().unwrap();
        assert_eq!(last.0, "fail");
    });
}

fn domain_state(key: &str, owner: &str, aliases: &[&str], label: &str, revid: u64) -> SyncItem {
    let mut domain = entity(json!({"type": "domain", "id": format!("domain:{key}"),
        "labels": {"en": {"language": "en", "value": label}}}));
    domain.id = EntityId::parse(&format!("domain:{key}")).unwrap();
    SyncItem::State {
        entity: Box::new(domain),
        upstream: Upstream::revision(revid, Some("2026-10-01T00:00:00Z")),
        upstream_id: Some(owner.into()),
        upstream_aliases: aliases.iter().map(|a| (*a).to_string()).collect(),
    }
}

fn owners(store: &MemoryIngest) -> Vec<(String, String)> {
    pollster::block_on(async {
        let mut cx = store.begin().await.unwrap();
        let o = store
            .keyed_owners(&mut cx, "mirror/internetdomains")
            .await
            .unwrap();
        store.rollback(cx).await.unwrap();
        o.into_iter().map(|(u, k)| (u, k.to_string())).collect()
    })
}

fn last_put_of<'a>(ops: &'a [Operation], id: &str) -> &'a Operation {
    ops.iter()
        .rev()
        .find(|op| matches!(op, Operation::Put { id: i, .. } if i.as_str() == id))
        .unwrap_or_else(|| panic!("no put of {id}"))
}

/// 0009 §9 and architecture 05 §4.2, over four upsert jobs: an identity value that moves
/// clears the old key; an item that becomes mapped retires its foreign form; a merge into
/// a mapped item is an alias; a repeated redirect is written once; an item that stops
/// being mapped clears its key; a deleted Domain is cleared, and only once.
#[test]
#[allow(clippy::too_many_lines)]
fn a_key_mapped_sync_follows_keys_as_they_move() {
    pollster::block_on(async {
        let (store, pipeline) = setup();
        let actor = Attestation::by("instance:scatter");
        let xd = |id: &str| EntityId::parse(id).unwrap();
        let redirect = |from: &str, to: &str| SyncItem::Redirected {
            from: xd(from),
            to: xd(to),
            upstream: Upstream::revision(40, Some("2026-10-01T00:00:00Z")),
        };
        let sync = |items: Vec<SyncItem>, at: u64| {
            run_sync(
                &store,
                &pipeline,
                sync_header(Mode::Upsert),
                actor.clone(),
                items,
                100,
                registry(),
                at,
                3,
            )
        };

        // 1. Q9 owns a.example; Q5 and Q7 are foreign items; Q8 was merged into Q7.
        let out = sync(
            vec![
                domain_state("a.example", "Q9", &[], "A", 10),
                xd_state("XDQ5", "Five", 11),
                xd_state("XDQ7", "Seven", 12),
                redirect("XDQ8", "XDQ7"),
            ],
            NOW,
        )
        .await
        .unwrap();
        assert_eq!((out.counts.created, out.counts.other), (3, 1));
        assert_eq!(owners(&store), [("Q9".into(), "domain:a.example".into())]);

        // 2. Q9's identity value moves to b.example; Q5 becomes mapped to c.example, with
        // Q6 merged into it; the Q8 redirect is seen again.
        let out = sync(
            vec![
                domain_state("b.example", "Q9", &[], "B", 20),
                domain_state("c.example", "Q5", &["Q6"], "C", 21),
                xd_state("XDQ7", "Seven", 12),
                redirect("XDQ8", "XDQ7"),
            ],
            NOW + 10,
        )
        .await
        .unwrap();
        assert_eq!(out.counts.created, 2, "b.example and c.example");
        assert_eq!(out.counts.cleared, 1, "a.example, which Q9 no longer owns");
        assert_eq!(out.counts.tombstoned, 1, "XDQ5, now mapped");
        assert_eq!(out.counts.other, 0, "the redirect is already recorded");
        assert_eq!(out.counts.unchanged, 2, "XDQ7 and the redirect");
        assert_eq!(
            owners(&store),
            [
                ("Q5".into(), "domain:c.example".into()),
                ("Q9".into(), "domain:b.example".into())
            ]
        );
        let ops = store.operations(MIRROR_XD);
        match last_put_of(&ops, "domain:a.example") {
            Operation::Put {
                entity,
                upstream_id,
                ..
            } => {
                assert!(entity.labels.is_empty());
                assert_eq!(*upstream_id, None);
            }
            _ => unreachable!(),
        }
        match last_put_of(&ops, "domain:c.example") {
            Operation::Put {
                upstream_aliases, ..
            } => assert_eq!(upstream_aliases, &["Q6".to_string()]),
            _ => unreachable!(),
        }
        assert!(
            ops.iter()
                .any(|op| matches!(op, Operation::Tombstone { id, .. } if id.as_str() == "XDQ5"))
        );

        // 3. The same input again: nothing is written, nothing cleared twice.
        let before = store.records(MIRROR_XD).len();
        let out = sync(
            vec![
                domain_state("b.example", "Q9", &[], "B", 20),
                domain_state("c.example", "Q5", &["Q6"], "C", 21),
                xd_state("XDQ7", "Seven", 12),
                redirect("XDQ8", "XDQ7"),
            ],
            NOW + 20,
        )
        .await
        .unwrap();
        assert_eq!(out.counts.unchanged, 4);
        assert_eq!(store.records(MIRROR_XD).len(), before);

        // 3b. Another item is merged into Q5 while Q5 itself is not edited: the state is
        // written again at revision 21, which an earlier record already claimed, so it
        // carries the revision in its version instead.
        let out = sync(
            vec![domain_state("c.example", "Q5", &["Q6", "Q16"], "C", 21)],
            NOW + 25,
        )
        .await
        .unwrap();
        assert_eq!(out.counts.merged, 1);
        match last_put_of(&store.operations(MIRROR_XD), "domain:c.example") {
            Operation::Put {
                upstream,
                upstream_aliases,
                ..
            } => {
                assert_eq!(upstream.revid, None);
                assert_eq!(upstream.version.as_deref(), Some("21+2026-10-01"));
                assert_eq!(upstream_aliases, &["Q16".to_string(), "Q6".to_string()]);
            }
            _ => unreachable!(),
        }
        let out = sync(
            vec![domain_state("c.example", "Q5", &["Q6", "Q16"], "C", 21)],
            NOW + 26,
        )
        .await
        .unwrap();
        assert_eq!(out.counts.unchanged, 1, "and is not written again");

        // 4. Q9 stops being mapped (it is a foreign item again), and upstream deletes the
        // item behind c.example, twice.
        let deleted = || SyncItem::Deleted {
            id: xd("domain:c.example"),
            upstream: Upstream::revision(50, None),
        };
        let out = sync(
            vec![xd_state("XDQ9", "Nine", 30), deleted(), deleted()],
            NOW + 30,
        )
        .await
        .unwrap();
        assert_eq!(out.counts.created, 1, "XDQ9");
        assert_eq!(out.counts.cleared, 2, "c.example once, and b.example");
        assert_eq!(out.counts.unchanged, 1, "the second deletion");
        assert_eq!(out.counts.tombstoned, 0, "a Domain is never tombstoned");
        assert!(owners(&store).is_empty());
    });
}

// 01 §3.5: no record holds a null character. A batch's line, a sync's or a bootstrap's entity
// and an adoption's revision that holds one is rejected as any other that cannot be taken, and
// the rest are written; what a sync held of the entity stays, and its sweep leaves it.
#[test]
#[allow(clippy::too_many_lines)]
fn a_line_or_an_entity_with_a_null_character_is_rejected_and_the_rest_written() {
    const NULL: &str = "null character (U+0000)";
    let actor = || Attestation::by("instance:scatter");
    pollster::block_on(async {
        // A batch: the value, and a match key no store can look up.
        let (store, pipeline) = setup();
        seed_known(&store, &pipeline).await;
        let before = store.records(LOCAL).len();
        let text = [
            json!({"job": {"source": "bulk/\0", "graph": "local"}}),
            json!({"op": "add", "id": "Q5", "labels": {"en": "a\0b"}}),
            json!({"op": "create-or-add", "match": {"property": "P356", "value": "10.1/\0"},
                "entity": {"type": "item", "labels": {"en": {"language": "en", "value": "x"}}}}),
            json!({"op": "add", "id": "Q5", "labels": {"en": "whole"}}),
        ]
        .map(|l| l.to_string() + "\n")
        .concat();
        let out = run_batch(
            &store,
            &pipeline,
            TENANT,
            actor(),
            &text,
            &ProviderOrder::default(),
            registry(),
            NOW,
        )
        .await
        .unwrap();
        let lines: Vec<usize> = out.rejects.iter().map(|r| r.line).collect();
        assert_eq!(lines, [2, 3], "{:?}", out.rejects);
        assert!(out.rejects.iter().all(|r| r.reason.contains(NULL)));
        assert_eq!(store.records(LOCAL).len(), before + 1);

        // A sync that takes what it does not read for gone, and a bootstrap.
        let (store, pipeline) = setup();
        let sync = |items| {
            run_sync(
                &store,
                &pipeline,
                sync_header(Mode::Snapshot),
                actor(),
                items,
                100,
                registry(),
                NOW,
                2,
            )
        };
        let out = sync(vec![xd_state("XDQ1", "One", 1), xd_state("XDQ2", "Two", 2)])
            .await
            .unwrap();
        assert_eq!(out.counts.created, 2);
        let items = || vec![xd_state("XDQ1", "On\0e", 3), xd_state("XDQ2", "Too", 4)];
        let out = sync(items()).await.unwrap();
        assert_eq!((out.counts.rejected, out.counts.merged), (1, 1));
        assert_eq!(out.swept, 0, "XDQ1 was in the dump");
        let said: Vec<String> = store
            .records(INSTANCE_LOG)
            .iter()
            .map(|r| params_of(r).to_string())
            .filter(|p| p.contains(NULL))
            .collect();
        assert!(said.len() == 1 && said[0].contains("Q1: its"), "{said:?}");
        assert_eq!(store.records(MIRROR_XD).len(), 3);

        let (store, pipeline) = setup();
        let out = scatter_ingest::run_bootstrap(
            &store,
            &pipeline,
            sync_header(Mode::Upsert),
            actor(),
            registry(),
            NOW,
            2,
            1,
            |prepare| {
                let items = items().into_iter();
                items
                    .map(move |item| prepare.item(item))
                    .collect::<Vec<_>>()
            },
        )
        .await
        .unwrap();
        assert_eq!((out.counts.rejected, out.counts.created), (1, 1));
        let log = store.records(INSTANCE_LOG);
        let said = |r| params_of(r).to_string().contains("\"Q1: its");
        assert!(log.iter().any(said), "as upstream calls it");

        // An adoption: a label, and a comment.
        let (store, pipeline) = setup();
        let mut noted = adopted("Q7", "Seven", 2, 13);
        noted.comment = Some("a\0b".into());
        let out = run_adoption(
            &store,
            &pipeline,
            TENANT,
            actor(),
            adoption(true),
            vec![
                adopted("Q6", "Si\0x", 1, 12),
                noted,
                adopted("Q8", "Eight", 3, 14),
            ],
            registry(),
            NOW,
            10,
        )
        .await
        .unwrap();
        assert_eq!((out.counts.rejected, out.counts.adopted), (2, 1));
        assert_eq!(store.records(LOCAL).len(), 1);
    });
}

// --- adoption ----------------------------------------------------------------------------

fn account(key: &str, name: &str) -> Draft {
    Draft {
        appended_at: NOW,
        payload_type: "scatter:v0/actor".into(),
        key: Some(key.into()),
        revid: None,
        logid: None,
        page_id: None,
        body: Body::core(
            &Value::from_json(&json!({"kind": "registered", "name": name, "status": "active"})),
            &Value::Null,
            &Value::map(vec![(Value::text("actor"), Value::text("librarybase:2"))]),
        )
        .unwrap(),
    }
}

fn adoption(frozen: bool) -> Adoption {
    Adoption {
        issuer: TENANT.into(),
        source: "https://librarybase.org/".into(),
        version: "librarybase-20260928.json.gz".into(),
        adapter_version: Some("scatter-adapter-wikibase 0.1.0".into()),
        frozen,
        history: false,
        current_state_dump: false,
        floors: Floors {
            entity: BTreeMap::from([("item".to_string(), 1000), ("property".to_string(), 50)]),
            page: 2000,
            revision: 50_000,
            log: 700,
            user: 40,
        },
        ids: SourceIds::default(),
        accounts: vec![
            account("librarybase:1", "Owner"),
            account("librarybase:7", "Editor"),
        ],
        property_types: BTreeMap::new(),
        job_id: None,
        fail_on_hash_mismatch: false,
    }
}

fn adopted(id: &str, label: &str, revid: u64, pageid: u64) -> Adopted {
    Adopted::current(
        entity(item(id, label, &json!({}))),
        revid,
        "2026-09-20T14:02:11Z",
        pageid,
    )
}

#[test]
#[allow(clippy::too_many_lines)]
fn adoption_checks_floors_resumes_and_rejects_conflicts() {
    pollster::block_on(async {
        let (store, pipeline) = setup();
        let actor = Attestation::by("librarybase:2");
        // The owner is already there, from `instance create --adopt --owner`.
        let mut cx = store.begin().await.unwrap();
        store
            .append(&mut cx, ACTORS, account("librarybase:1", "Owner"))
            .await
            .unwrap();
        store.commit(cx).await.unwrap();

        let err = run_adoption(
            &store,
            &pipeline,
            TENANT,
            actor.clone(),
            adoption(false),
            Vec::<Adopted>::new(),
            registry(),
            NOW,
            10,
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("frozen"), "{err}");

        let items = vec![
            adopted("Q6", "Six", 41_877, 12),
            adopted("P12", "prop", 903, 40),
            adopted("Q8", "Eight", 42_000, 13),
        ];
        let mut items = items;
        items[1].id = EntityId::parse("P12").unwrap();
        items[1].entity = Some(entity(
            json!({"type": "property", "id": "P12", "datatype": "string", "labels": {"en": {"language": "en", "value": "prop"}}, "claims": {}}),
        ));
        let out = run_adoption(
            &store,
            &pipeline,
            TENANT,
            actor.clone(),
            adoption(true),
            items.clone(),
            registry(),
            NOW,
            2,
        )
        .await
        .unwrap();
        assert_eq!(out.counts.adopted, 3);
        assert_eq!(
            out.accounts, 1,
            "the owner was present; the editor was written"
        );
        assert_eq!(store.records(ACTORS).len(), 2);
        let local = store.records(LOCAL);
        assert_eq!(local.len(), 3);
        assert_eq!(local[0].header().page_id, Some(12), "the source's page ID");
        assert_eq!(local[1].header().page_id, Some(40));
        assert!(
            local[0].header().revid.unwrap() > 50_000,
            "above the revision floor"
        );
        assert!(matches!(
            operation_of(&local[0]),
            Operation::Adopt {
                source_revid: 41_877,
                ..
            }
        ));
        // The floors moved the sequences.
        let mut cx = store.begin().await.unwrap();
        assert_eq!(
            store
                .next_id(&mut cx, TENANT, &Sequence::Entity("item".into()))
                .await
                .unwrap(),
            1001
        );
        assert_eq!(
            store
                .next_id(&mut cx, TENANT, &Sequence::Page)
                .await
                .unwrap(),
            2001
        );
        assert_eq!(
            store
                .next_id(&mut cx, TENANT, &Sequence::User)
                .await
                .unwrap(),
            41
        );
        store.rollback(cx).await.unwrap();
        let log = store.records(TENANT_LOG);
        let start = params_of(&log[0]);
        assert_eq!(start["mode"], "adopt");
        assert_eq!(start["args"]["floors"]["page"], 2000);
        let finish = params_of(&log[1]);
        assert_eq!(finish["counts"]["adopted"], 3);
        assert_eq!(finish["floors"]["revision"], 50_000);
        assert_eq!(finish["accounts"], 1);

        // Re-running skips what is present and rejects a changed entity.
        let mut again = items.clone();
        again[2].entity = Some(entity(item("Q8", "Eight, changed", &json!({}))));
        again.push(adopted("Q9", "Nine", 42_100, 14));
        let out = run_adoption(
            &store,
            &pipeline,
            TENANT,
            actor.clone(),
            adoption(true),
            again,
            registry(),
            NOW + 1,
            10,
        )
        .await
        .unwrap();
        assert_eq!(
            (
                out.counts.adopted,
                out.counts.unchanged,
                out.counts.rejected
            ),
            (1, 2, 1)
        );
        assert!(out.rejects[0].reason.contains("ts-adopt-conflict"));
        assert_eq!(store.records(LOCAL).len(), 4);

        // History cannot go in front of a `--current-only` record (0035 §7).
        let mut full = adoption(true);
        full.history = true;
        let err = run_adoption(
            &store,
            &pipeline,
            TENANT,
            actor.clone(),
            full,
            vec![revision("Q6", 41_000, None, 12, Author::Job)],
            registry(),
            NOW,
            10,
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("--current-only"), "{err}");

        // Another source is refused; so is a partition with an ordinary edit.
        let mut other = adoption(true);
        other.source = "https://elsewhere.example/".into();
        let err = run_adoption(
            &store,
            &pipeline,
            TENANT,
            actor.clone(),
            other,
            Vec::<Adopted>::new(),
            registry(),
            NOW,
            10,
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("adopted from"), "{err}");
        let request = Request::new(TENANT, actor.clone(), NOW);
        let mut cx = store.begin().await.unwrap();
        write_operation(
            &store,
            &pipeline,
            &mut cx,
            &request,
            &op(json!({"op": "add", "id": "Q6", "labels": {"fr": "Six"}})),
            registry(),
        )
        .await
        .unwrap();
        store.commit(cx).await.unwrap();
        let err = run_adoption(
            &store,
            &pipeline,
            TENANT,
            actor,
            adoption(true),
            Vec::<Adopted>::new(),
            registry(),
            NOW,
            10,
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("not adoptions"), "{err}");
    });
}

/// One revision of a history adoption (0035 A12).
fn revision(id: &str, revid: u64, parent: Option<u64>, pageid: u64, author: Author) -> Adopted {
    Adopted {
        id: EntityId::parse(id).unwrap(),
        entity: Some(entity(item(id, &format!("{id} at {revid}"), &json!({})))),
        redirect: None,
        source_revid: revid,
        source_parentid: parent,
        source_time: "2026-09-20T14:02:11Z".into(),
        source_pageid: pageid,
        minor: false,
        withheld: Vec::new(),
        comment: Some(format!("edit {revid}")),
        author,
    }
}

fn attestation_of(record: &Record) -> serde_json::Value {
    record
        .body()
        .attestation()
        .value()
        .unwrap()
        .unwrap()
        .to_json()
        .unwrap()
}

#[test]
#[allow(clippy::too_many_lines)]
fn a_history_adoption_keeps_every_revision_and_its_author() {
    pollster::block_on(async {
        let (store, pipeline) = setup();
        let actor = Attestation::by("librarybase:2");
        let ip = || Author::Surrogate {
            kind: "anonymous".into(),
            raw: "192.0.2.1".into(),
        };
        let mut hidden = revision("Q6", 41_500, Some(41_000), 12, ip());
        hidden.entity = None;
        hidden.comment = None;
        hidden.withheld = vec!["content".into(), "comment".into()];
        let mut minor = revision("Q6", 41_877, Some(41_500), 12, ip());
        minor.minor = true;
        let mut merged = revision(
            "Q7",
            44_000,
            Some(43_000),
            13,
            Author::Actor("librarybase:7".into()),
        );
        merged.entity = None;
        merged.redirect = Some(EntityId::parse("Q6").unwrap());
        let history = vec![
            revision(
                "Q6",
                41_000,
                None,
                12,
                Author::Actor("librarybase:7".into()),
            ),
            hidden,
            minor,
            revision("Q7", 43_000, None, 13, Author::Hidden),
            merged,
        ];
        let mut full = adoption(true);
        full.history = true;

        // A current-state export is refused.
        let mut current = full.clone();
        current.current_state_dump = true;
        let err = run_adoption(
            &store,
            &pipeline,
            TENANT,
            actor.clone(),
            current,
            Vec::<Adopted>::new(),
            registry(),
            NOW,
            10,
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("current-state export"), "{err}");

        // A partial run, then the whole dump: the second run skips what the first wrote.
        let out = run_adoption(
            &store,
            &pipeline,
            TENANT,
            actor.clone(),
            full.clone(),
            history[..2].to_vec(),
            registry(),
            NOW,
            1,
        )
        .await
        .unwrap();
        assert_eq!(out.counts.adopted, 2);
        let out = run_adoption(
            &store,
            &pipeline,
            TENANT,
            actor.clone(),
            full.clone(),
            history.clone(),
            registry(),
            NOW,
            2,
        )
        .await
        .unwrap();
        assert_eq!(
            (
                out.counts.adopted,
                out.counts.unchanged,
                out.counts.rejected
            ),
            (3, 2, 0),
            "{:?}",
            out.rejects
        );

        let local = store.records(LOCAL);
        let revids: Vec<Option<u64>> = local.iter().map(|r| r.header().revid).collect();
        assert_eq!(
            revids,
            [
                Some(41_000),
                Some(41_500),
                Some(41_877),
                Some(43_000),
                Some(44_000)
            ],
            "every revision keeps the source's ID, below the floor"
        );
        assert_eq!(local[0].header().page_id, Some(12));
        assert_eq!(attestation_of(&local[0])["actor"], "librarybase:7");
        assert!(attestation_of(&local[0])["job"].is_u64());
        assert_eq!(
            local[0]
                .body()
                .comment()
                .value()
                .unwrap()
                .unwrap()
                .to_json()
                .unwrap(),
            "edit 41000",
            "the edit summary is the comment part"
        );
        // The IP got one surrogate for both its revisions, with its actor record.
        assert_eq!(attestation_of(&local[1])["actor"], "actor:1");
        assert_eq!(attestation_of(&local[2])["actor"], "actor:1");
        let surrogates: Vec<Record> = store
            .records(ACTORS)
            .into_iter()
            .filter(|r| r.header().key.as_deref() == Some("actor:1"))
            .collect();
        assert_eq!(surrogates.len(), 1);
        assert_eq!(
            surrogates[0]
                .body()
                .content()
                .value()
                .unwrap()
                .unwrap()
                .to_json()
                .unwrap(),
            json!({"kind": "anonymous", "status": "active", "raw": "192.0.2.1"})
        );
        // A hidden comment leaves the comment part empty; a hidden user, no actor.
        assert!(
            local[1]
                .body()
                .comment()
                .value()
                .unwrap()
                .is_none_or(|v| v == Value::Null)
        );
        assert!(matches!(
            operation_of(&local[1]),
            Operation::Adopt { entity: None, redirect: None, ref withheld, .. } if withheld.len() == 2
        ));
        let hidden = attestation_of(&local[3]);
        assert_eq!(hidden.get("actor"), None);
        assert_eq!(hidden["hidden"], true);
        assert!(matches!(
            operation_of(&local[4]),
            Operation::Adopt { redirect: Some(ref to), entity: None, .. } if to.as_str() == "Q6"
        ));
        let finish = params_of(store.records(TENANT_LOG).last().unwrap());
        assert_eq!(finish["history"], "full");

        // A revision present under its ID with other content is a conflict.
        let mut changed = history.clone();
        changed[2].minor = false;
        let out = run_adoption(
            &store,
            &pipeline,
            TENANT,
            actor,
            full,
            changed,
            registry(),
            NOW,
            10,
        )
        .await
        .unwrap();
        assert_eq!((out.counts.adopted, out.counts.rejected), (0, 1));
        assert!(out.rejects[0].reason.contains("ts-adopt-conflict"));
        assert_eq!(store.records(LOCAL).len(), 5);
    });
}

/// One revision of page `id` for an adoption; the content part is the record's op, and the
/// text the part after the three every record has.
fn page_revision(id: u64, revid: u64, author: Author) -> AdoptedPage {
    AdoptedPage {
        page_id: id,
        payload_type: "scatter:v0/page".into(),
        content: json!({"op": "edit", "ns": 0, "title": format!("Page {id}"), "source": {"revid": revid}}),
        extra: vec![Value::text(&format!("text of {revid}"))],
        source_revid: revid,
        comment: Some(format!("edit {revid}")),
        author,
    }
}

/// Erases `parts` of the records under `key`, those `of` holds of, as an erasure does: the
/// header stays, with its revision ID.
fn erase_parts(
    store: &MemoryIngest,
    partition: u64,
    key: &str,
    parts: &[usize],
    of: impl Fn(&Header) -> bool,
) {
    let mut state = store.state();
    let records = &mut state.partitions.get_mut(&partition).unwrap().records;
    for r in records {
        if r.header().key.as_deref() == Some(key) && of(r.header()) {
            let present = r.body().parts().len();
            for part in parts.iter().filter(|p| **p < present) {
                r.body_mut().erase(*part).unwrap();
            }
        }
    }
}

/// Appends the `erase` record of an erasure of `targets` in `partition` (payloads.md §6).
async fn record_erasure(store: &MemoryIngest, partition: u64, targets: serde_json::Value) {
    let mut erase = account("unused", "unused");
    erase.payload_type = "scatter:v0/erase".into();
    erase.key = None;
    erase.body = scatter_log::body::Body::core(
        &Value::from_json(&json!({"targets": targets})),
        &Value::Null,
        &Value::from_json(&json!({"actor": "librarybase:2"})),
    )
    .unwrap();
    let mut cx = store.begin().await.unwrap();
    store.append(&mut cx, partition, erase).await.unwrap();
    store.commit(cx).await.unwrap();
}

/// `(adopted, unchanged, erased, rejected)` of a run.
fn counted(out: &AdoptionOutcome) -> (u64, u64, u64, u64) {
    let c = &out.counts;
    (c.adopted, c.unchanged, c.erased, c.rejected)
}

/// 0035 §3 (A17): a page and an entity erased whole here stay gone when the adoption is run
/// again, over the same dump and over a newer one: their revisions are passed over and
/// counted, and nobody is minted for them.
#[test]
fn an_adoption_run_again_writes_nothing_back_that_was_erased_whole() {
    let by = |raw: &str| Author::Surrogate {
        kind: "anonymous".into(),
        raw: raw.into(),
    };
    let dump: Vec<AdoptedItem> = vec![
        revision("Q6", 41_000, None, 12, by("192.0.2.1")).into(),
        revision("Q6", 41_500, Some(41_000), 12, by("192.0.2.1")).into(),
        page_revision(30, 42_000, by("192.0.2.1")).into(),
        page_revision(30, 42_100, by("192.0.2.1")).into(),
        page_revision(31, 42_200, by("192.0.2.1")).into(),
    ];
    let mut newer = dump.clone();
    newer.insert(
        2,
        revision("Q6", 45_000, Some(41_500), 12, by("192.0.2.9")).into(),
    );
    newer.insert(5, page_revision(30, 45_100, by("192.0.2.9")).into());
    pollster::block_on(async {
        for history in [true, false] {
            let (store, pipeline) = setup();
            let mut job = adoption(true);
            job.history = history;
            // With the current state alone, the dump gives one revision of each.
            let items = |dump: &[AdoptedItem], only: [usize; 3]| -> Vec<AdoptedItem> {
                if history {
                    dump.to_vec()
                } else {
                    only.iter().map(|n| dump[*n].clone()).collect()
                }
            };
            let run = async |dump: Vec<AdoptedItem>, batch: usize| {
                run_adoption(
                    &store,
                    &pipeline,
                    TENANT,
                    Attestation::by("librarybase:2"),
                    job.clone(),
                    dump,
                    registry(),
                    NOW,
                    batch,
                )
                .await
                .unwrap()
            };
            let first = run(items(&dump, [1, 3, 4]), 10).await;
            assert_eq!(first.counts.erased, 0);
            assert_eq!(first.counts.adopted, if history { 5 } else { 3 });
            let finish = params_of(store.records(TENANT_LOG).last().unwrap());
            assert_eq!(finish["counts"].get("erased"), None, "none to speak of");

            for (partition, key) in [(LOCAL, "Q6"), (PAGES, "30")] {
                erase_parts(&store, partition, key, &[0, 1, 2, 3], |_| true);
            }
            record_erasure(&store, LOCAL, json!({"key": "Q6"})).await;
            let held = |store: &MemoryIngest| {
                [LOCAL, PAGES, ACTORS].map(|p| {
                    store
                        .records(p)
                        .iter()
                        .map(|r| (r.header().offset, r.body().content().is_erased()))
                        .collect::<Vec<_>>()
                })
            };
            let before = held(&store);
            // The same dump, however the job's units fall.
            for batch in [1, 2, 10] {
                let out = run(items(&dump, [1, 3, 4]), batch).await;
                let expected = if history { (0, 5, 4, 0) } else { (0, 3, 2, 0) };
                assert_eq!(counted(&out), expected, "{:?}", out.rejects);
                assert_eq!(held(&store), before, "nothing was written, {batch} a unit");
            }
            // A newer one, with a revision of each since: theirs are passed over as well.
            let out = run(items(&newer, [2, 5, 6]), 10).await;
            let expected = if history { (0, 7, 6, 0) } else { (0, 3, 2, 0) };
            assert_eq!(counted(&out), expected, "{:?}", out.rejects);
            assert_eq!(held(&store), before, "nobody was minted for them either");
            let finish = params_of(store.records(TENANT_LOG).last().unwrap());
            assert_eq!(finish["counts"]["erased"], expected.2);
            assert_eq!(finish.get("pages"), None, "no page was written to");
            assert_eq!(finish["entities"], 0);

            // One that would be rejected is passed over first: a reject can quote it.
            let mut empty = revision("Q6", 45_500, Some(45_000), 12, by("192.0.2.9"));
            empty.entity = None;
            let out = run(vec![empty.into()], 10).await;
            assert_eq!(counted(&out), (0, 1, 1, 0), "{:?}", out.rejects);
        }
    });
}

/// 0035 §3 (A17): an entity that lost its newest change set alone is still here. That
/// revision is present, and is passed over; one the source has since is adopted after it.
#[test]
fn an_erased_newest_change_set_is_present_and_the_next_is_adopted() {
    pollster::block_on(async {
        let (store, pipeline) = setup();
        let mut job = adoption(true);
        job.history = true;
        let run = async |dump: Vec<Adopted>| {
            run_adoption(
                &store,
                &pipeline,
                TENANT,
                Attestation::by("librarybase:2"),
                job.clone(),
                dump,
                registry(),
                NOW,
                10,
            )
            .await
            .unwrap()
        };
        let of = |revid, parent| revision("Q6", revid, parent, 12, Author::Job);
        let mut dump = vec![of(41_000, None), of(41_500, Some(41_000))];
        run(dump.clone()).await;
        erase_parts(&store, LOCAL, "Q6", &[0], |h| h.revid == Some(41_500));
        assert_eq!(counted(&run(dump.clone()).await), (0, 2, 1, 0));
        dump.push(of(45_000, Some(41_500)));
        assert_eq!(counted(&run(dump.clone()).await), (1, 2, 1, 0));
        let revids: Vec<_> = store
            .records(LOCAL)
            .iter()
            .map(|r| r.header().revid)
            .collect();
        assert_eq!(revids, [Some(41_000), Some(41_500), Some(45_000)]);
        // It is behind the newest now, and counts as unchanged and no more.
        assert_eq!(counted(&run(dump).await), (0, 3, 0, 0));
    });
}

/// 0035 §3 (A17): an erasure of an entity's only change set is not one of the entity,
/// though no record under its key has its content after either. The revisions the source has
/// since are adopted, until an erasure names the entity by its key.
#[test]
fn an_entity_whose_only_change_set_was_erased_gets_the_next() {
    pollster::block_on(async {
        let (store, pipeline) = setup();
        let mut job = adoption(true);
        job.history = true;
        let run = async |dump: &[Adopted]| {
            run_adoption(
                &store,
                &pipeline,
                TENANT,
                Attestation::by("librarybase:2"),
                job.clone(),
                dump.to_vec(),
                registry(),
                NOW,
                10,
            )
            .await
            .unwrap()
        };
        let of = |revid, parent| revision("Q6", revid, parent, 12, Author::Job);
        let dump = [
            of(41_000, None),
            of(41_500, Some(41_000)),
            of(45_000, Some(41_500)),
        ];
        run(&dump[..1]).await;
        erase_parts(&store, LOCAL, "Q6", &[0], |_| true);
        record_erasure(&store, LOCAL, json!({"offsets": [0]})).await;
        record_erasure(&store, LOCAL, json!({"key": "Q7"})).await;
        assert_eq!(counted(&run(&dump[..1]).await), (0, 1, 1, 0));
        assert_eq!(counted(&run(&dump[..2]).await), (1, 1, 1, 0));

        erase_parts(&store, LOCAL, "Q6", &[0], |_| true);
        record_erasure(&store, LOCAL, json!({"key": "Q6"})).await;
        assert_eq!(counted(&run(&dump).await), (0, 3, 3, 0));
    });
}

/// 0035 §3 (A17); 03 §9.10: the source is read between two units of work and not within one,
/// which holds the locks of what it writes to: each unit is written before the next
/// revision is asked for, and the last before the job's finish record.
#[test]
fn the_source_is_read_between_units_of_work() {
    const UNIT: usize = 3;
    pollster::block_on(async {
        let (store, pipeline) = setup();
        let mut job = adoption(true);
        job.history = true;
        let dump = (0..8).map(|n| page_revision(30, 42_000 + n, Author::Job));
        let written = || store.records(PAGES).len();
        let items = dump.enumerate().map(|(n, page)| {
            assert_eq!(written(), n - n % UNIT, "asked for revision {n}");
            page
        });
        let out = run_adoption(
            &store,
            &pipeline,
            TENANT,
            Attestation::by("librarybase:2"),
            job,
            items,
            registry(),
            NOW,
            UNIT,
        )
        .await
        .unwrap();
        assert_eq!(counted(&out), (8, 0, 0, 0));
        assert_eq!(written(), 8);
    });
}

/// 0035 §3 (A17): what an erasure takes of a revision beside its content, and of one that
/// is not the newest, leaves the entity or page as present as it was.
#[test]
fn an_erased_comment_author_or_older_revision_brings_nothing_back() {
    pollster::block_on(async {
        for history in [true, false] {
            let (store, pipeline) = setup();
            let mut job = adoption(true);
            job.history = history;
            let run = async |dump: Vec<AdoptedItem>| {
                run_adoption(
                    &store,
                    &pipeline,
                    TENANT,
                    Attestation::by("librarybase:2"),
                    job.clone(),
                    dump,
                    registry(),
                    NOW,
                    10,
                )
                .await
                .unwrap()
            };
            let mut dump: Vec<AdoptedItem> = vec![
                revision("Q6", 41_000, None, 12, Author::Job).into(),
                revision("Q6", 41_500, Some(41_000), 12, Author::Job).into(),
                page_revision(30, 42_000, Author::Job).into(),
                page_revision(30, 42_100, Author::Job).into(),
            ];
            if !history {
                dump = vec![dump[1].clone(), dump[3].clone()];
            }
            run(dump.clone()).await;
            erase_parts(&store, LOCAL, "Q6", &[1, 2], |_| true);
            erase_parts(&store, PAGES, "30", &[1, 2], |_| true);
            if history {
                erase_parts(&store, LOCAL, "Q6", &[0], |h| h.revid == Some(41_000));
                erase_parts(&store, PAGES, "30", &[3], |h| h.revid == Some(42_000));
            }
            let records = store.records(LOCAL).len() + store.records(PAGES).len();
            let n = dump.len() as u64;
            assert_eq!(counted(&run(dump).await), (0, n, 0, 0));
            assert_eq!(
                store.records(LOCAL).len() + store.records(PAGES).len(),
                records
            );
        }
    });
}

/// 0035 §3 (A17): a version of a file is a record under its page's key with no revision ID
/// of its own. With a version as the newest record, erased or not, the page's revisions are
/// found by the ID of the last one.
#[test]
fn a_file_page_is_present_behind_a_version_of_its_file() {
    pollster::block_on(async {
        for (history, erased) in [(true, false), (true, true), (false, false), (false, true)] {
            let (store, pipeline) = setup();
            let mut job = adoption(true);
            job.history = history;
            let run = async |dump: Vec<AdoptedPage>| {
                run_adoption(
                    &store,
                    &pipeline,
                    TENANT,
                    Attestation::by("librarybase:2"),
                    job.clone(),
                    dump,
                    registry(),
                    NOW,
                    10,
                )
                .await
                .unwrap()
            };
            let mut dump = vec![page_revision(30, 42_000, Author::Job)];
            run(dump.clone()).await;
            let mut version = account("30", "Map.png");
            version.payload_type = "scatter:v0/upload".into();
            let mut cx = store.begin().await.unwrap();
            store.append(&mut cx, PAGES, version).await.unwrap();
            store.commit(cx).await.unwrap();
            if erased {
                erase_parts(&store, PAGES, "30", &[0], |h| h.revid.is_none());
            }
            let out = run(dump.clone()).await;
            if history {
                assert_eq!(counted(&out), (0, 1, 0, 0), "{:?}", out.rejects);
                dump.push(page_revision(30, 42_100, Author::Job));
                assert_eq!(counted(&run(dump).await), (1, 1, 0, 0));
            } else {
                // What was written here on top of it is no change of the source's (A20).
                assert_eq!(counted(&out), (0, 1, 0, 0), "{:?}", out.rejects);
            }
            // Erased whole with its versions, it stays gone.
            erase_parts(&store, PAGES, "30", &[0, 1, 2, 3], |_| true);
            let out = run(vec![page_revision(30, 45_000, Author::Job)]).await;
            assert_eq!(counted(&out), (0, 1, 1, 0));
        }
    });
}

/// The numbers of a dump that an adoption writes, as the pass over it lists them.
fn ids_of(dump: &[AdoptedItem]) -> SourceIds {
    let mut ids = SourceIds::default();
    for item in dump {
        match item {
            AdoptedItem::Entity(a) => {
                ids.pages.push(a.source_pageid);
                ids.revisions.push(a.source_revid);
                let of = ids.entities.entry("item".into()).or_default();
                of.push(a.id.numeric_id().unwrap());
            }
            AdoptedItem::Page(p) => {
                ids.pages.push(p.page_id);
                ids.revisions.push(p.source_revid);
            }
        }
    }
    ids
}

/// Runs a history adoption of `dump` with its numbers and `users` listed.
async fn adopt_listed(
    store: &MemoryIngest,
    pipeline: &Pipeline<MemoryIngest>,
    dump: &[AdoptedItem],
    users: &[(u64, &str)],
    batch: usize,
) -> Result<AdoptionOutcome, IngestError> {
    let mut job = adoption(true);
    job.history = true;
    job.ids = ids_of(dump);
    job.ids.users = users.iter().map(|(n, u)| (*n, (*u).to_string())).collect();
    run_adoption(
        store,
        pipeline,
        TENANT,
        Attestation::by("librarybase:2"),
        job,
        dump.to_vec(),
        registry(),
        NOW,
        batch,
    )
    .await
}

/// Writes a page here, or an edit of one where `key` names it, and returns its page ID and
/// its revision ID.
async fn write_here(
    store: &MemoryIngest,
    pipeline: &Pipeline<MemoryIngest>,
    page: Option<u64>,
) -> (u64, u64) {
    let raw = RawRecord {
        graph: "pages".into(),
        payload_type: "scatter:v0/page".into(),
        key: page.map(|p| p.to_string()),
        page_id: page,
        content: Value::from_json(&json!({"op": "edit"})),
        extra: vec![Value::text("Written here.")],
    };
    let request = Request::new(TENANT, Attestation::by("librarybase:1"), NOW);
    let mut cx = store.begin().await.unwrap();
    let written = write_raw(store, pipeline, &mut cx, &request, raw)
        .await
        .unwrap();
    store.commit(cx).await.unwrap();
    let h = written.record.header();
    (h.page_id.unwrap(), h.revid.unwrap())
}

/// Everything a store holds: how many records each partition has, and the next number of
/// each sequence an adoption raises.
async fn holds(store: &MemoryIngest) -> (Vec<usize>, Vec<u64>) {
    let records = [LOCAL, PAGES, ACTORS, TENANT_LOG].map(|p| store.records(p).len());
    let mut cx = store.begin().await.unwrap();
    let mut next = Vec::new();
    for sequence in [
        Sequence::Page,
        Sequence::Revision,
        Sequence::User,
        Sequence::Log,
        Sequence::Entity("item".into()),
    ] {
        next.push(store.next_id(&mut cx, TENANT, &sequence).await.unwrap());
    }
    store.rollback(cx).await.unwrap();
    (records.to_vec(), next)
}

/// 0035 §4 (A20): an adoption whose dump has a page ID, a revision ID, an entity's ID or a
/// user ID that this wiki gave out itself since an earlier one is refused, and writes
/// nothing, its own record included. What the earlier one wrote is no clash, whether that
/// ran to its end or not, and neither is what was erased of it.
#[test]
fn a_number_given_out_here_refuses_the_adoption() {
    pollster::block_on(async {
        let (store, pipeline) = setup();
        let by = || Author::Actor("librarybase:7".into());
        let dump: Vec<AdoptedItem> = vec![
            revision("Q6", 41_000, None, 12, by()).into(),
            page_revision(30, 42_000, by()).into(),
            page_revision(30, 42_100, by()).into(),
            page_revision(31, 42_200, by()).into(),
        ];
        let run = async |dump: &[AdoptedItem], users: &[(u64, &str)]| {
            adopt_listed(&store, &pipeline, dump, users, 2).await
        };
        // One that stopped half way, and the same dump after it, and after an erasure.
        run(&dump[..2], &[]).await.unwrap();
        assert_eq!(counted(&run(&dump, &[]).await.unwrap()), (2, 2, 0, 0));
        erase_parts(&store, PAGES, "31", &[0, 1, 2, 3], |_| true);
        assert_eq!(counted(&run(&dump, &[]).await.unwrap()), (0, 4, 1, 0));

        let (page, _) = write_here(&store, &pipeline, None).await;
        let (_, revid) = write_here(&store, &pipeline, Some(30)).await;
        assert_eq!((page, revid), (2001, 50_002), "above the floors");
        let mut cx = store.begin().await.unwrap();
        store
            .append(&mut cx, ACTORS, account("librarybase:41", "Here"))
            .await
            .unwrap();
        store.commit(cx).await.unwrap();

        let mut newer = dump.clone();
        newer.push(page_revision(2001, 50_010, by()).into());
        newer.push(page_revision(2002, 50_002, by()).into());
        newer.push(page_revision(2003, 50_011, by()).into());
        let before = holds(&store).await;
        let refused = run(&newer, &[(41, "There"), (42, "New")])
            .await
            .unwrap_err();
        let said = refused.to_string();
        for clash in [
            "3 of the dump's IDs",
            "page 2001 is a page here",
            "revision 50002 is of a page here",
            "user `librarybase:41` is another account here",
        ] {
            assert!(said.contains(clash), "{clash}: {said}");
        }
        assert_eq!(holds(&store).await, before, "nothing was written");

        // An entity made here: its number is named before the partition is refused for it.
        let mut request = Request::new(TENANT, Attestation::by("librarybase:1"), NOW);
        request.base_absent = true;
        let create = op(json!({"op": "create", "id": "Q1001",
            "entity": item("Q1001", "Made here", &json!({}))}));
        let mut cx = store.begin().await.unwrap();
        write_operation(&store, &pipeline, &mut cx, &request, &create, registry())
            .await
            .unwrap();
        store.commit(cx).await.unwrap();
        let mut newer = dump.clone();
        newer.push(revision("Q1001", 50_020, None, 2500, by()).into());
        let said = run(&newer, &[]).await.unwrap_err().to_string();
        assert!(said.contains("`Q1001` was made here"), "{said}");
    });
}

/// 0035 §4 (A20): a wiki that was written to before its first adoption gave out the low
/// numbers, and no adoption's floors say so: they are looked for all the same, by the first
/// adoption and by a later one.
#[test]
fn a_number_given_out_before_the_first_adoption_refuses_it_too() {
    pollster::block_on(async {
        let (store, pipeline) = setup();
        let (page, revid) = write_here(&store, &pipeline, None).await;
        let clashing = [page_revision(page, 42_000, Author::Job).into()];
        let clear = [page_revision(30, 42_000, Author::Job).into()];
        for _ in 0..2 {
            let said = adopt_listed(&store, &pipeline, &clashing, &[], 10)
                .await
                .unwrap_err()
                .to_string();
            assert!(
                said.contains(&format!("page {page} is a page here")),
                "{said}"
            );
            let of_revision = [page_revision(31, revid, Author::Job).into()];
            let said = adopt_listed(&store, &pipeline, &of_revision, &[], 10)
                .await
                .unwrap_err()
                .to_string();
            assert!(said.contains(&format!("revision {revid} is")), "{said}");
            adopt_listed(&store, &pipeline, &clear, &[], 10)
                .await
                .unwrap();
        }
    });
}

/// 0035 §4, §5 (A16, A17, A20): an account of the source's that was renamed here, or lost its
/// names, is the source's still, and one made here under a number of the source's is not. An
/// account that lost its names goes by the floors of the time it was made, whatever a later
/// adoption raised them to. Where the accounts are brought as well, one that has another name
/// here refuses the adoption.
#[test]
fn an_account_of_the_source_is_known_by_the_names_it_had() {
    pollster::block_on(async {
        let (store, pipeline) = setup();
        // A second later each time, as the clock of a store goes on.
        let clock = std::cell::Cell::new(NOW);
        let later = || {
            clock.set(clock.get() + 1_000_000);
            clock.get()
        };
        let run = async |users: &[(u64, &str)], floor: u64, accounts: bool| {
            let mut job = adoption(true);
            job.floors.user = floor;
            job.ids.users = users.iter().map(|(n, u)| (*n, (*u).to_string())).collect();
            job.accounts = users
                .iter()
                .filter(|_| accounts)
                .map(|(n, name)| account(&format!("librarybase:{n}"), name))
                .collect();
            let adopted = run_adoption(
                &store,
                &pipeline,
                TENANT,
                Attestation::by("librarybase:2"),
                job,
                Vec::<Adopted>::new(),
                registry(),
                later(),
                10,
            )
            .await;
            adopted.map(|out| out.accounts)
        };
        let names = async |key: &str, name: &str| {
            let mut draft = account(key, name);
            draft.appended_at = later();
            let mut cx = store.begin().await.unwrap();
            store.append(&mut cx, ACTORS, draft).await.unwrap();
            store.commit(cx).await.unwrap();
        };
        run(&[(7, "Editor")], 40, true).await.unwrap();
        // The source went on, and had one account more.
        let more = [(7, "Editor"), (41, "There")];
        assert_eq!(run(&more, 41, true).await.unwrap(), 1);
        names("librarybase:41", "Renamed").await;
        assert_eq!(run(&more, 41, false).await.unwrap(), 0);
        let said = run(&more, 41, true).await.unwrap_err().to_string();
        assert!(
            said.contains("librarybase:41 is `There` in the dump, but the tenant has it"),
            "{said}"
        );

        // One made here, above the floor of its time. Both lose their names.
        names("librarybase:42", "Here").await;
        for key in ["librarybase:41", "librarybase:42"] {
            erase_parts(&store, ACTORS, key, &[0], |_| true);
            names(key, &format!("Vanished {key}")).await;
        }
        assert_eq!(run(&more, 41, false).await.unwrap(), 0);
        // The source went on to 43, which raises the floor past the one made here.
        let others = [(41, "There"), (43, "Third")];
        assert_eq!(run(&others, 43, false).await.unwrap(), 0);
        let users = [(41, "There"), (42, "There too")];
        let said = run(&users, 43, false).await.unwrap_err().to_string();
        assert!(said.contains("1 of the dump's IDs was given out"), "{said}");
        assert!(
            said.contains("user `librarybase:42` is another account here"),
            "{said}"
        );
    });
}

/// 0035 §4 (A20): an entity's number is drawn with no lock held, so an adoption that begins
/// before the entity is written can take it. The write is refused then, alone or in a block,
/// whether the adoption has written the number yet, will write it later or never does; the
/// next number drawn is free. An ID that was kept for the write is not refused, and neither is
/// any where nothing was ever adopted.
#[test]
fn an_entity_drawn_before_an_adoption_took_its_number_is_not_written_over_it() {
    pollster::block_on(async {
        // What is written: how many entities, the first number, whether an adoption ran, whether
        // the IDs were kept, and the entity that it is refused for.
        let cases = [
            (1, 6, true, false, Some("Q6")),
            (20, 6, true, false, Some("Q6")),
            // Nothing is under this number, which is the floor itself, nor under this one.
            (1, 1000, true, false, Some("Q1000")),
            (1, 7, true, false, Some("Q7")),
            (20, 982, true, false, Some("Q982")),
            (20, 1001, true, false, None),
            (1, 1001, true, false, None),
            (1, 7, true, true, None),
            (1, 7, false, false, None),
            (20, 7, false, false, None),
        ];
        for case in cases {
            let (entities, first, adopted, kept, refused) = case;
            let (store, pipeline) = setup();
            if adopted {
                let dump = [revision("Q6", 41_000, None, 12, Author::Job).into()];
                adopt_listed(&store, &pipeline, &dump, &[], 10)
                    .await
                    .unwrap();
            }
            let mut request = Request::new(TENANT, Attestation::by("librarybase:1"), NOW);
            request.base_absent = kept;
            let creates: Vec<Operation> = (first..first + entities)
                .map(|n| {
                    let id = format!("Q{n}");
                    op(json!({"op": "create", "id": id, "entity": item(&id, "Here", &json!({}))}))
                })
                .collect();
            let block: Vec<BlockEntry<'_>> = creates
                .iter()
                .map(|op| BlockEntry {
                    request: &request,
                    payload: BlockPayload::Operation(op),
                })
                .collect();
            let mut cx = store.begin().await.unwrap();
            // A record with a base is written by itself.
            let written = if kept {
                let (create, registry) = (&creates[0], registry());
                write_operation(&store, &pipeline, &mut cx, &request, create, registry)
                    .await
                    .map(|one| vec![one.record])
            } else {
                write_many(
                    &store,
                    &pipeline,
                    &mut cx,
                    LOCAL,
                    &Graph::Local,
                    &block,
                    scatter_projection::Budget::NONE,
                    registry(),
                )
                .await
            };
            match (refused, &written) {
                (Some(id), Err(IngestError::Conflict { key, .. })) => {
                    assert_eq!(key, id, "{case:?}");
                }
                (None, Ok(written)) => assert_eq!(written.len(), creates.len(), "{case:?}"),
                _ => panic!("{case:?}: {written:?}"),
            }
            store.rollback(cx).await.unwrap();
        }
    });
}

/// 0035 §3 (A20): a revision that is here with other content, another text or another
/// comment is a conflict, be it the newest of its entity or page or not, and nothing is
/// written over it. So is one that is a revision of something else here, and one that is new
/// where the page was changed here since. One that is missing behind a later one is told
/// apart from these.
#[test]
fn a_revision_that_is_here_and_not_the_same_is_a_conflict() {
    pollster::block_on(async {
        let (store, pipeline) = setup();
        let of = |id, revid, parent| revision(id, revid, parent, 12, Author::Job);
        let page = |id, revid| page_revision(id, revid, Author::Job);
        let dump: Vec<AdoptedItem> = vec![
            of("Q6", 41_000, None).into(),
            of("Q6", 41_500, Some(41_000)).into(),
            page(30, 42_000).into(),
            page(30, 42_100).into(),
            page(31, 42_200).into(),
            page(31, 42_300).into(),
        ];
        let run = async |dump: &[AdoptedItem], batch| {
            adopt_listed(&store, &pipeline, dump, &[], batch)
                .await
                .unwrap()
        };
        run(&dump, 10).await;
        write_here(&store, &pipeline, Some(31)).await;
        // A dump that lost a parent names another, or none.
        let mut same = dump.clone();
        let AdoptedItem::Entity(six) = &mut same[1] else {
            unreachable!()
        };
        six.source_parentid = None;
        for batch in [1, 10] {
            let out = run(&same, batch).await;
            assert_eq!(counted(&out), (0, 6, 0, 0), "{:?}", out.rejects);
            assert_eq!(out.conflicts, 0);
        }

        let mut changed = dump.clone();
        let AdoptedItem::Entity(six) = &mut changed[0] else {
            unreachable!()
        };
        six.entity = Some(entity(item("Q6", "Another label", &json!({}))));
        let AdoptedItem::Entity(six) = &mut changed[1] else {
            unreachable!()
        };
        six.comment = Some("Another comment".into());
        let AdoptedItem::Page(thirty) = &mut changed[2] else {
            unreachable!()
        };
        thirty.extra = vec![Value::text("Another text.")];
        let AdoptedItem::Page(thirty) = &mut changed[3] else {
            unreachable!()
        };
        thirty.content["title"] = "Another title".into();
        thirty.comment = None;
        let AdoptedItem::Page(moved) = &mut changed[4] else {
            unreachable!()
        };
        moved.page_id = 30;
        changed.insert(1, of("Q6", 41_100, Some(41_000)).into());
        changed.push(page(31, 49_000).into());
        let before = (store.records(LOCAL).len(), store.records(PAGES).len());
        for batch in [1, 20] {
            let out = run(&changed, batch).await;
            let reasons: Vec<&str> = out.rejects.iter().map(|r| r.reason.as_str()).collect();
            assert_eq!(
                reasons,
                [
                    "`Q6` revision 41000 is present with other content (ts-adopt-conflict)",
                    "`Q6` revision 41100 is not here, and cannot be put in front of a later one that is",
                    "`Q6` revision 41500 is present with other comment (ts-adopt-conflict)",
                    "page 30 revision 42000 is present with other text (ts-adopt-conflict)",
                    "page 30 revision 42100 is present with other content and comment (ts-adopt-conflict)",
                    "page 30 revision 42200 is a revision of `31` here (ts-adopt-conflict)",
                    "page 31 revision 49000 is new, and its page was changed here since it was adopted (ts-adopt-conflict)",
                ]
            );
            assert_eq!((counted(&out), out.conflicts), ((0, 1, 0, 7), 6));
            let after = (store.records(LOCAL).len(), store.records(PAGES).len());
            assert_eq!(after, before, "nothing was written");
            let finish = params_of(store.records(TENANT_LOG).last().unwrap());
            assert_eq!(finish["conflicts"], 6);
        }
    });
}

/// 0035 §3 (A20, A21); 0006 A48; 05 §3.7: a snak's hash and its data type are computed and
/// no change of the source's, so a record that kept them, as an earlier release's did, is
/// the same as a dump's revision without them, and the other way round. A value is not.
#[test]
fn a_hash_or_a_data_type_that_a_record_kept_is_no_conflict() {
    pollster::block_on(async {
        let bare = |mut entity: Entity| {
            for statement in entity.statements.values_mut().flatten() {
                statement.mainsnak.hash = None;
                statement.mainsnak.datatype = None;
            }
            entity
        };
        let with = |entity: Entity| {
            let mut six = revision("Q6", 41_000, None, 12, Author::Job);
            six.entity = Some(entity);
            [six.into()]
        };
        let hashed = hashed_item("Q6");
        let mut other = bare(hashed.clone());
        other.statements.values_mut().next().unwrap().pop();
        for (first, again) in [
            (hashed.clone(), bare(hashed.clone())),
            (bare(hashed.clone()), hashed.clone()),
        ] {
            let (store, pipeline) = setup();
            let run = async |dump: [AdoptedItem; 1]| {
                adopt_listed(&store, &pipeline, &dump, &[], 10)
                    .await
                    .unwrap()
            };
            run(with(first)).await;
            let out = run(with(again)).await;
            assert_eq!(counted(&out), (0, 1, 0, 0), "{:?}", out.rejects);
            assert_eq!(run(with(other.clone())).await.conflicts, 1);
        }
    });
}

/// 0035 §3 (A20): a revision that a dump repeats is set against the first, in one unit of
/// work or in two.
#[test]
fn a_revision_the_dump_repeats_is_set_against_the_first() {
    pollster::block_on(async {
        for batch in [1, 10] {
            let (store, pipeline) = setup();
            let page = |revid| page_revision(30, revid, Author::Job);
            let mut other = page(42_000);
            other.extra = vec![Value::text("Another text.")];
            let dump: Vec<AdoptedItem> = vec![
                page(42_000).into(),
                page(42_100).into(),
                page(42_000).into(),
                other.into(),
                page(42_200).into(),
            ];
            let out = adopt_listed(&store, &pipeline, &dump, &[], batch)
                .await
                .unwrap();
            assert_eq!(
                (counted(&out), out.conflicts),
                ((3, 1, 0, 1), 1),
                "{batch}: {:?}",
                out.rejects
            );
        }
    });
}

/// 0035 §4 (A22): an adoption that begins while another is between two units of work writes
/// records that the first then meets. They are the source's and nobody's here: with the
/// current state alone they are the same, and with the history the revisions after them
/// follow.
#[test]
fn an_adoption_knows_one_that_began_after_it() {
    pollster::block_on(async {
        let pages = |ids: std::ops::Range<u64>| {
            ids.map(|id| page_revision(id, 42_000 + id, Author::Job).into())
                .collect::<Vec<AdoptedItem>>()
        };
        let mut all = pages(30..36);
        all.push(revision("Q7", 41_000, None, 50, Author::Job).into());
        let one: Vec<AdoptedItem> = (0..4)
            .map(|n| page_revision(30, 42_000 + n, Author::Job).into())
            .collect();
        // With or without the history; the first's dump, the second's, how many a unit of
        // work has, and before which revision of the first's the second runs; and what each
        // comes to.
        for (history, first, second, batch, at, came) in [
            (false, all.clone(), all, 3, 6, ((6, 1, 0, 0), (1, 6, 0, 0))),
            (
                true,
                one.clone(),
                one[..3].to_vec(),
                1,
                1,
                ((2, 2, 0, 0), (2, 1, 0, 0)),
            ),
        ] {
            let (store, pipeline) = setup();
            let job = Adoption {
                history,
                ..adoption(true)
            };
            let run = async |items: Box<dyn Iterator<Item = AdoptedItem> + '_>| {
                run_adoption(
                    &store,
                    &pipeline,
                    TENANT,
                    Attestation::by("librarybase:2"),
                    job.clone(),
                    items,
                    registry(),
                    NOW,
                    batch,
                )
                .await
                .unwrap()
            };
            let other = std::cell::RefCell::new(None);
            let items = first.into_iter().enumerate().map(|(n, item)| {
                // The source is read with nothing locked.
                if n == at {
                    let items = Box::new(second.clone().into_iter());
                    *other.borrow_mut() = Some(pollster::block_on(run(items)));
                }
                item
            });
            let first = run(Box::new(items)).await;
            let second = other.borrow_mut().take().unwrap();
            assert_eq!(
                (counted(&first), counted(&second)),
                came,
                "{history}: {:?} {:?}",
                first.rejects,
                second.rejects
            );
        }

        // What one with the current state alone wrote has no history put in front of it,
        // here as where it had run before (0035 §7).
        let (store, pipeline) = setup();
        let run = async |history, items: Box<dyn Iterator<Item = AdoptedItem> + '_>| {
            let job = Adoption {
                history,
                ..adoption(true)
            };
            let by = Attestation::by("librarybase:2");
            run_adoption(
                &store,
                &pipeline,
                TENANT,
                by,
                job,
                items,
                registry(),
                NOW,
                1,
            )
            .await
        };
        let items = pages(30..32).into_iter().enumerate().map(|(n, item)| {
            if n == 1 {
                let other = Box::new(pages(31..32).into_iter());
                pollster::block_on(run(false, other)).unwrap();
            }
            item
        });
        let err = run(true, Box::new(items)).await.unwrap_err();
        assert!(err.to_string().contains("--current-only"), "{err}");
    });
}

/// 0035 §3 (A14, A20): what one of the two does not have to show is not compared: a part
/// erased here, and one the source withholds now or did when it was adopted.
#[test]
fn a_part_erased_here_or_withheld_by_the_source_is_no_conflict() {
    pollster::block_on(async {
        let (store, pipeline) = setup();
        let mut dump: Vec<AdoptedItem> = vec![
            revision("Q6", 41_000, None, 12, Author::Job).into(),
            page_revision(30, 42_000, Author::Job).into(),
            page_revision(31, 42_100, Author::Job).into(),
        ];
        let hide = |item: &mut AdoptedItem| match item {
            AdoptedItem::Entity(a) => {
                a.entity = None;
                a.comment = None;
                a.withheld = vec!["content".into(), "comment".into()];
            }
            AdoptedItem::Page(p) => {
                p.extra.clear();
                p.comment = None;
                p.content["withheld"] = json!(["text", "comment"]);
            }
        };
        let shown = dump.clone();
        hide(&mut dump[2]);
        let run = async |dump: &[AdoptedItem]| {
            let out = adopt_listed(&store, &pipeline, dump, &[], 10)
                .await
                .unwrap();
            assert_eq!(out.rejects, [], "nothing other was here");
            out.counts.unchanged
        };
        assert_eq!(run(&dump).await, 0);
        // The source shows one it hid, and then hides them all.
        assert_eq!(run(&shown).await, 3);
        let mut hidden = shown.clone();
        hidden.iter_mut().for_each(hide);
        assert_eq!(run(&hidden).await, 3);
        // A text, a comment and a content erased here, which the dump still has.
        erase_parts(&store, PAGES, "30", &[1, 3], |_| true);
        assert_eq!(run(&shown).await, 3);
        erase_parts(&store, PAGES, "30", &[0], |_| true);
        erase_parts(&store, LOCAL, "Q6", &[0, 1, 2], |_| true);
        assert_eq!(run(&shown).await, 3);
    });
}

/// 0035 §3, §7 (A20): `--current-only` is set against what an adoption wrote last, with the
/// history or without it, and an edit here on top of that is no conflict. A source that
/// changed is one, be it in the text or in the title.
#[test]
fn the_current_state_alone_is_set_against_the_last_an_adoption_wrote() {
    pollster::block_on(async {
        for history in [true, false] {
            let (store, pipeline) = setup();
            let run = async |dump: Vec<AdoptedPage>, history: bool| {
                let mut job = adoption(true);
                job.history = history;
                run_adoption(
                    &store,
                    &pipeline,
                    TENANT,
                    Attestation::by("librarybase:2"),
                    job,
                    dump,
                    registry(),
                    NOW,
                    10,
                )
                .await
                .unwrap()
            };
            let current = |title: &str, revid| {
                let mut page = page_revision(30, revid, Author::Job);
                page.content =
                    json!({"op": "create", "ns": 0, "title": title, "model": "wikitext"});
                page
            };
            let mut edit = page_revision(30, 42_100, Author::Job);
            edit.content = json!({"op": "edit"});
            if history {
                run(vec![current("One", 42_000), edit], true).await;
            } else {
                run(vec![current("One", 42_100)], false).await;
            }
            let same = || vec![current("One", 42_100)];
            assert_eq!(counted(&run(same(), false).await), (0, 1, 0, 0));
            write_here(&store, &pipeline, Some(30)).await;
            assert_eq!(counted(&run(same(), false).await), (0, 1, 0, 0));
            for (title, revid, other) in [("One", 42_200, "text"), ("Two", 42_100, "content")] {
                let out = run(vec![current(title, revid)], false).await;
                assert_eq!((counted(&out), out.conflicts), ((0, 0, 0, 1), 1));
                let said = format!("is present with other {other} (ts-adopt-conflict)");
                assert!(out.rejects[0].reason.ends_with(&said), "{:?}", out.rejects);
            }
            // With the attestations gone nothing says which the adoption wrote: one of them
            // has to say the same.
            erase_parts(&store, PAGES, "30", &[2], |_| true);
            assert_eq!(counted(&run(same(), false).await), (0, 1, 0, 0));
            let out = run(vec![current("One", 42_200)], false).await;
            assert_eq!(counted(&out), (0, 0, 0, 1));
        }
    });
}

/// An upstream undelete brings an entity back at the revision its last state had (0092
/// §2): the state is written again, under the "revision already claimed" form, since no
/// two records may carry the same revision ID.
#[test]
fn an_undeleted_entity_comes_back_without_claiming_its_revision_twice() {
    pollster::block_on(async {
        let (store, pipeline) = setup();
        let actor = Attestation::by("instance:scatter");
        let sync = |items: Vec<SyncItem>, t: u64| {
            run_sync(
                &store,
                &pipeline,
                sync_header(Mode::Upsert),
                actor.clone(),
                items,
                100,
                registry(),
                t,
                50,
            )
        };
        sync(vec![xd_state("XDQ7", "Seven", 70)], NOW)
            .await
            .unwrap();
        let out = sync(
            vec![SyncItem::Deleted {
                id: EntityId::parse("XDQ7").unwrap(),
                upstream: Upstream::default(),
            }],
            NOW + 1,
        )
        .await
        .unwrap();
        assert_eq!(out.counts.tombstoned, 1);
        // Undeleted: the same state, the same upstream revision.
        let out = sync(vec![xd_state("XDQ7", "Seven", 70)], NOW + 2)
            .await
            .unwrap();
        assert_eq!(out.counts.created, 1, "{out:?}");
        let ops = store.operations(MIRROR_XD);
        let revisions: Vec<Option<u64>> = store
            .records(MIRROR_XD)
            .iter()
            .filter(|r| r.header().key.as_deref() == Some("XDQ7"))
            .map(|r| r.header().revid)
            .collect();
        let claimed: Vec<u64> = revisions.iter().flatten().copied().collect();
        assert_eq!(
            claimed.len(),
            1,
            "revision 70 is claimed once: {revisions:?}"
        );
        match ops.last().unwrap() {
            Operation::Put { id, upstream, .. } => {
                assert_eq!(id.as_str(), "XDQ7");
                assert_eq!(upstream.revid, None);
                assert_eq!(upstream.version.as_deref(), Some("70+2026-10-01"));
            }
            other => panic!("{other:?}"),
        }
    });
}

/// A follower reads current states, so a redirect or a deletion can be found on a row
/// whose revision a `put` already claims (0092 A5): nothing is written for it then, and
/// the row of its own revision writes it later. One item at a time and in blocks alike.
#[test]
fn a_redirect_or_deletion_at_a_claimed_revision_waits_for_its_own() {
    pollster::block_on(async {
        for batch in [1, 100] {
            let (store, pipeline) = setup();
            let actor = Attestation::by("instance:scatter");
            let sync = |items: Vec<SyncItem>| {
                run_sync(
                    &store,
                    &pipeline,
                    sync_header(Mode::Upsert),
                    actor.clone(),
                    items,
                    100,
                    registry(),
                    NOW,
                    batch,
                )
            };
            let id = |s: &str| EntityId::parse(s).unwrap();
            let at = |r: u64| Upstream::revision(r, Some("2026-11-07T05:06:45Z"));
            sync(vec![
                xd_state("XDQ7", "Seven", 70),
                xd_state("XDQ9", "Nine", 90),
            ])
            .await
            .unwrap();
            let before = store.records(MIRROR_XD).len();
            let out = sync(vec![
                SyncItem::Redirected {
                    from: id("XDQ7"),
                    to: id("XDQ8"),
                    upstream: at(70),
                },
                SyncItem::Deleted {
                    id: id("XDQ9"),
                    upstream: at(90),
                },
            ])
            .await
            .unwrap();
            assert_eq!(out.counts.unchanged, 2, "batch {batch}: {out:?}");
            assert_eq!(store.records(MIRROR_XD).len(), before, "batch {batch}");
            // Their own rows, at their own revisions.
            let out = sync(vec![
                SyncItem::Redirected {
                    from: id("XDQ7"),
                    to: id("XDQ8"),
                    upstream: at(71),
                },
                SyncItem::Deleted {
                    id: id("XDQ9"),
                    upstream: Upstream::default(),
                },
            ])
            .await
            .unwrap();
            assert_eq!(
                (out.counts.other, out.counts.tombstoned),
                (1, 1),
                "batch {batch}: {out:?}"
            );
            let revids: Vec<u64> = store
                .records(MIRROR_XD)
                .iter()
                .filter_map(|r| r.header().revid)
                .collect();
            let mut unique = revids.clone();
            unique.sort_unstable();
            unique.dedup();
            assert_eq!(unique.len(), revids.len(), "batch {batch}: {revids:?}");
        }
    });
}

// --- bootstrap mode ----------------------------------------------------------------------

/// The items of the bootstrap equivalence test: two states (one with an upstream hash the
/// guard counts), an upstream deletion of nothing, a reject and its state, and a redirect.
fn bootstrap_items() -> Vec<SyncItem> {
    let mut hashed = entity(json!({"type": "item", "id": "XDQ2",
        "labels": {"en": {"language": "en", "value": "Two"}},
        "claims": {"P1": [{"mainsnak": {"snaktype": "value", "property": "P1", "hash": "0000000000000000000000000000000000000000",
            "datavalue": {"value": "a", "type": "string"}, "datatype": "string"}, "type": "statement", "rank": "normal"}]}}));
    hashed.id = EntityId::parse("XDQ2").unwrap();
    vec![
        xd_state("XDQ1", "One", 10),
        SyncItem::State {
            entity: Box::new(hashed),
            upstream: Upstream::revision(20, Some("2026-10-01T00:00:00Z")),
            upstream_id: None,
            upstream_aliases: Vec::new(),
        },
        SyncItem::Deleted {
            id: EntityId::parse("XDQ99").unwrap(),
            upstream: Upstream::revision(31, None),
        },
        SyncItem::Rejected {
            upstream_id: "Q5".into(),
            reason: "not a valid domain key".into(),
        },
        xd_state("XDQ5", "Five", 50),
        SyncItem::Redirected {
            from: EntityId::parse("XDQ3").unwrap(),
            to: EntityId::parse("XDQ1").unwrap(),
            upstream: Upstream::revision(60, None),
        },
    ]
}

/// A second pass over the mirror [`bootstrap_items`] loaded: a changed state, the same
/// state, an older revision, a deletion, a deletion of nothing, a redirect, a new entity
/// and a reject.
fn second_pass_items() -> Vec<SyncItem> {
    vec![
        xd_state("XDQ1", "One, renamed", 11),
        xd_state("XDQ5", "Five", 50),
        xd_state("XDQ6", "Six", 70),
        SyncItem::Deleted {
            id: EntityId::parse("XDQ2").unwrap(),
            upstream: Upstream::revision(80, None),
        },
        SyncItem::Deleted {
            id: EntityId::parse("XDQ98").unwrap(),
            upstream: Upstream::revision(81, None),
        },
        SyncItem::Redirected {
            from: EntityId::parse("XDQ4").unwrap(),
            to: EntityId::parse("XDQ1").unwrap(),
            upstream: Upstream::revision(90, None),
        },
        SyncItem::Rejected {
            upstream_id: "Q7".into(),
            reason: "not a valid domain key".into(),
        },
        xd_state("XDQ8", "Eight", 9),
    ]
}

/// A sync writes its units as blocks (0013 A76) and what it writes is what writing item
/// by item writes (`batch` 1): the same records, field by field, the same counts and the
/// same job record, over a first load and a second pass that changes, keeps, deletes and
/// redirects; and a unit naming a subject twice is written item by item.
#[test]
fn a_sync_in_blocks_writes_what_one_item_at_a_time_writes() {
    pollster::block_on(async {
        let run = |batch: usize| async move {
            let (store, pipeline) = setup();
            let actor = Attestation::by("instance:scatter");
            let mut outcomes = Vec::new();
            for items in [bootstrap_items(), second_pass_items()] {
                let outcome = run_sync(
                    &store,
                    &pipeline,
                    sync_header(Mode::Upsert),
                    actor.clone(),
                    items,
                    100,
                    registry(),
                    NOW,
                    batch,
                )
                .await
                .unwrap();
                outcomes.push(outcome.counts);
            }
            // A unit naming a subject twice: the block path declines it.
            let mut twice = vec![
                xd_state("XDQ9", "Nine", 5),
                xd_state("XDQ9", "Nine, again", 6),
            ];
            twice.push(xd_state("XDQ10", "Ten", 7));
            let outcome = run_sync(
                &store,
                &pipeline,
                sync_header(Mode::Upsert),
                actor,
                twice,
                100,
                registry(),
                NOW,
                batch,
            )
            .await
            .unwrap();
            outcomes.push(outcome.counts);
            let records: Vec<_> = store.records(MIRROR_XD).iter().map(comparable).collect();
            let jobs: Vec<_> = store
                .records(INSTANCE_LOG)
                .iter()
                .filter(|r| r.header().payload_type == "scatter:v0/logevent")
                .map(params_of)
                .collect();
            (outcomes, records, jobs)
        };
        let (one, records_one, jobs_one) = run(1).await;
        let (block, records_block, jobs_block) = run(100).await;
        assert_eq!(block, one, "the same counts");
        assert_eq!(
            (
                one[1].created,
                one[1].merged,
                one[1].unchanged,
                one[1].tombstoned,
                one[1].other,
                one[1].rejected
            ),
            (2, 1, 2, 1, 1, 1),
            "the second pass: XDQ6 and XDQ8 created, XDQ1 merged, XDQ5 and XDQ98 unchanged, \
             XDQ2 tombstoned, XDQ4 redirected, one reject"
        );
        assert_eq!(
            records_block, records_one,
            "the same records, field by field"
        );
        assert_eq!(jobs_block, jobs_one, "the same job records");
        // The first pass's finish names the head of the partition it wrote (0006 A36).
        let first_finish = jobs_one
            .iter()
            .find(|j| j.get("heads").is_some())
            .expect("the first pass's finish");
        assert_eq!(
            first_finish["heads"],
            serde_json::json!([{"graph": "mirror/internetdomains", "size": 4}])
        );
    });
}

/// A snapshot sweep writes its operations in blocks (0013 A86) and what it writes is what
/// writing them one at a time writes (`batch` 1): the same records, field by field, the
/// same counts and the same job record. The tombstones go in blocks of `batch`; the keyed
/// entity's clearing `put`, which no block takes, is written by itself, in its place.
#[test]
fn a_sweep_in_blocks_writes_what_one_operation_at_a_time_writes() {
    pollster::block_on(async {
        let run = |batch: usize| async move {
            let (store, pipeline) = setup();
            let actor = Attestation::by("instance:scatter");
            let mut domain = entity(json!({"type": "domain", "id": "domain:example.org",
                "labels": {"en": {"language": "en", "value": "example.org"}}}));
            domain.id = EntityId::parse("domain:example.org").unwrap();
            let mut items: Vec<SyncItem> = (1..=6)
                .map(|n| xd_state(&format!("XDQ{n}"), "An item", 10 + n))
                .collect();
            items.push(SyncItem::State {
                entity: Box::new(domain),
                upstream: Upstream::revision(30, None),
                upstream_id: Some("Q9".into()),
                upstream_aliases: Vec::new(),
            });
            run_sync(
                &store,
                &pipeline,
                sync_header(Mode::Upsert),
                actor.clone(),
                items,
                100,
                registry(),
                NOW,
                batch,
            )
            .await
            .unwrap();
            // The snapshot sees XDQ1 alone: five tombstones and the domain's clearing.
            let outcome = run_sync(
                &store,
                &pipeline,
                sync_header(Mode::Snapshot),
                actor,
                vec![xd_state("XDQ1", "An item", 11)],
                100,
                registry(),
                NOW + 10,
                batch,
            )
            .await
            .unwrap();
            let records: Vec<_> = store.records(MIRROR_XD).iter().map(comparable).collect();
            let jobs: Vec<_> = store
                .records(INSTANCE_LOG)
                .iter()
                .filter(|r| r.header().payload_type == "scatter:v0/logevent")
                .map(params_of)
                .collect();
            (outcome.swept, outcome.counts, records, jobs)
        };
        let (swept_one, counts_one, records_one, jobs_one) = run(1).await;
        assert_eq!(swept_one, 6);
        assert_eq!((counts_one.tombstoned, counts_one.cleared), (5, 1));
        // Blocks of three and two, and one block of five.
        for batch in [3, 100] {
            let (swept, counts, records, jobs) = run(batch).await;
            assert_eq!(swept, swept_one, "batch {batch}: the same number swept");
            assert_eq!(counts, counts_one, "batch {batch}: the same counts");
            assert_eq!(records, records_one, "batch {batch}: the same records");
            assert_eq!(jobs, jobs_one, "batch {batch}: the same job records");
        }
    });
}

/// The records of the block-write equivalence test: a tenant's `local` graph written by
/// several authors, with a key written more than once, revision IDs the records bring and
/// revision IDs the tenant mints, and an adoption's own page ID.
fn local_block() -> Vec<(Request, Operation)> {
    let by = |actor: &str, comment: Option<&str>, revid: Option<u64>| {
        let mut r = Request::new(TENANT, Attestation::by(actor), NOW);
        r.comment = comment.map(str::to_string);
        r.revid = revid;
        r.budget = scatter_projection::Budget::NONE;
        r
    };
    let adopt = |id: &str, label: &str, revid: u64, pageid: u64| Operation::Adopt {
        id: EntityId::parse(id).unwrap(),
        entity: Some(entity(item(id, label, &json!({})))),
        redirect: None,
        source_revid: revid,
        source_parentid: None,
        source_time: "2026-09-20T14:02:11Z".into(),
        source_pageid: pageid,
        minor: false,
        withheld: Vec::new(),
    };
    vec![
        (
            by("librarybase:1", Some("first"), None),
            op(json!({"op": "create", "id": "Q1", "entity": item("Q1", "One", &json!({}))})),
        ),
        // An adopted entity's history: its page ID from its first record, kept by the rest.
        (
            by("librarybase:7", Some("r40"), Some(40)),
            adopt("Q7", "Seven", 40, 700),
        ),
        (
            by("librarybase:8", None, Some(41)),
            adopt("Q7", "Seven, again", 41, 700),
        ),
        (
            by("librarybase:2", None, None),
            op(json!({"op": "add", "id": "Q1", "labels": {"fr": "Un"}})),
        ),
        (
            by("librarybase:1", None, None),
            op(json!({"op": "create", "id": "Q2", "entity": item("Q2", "Two", &json!({}))})),
        ),
        (
            by("librarybase:7", None, Some(42)),
            adopt("Q7", "Seven, thrice", 42, 700),
        ),
    ]
}

/// The records of the block-write equivalence test for caller-encoded records: `pages`
/// records with a key and without, with a page ID of their own and without.
fn raw_block() -> Vec<(Request, RawRecord)> {
    let raw = |key: Option<&str>, page_id: Option<u64>, text: &str| RawRecord {
        graph: "pages".into(),
        payload_type: "scatter:v0/page".into(),
        key: key.map(str::to_string),
        page_id,
        content: Value::from_json(&json!({"op": "edit", "text": text})),
        extra: vec![Value::text("an extra part")],
    };
    let by = |actor: &str, revid: Option<u64>| {
        let mut r = Request::new(TENANT, Attestation::by(actor), NOW);
        r.revid = revid;
        r.budget = scatter_projection::Budget::NONE;
        r
    };
    vec![
        (by("librarybase:1", None), raw(None, None, "a new page")),
        (
            by("librarybase:2", Some(90)),
            raw(Some("500"), Some(500), "an adopted page"),
        ),
        (
            by("librarybase:3", Some(91)),
            raw(Some("500"), Some(500), "its next revision"),
        ),
        (
            by("librarybase:1", None),
            raw(None, Some(600), "a page with its own ID"),
        ),
        (
            by("librarybase:1", None),
            raw(None, None, "another new page"),
        ),
    ]
}

/// A block (`write_many`; 0013 A87) writes what one record at a time writes
/// (`write_operation`, `write_raw`): the same records, field by field, at the same
/// offsets, with the same page and revision IDs, and what the projection saw, for a
/// tenant's `local` graph and for caller-encoded `pages` records; a key that comes more
/// than once keeps its page ID. A record with a base offset is refused.
#[test]
#[allow(clippy::too_many_lines)]
fn a_block_writes_what_one_record_at_a_time_writes() {
    pollster::block_on(async {
        let run = |block: bool| async move {
            let (store, pipeline) = setup();
            let mut cx = store.begin().await.unwrap();
            let local = local_block();
            let raws = raw_block();
            if block {
                let entries: Vec<_> = local
                    .iter()
                    .map(|(request, op)| BlockEntry {
                        request,
                        payload: BlockPayload::Operation(op),
                    })
                    .collect();
                let records = write_many(
                    &store,
                    &pipeline,
                    &mut cx,
                    LOCAL,
                    &Graph::Local,
                    &entries,
                    scatter_projection::Budget::NONE,
                    registry(),
                )
                .await
                .unwrap();
                assert_eq!(records.len(), local.len());
                let entries: Vec<_> = raws
                    .iter()
                    .map(|(request, raw)| BlockEntry {
                        request,
                        payload: BlockPayload::Raw(raw),
                    })
                    .collect();
                write_many(
                    &store,
                    &pipeline,
                    &mut cx,
                    PAGES,
                    &Graph::Pages,
                    &entries,
                    scatter_projection::Budget::NONE,
                    registry(),
                )
                .await
                .unwrap();
            } else {
                for (request, op) in &local {
                    write_operation(&store, &pipeline, &mut cx, request, op, registry())
                        .await
                        .unwrap();
                }
                for (request, raw) in &raws {
                    write_raw(&store, &pipeline, &mut cx, request, raw.clone())
                        .await
                        .unwrap();
                }
            }
            store.commit(cx).await.unwrap();
            let (seen, positions) = {
                let state = store.state();
                (state.rows.clone(), state.positions.clone())
            };
            let local: Vec<_> = store.records(LOCAL).iter().map(comparable).collect();
            let pages: Vec<_> = store
                .records(PAGES)
                .iter()
                .map(|r| {
                    let mut h = r.header().clone();
                    h.commitment = [0; 32];
                    let parts: Vec<_> = r
                        .body()
                        .parts()
                        .iter()
                        .map(|p| p.value().ok().flatten())
                        .collect();
                    (h, parts)
                })
                .collect();
            (local, pages, (seen, positions))
        };
        let (local_one, pages_one, seen_one) = run(false).await;
        let (local_block, pages_block, seen_block) = run(true).await;
        assert_eq!(local_block, local_one, "the same `local` records");
        assert_eq!(pages_block, pages_one, "the same `pages` records");
        assert_eq!(seen_block, seen_one, "the projection saw the same records");
        let ids: Vec<_> = local_one
            .iter()
            .map(|(h, _, _)| (h.key.clone().unwrap(), h.page_id.unwrap(), h.revid.unwrap()))
            .collect();
        assert_eq!(
            ids,
            vec![
                ("Q1".to_string(), 1, 1),
                ("Q7".to_string(), 700, 40),
                ("Q7".to_string(), 700, 41),
                ("Q1".to_string(), 1, 2),
                ("Q2".to_string(), 2, 3),
                ("Q7".to_string(), 700, 42),
            ],
            "page IDs kept by key, revision IDs brought or minted in order"
        );

        // A base offset belongs to a write made by itself.
        let (store, pipeline) = setup();
        let mut cx = store.begin().await.unwrap();
        let mut request = Request::new(TENANT, Attestation::by("librarybase:1"), NOW);
        request.base_offset = Some(0);
        let create =
            op(json!({"op": "create", "id": "Q1", "entity": item("Q1", "One", &json!({}))}));
        let err = write_many(
            &store,
            &pipeline,
            &mut cx,
            LOCAL,
            &Graph::Local,
            &[BlockEntry {
                request: &request,
                payload: BlockPayload::Operation(&create),
            }],
            scatter_projection::Budget::NONE,
            registry(),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("base offset"), "{err}");
    });
}

/// A mirrored entity's page ID is the provider's range at the upstream page ID its content
/// carries, on one write and in a block alike, and takes nothing from the page sequence;
/// an operation without one keeps the key's page ID, or takes a fresh one (0015 A64).
#[test]
fn a_mirrored_entity_takes_its_page_id_from_its_content() {
    pollster::block_on(async {
        let xd = u64::from(registry().by_slug("internetdomains").unwrap().number);
        let ranged = |n: u64| (xd << 40) | n;
        let put = |id: &str, revid: u64, pageid: Option<u64>| {
            let mut upstream = json!({"revid": revid});
            if let Some(p) = pageid {
                upstream["pageid"] = json!(p);
            }
            op(
                json!({"op": "put", "id": id, "entity": item(id, id, &json!({})), "upstream": upstream}),
            )
        };
        let ops = [
            put("XDQ5", 900, Some(5005)),
            put("XDQ6", 901, Some(6006)),
            put("XDQ5", 902, Some(5005)),
            put("XDQ7", 903, None),
            put("XDQ7", 904, None),
            op(json!({"op": "tombstone", "id": "XDQ6", "upstream": {"revid": 905}})),
        ];
        let request = Request::new(TENANT, Attestation::by("librarybase:1"), NOW);
        let run = |block: bool| {
            let ops = ops.clone();
            let request = request.clone();
            async move {
                let (store, pipeline) = setup();
                let mut cx = store.begin().await.unwrap();
                if block {
                    let entries: Vec<_> = ops
                        .iter()
                        .map(|o| BlockEntry {
                            request: &request,
                            payload: BlockPayload::Operation(o),
                        })
                        .collect();
                    write_many(
                        &store,
                        &pipeline,
                        &mut cx,
                        MIRROR_XD,
                        &Graph::Mirror("internetdomains".into()),
                        &entries,
                        scatter_projection::Budget::NONE,
                        registry(),
                    )
                    .await
                    .unwrap();
                } else {
                    for o in &ops {
                        write_operation(&store, &pipeline, &mut cx, &request, o, registry())
                            .await
                            .unwrap();
                    }
                }
                let next = store.next_id(&mut cx, "", &Sequence::Page).await.unwrap();
                store.commit(cx).await.unwrap();
                let ids: Vec<_> = store
                    .records(MIRROR_XD)
                    .iter()
                    .map(|r| (r.header().key.clone().unwrap(), r.header().page_id.unwrap()))
                    .collect();
                (ids, next)
            }
        };
        let (one, next_one) = run(false).await;
        let (many, next_many) = run(true).await;
        let fresh = one[3].1;
        assert_eq!(
            one,
            vec![
                ("XDQ5".to_string(), ranged(5005)),
                ("XDQ6".to_string(), ranged(6006)),
                ("XDQ5".to_string(), ranged(5005)),
                ("XDQ7".to_string(), fresh),
                ("XDQ7".to_string(), fresh),
                ("XDQ6".to_string(), ranged(6006)),
            ],
            "ranged from the content; without it, the key's"
        );
        // The instance's page range, 8191 << 40 | n, above every tenant's (0015 A70).
        assert_eq!(fresh >> 40, 8191, "a page ID from the sequence: {fresh}");
        assert_eq!(
            next_one,
            (fresh & ((1 << 40) - 1)) + 1,
            "only the entity without one took from it"
        );
        assert_eq!(many, one, "a block derives the same page IDs");
        assert_eq!(next_many, next_one);
    });
}

/// The passes of the mixed-unit test over a key-mapped provider: items a block takes
/// among items it does not (states mapped onto keys, a state whose upstream item owned a
/// key, a keyed deletion, a subject named twice), a mapping that moves, and a snapshot.
fn mixed_passes() -> Vec<(Mode, Vec<SyncItem>)> {
    let xd = |id: &str| EntityId::parse(id).unwrap();
    let deleted = |id: &str, revid: u64| SyncItem::Deleted {
        id: xd(id),
        upstream: Upstream::revision(revid, None),
    };
    let redirect = |from: &str, to: &str, revid: u64| SyncItem::Redirected {
        from: xd(from),
        to: xd(to),
        upstream: Upstream::revision(revid, Some("2026-10-01T00:00:00Z")),
    };
    let rejected = |id: &str| SyncItem::Rejected {
        upstream_id: id.into(),
        reason: "not a valid domain key".into(),
    };
    vec![
        (
            Mode::Upsert,
            vec![
                xd_state("XDQ1", "One", 10),
                xd_state("XDQ2", "Two", 11),
                domain_state("a.example", "Q9", &[], "A", 12),
                xd_state("XDQ3", "Three", 13),
                xd_state("XDQ4", "Four", 14),
                xd_state("XDQ5", "Five", 15),
                xd_state("XDQ6", "Six", 16),
                domain_state("d.example", "Q20", &[], "D", 17),
                xd_state("XDQ7", "Seven", 18),
                redirect("XDQ8", "XDQ7", 19),
                deleted("XDQ99", 20),
                rejected("Q30"),
            ],
        ),
        (
            Mode::Upsert,
            vec![
                xd_state("XDQ1", "One, changed", 30),
                xd_state("XDQ2", "Two", 11),
                // Q9's key moves; Q5 becomes mapped, with Q6 merged into it: XDQ5 and
                // XDQ6, which a block wrote, are retired.
                domain_state("b.example", "Q9", &[], "B", 31),
                domain_state("c.example", "Q5", &["Q6"], "C", 32),
                xd_state("XDQ3", "Three, changed", 33),
                deleted("XDQ4", 34),
                // Q20 no longer owns a key: it comes as the foreign item it is.
                xd_state("XDQ20", "Twenty", 35),
                xd_state("XDQ7", "Seven, changed", 36),
                rejected("Q31"),
                // The same subject again in the unit.
                xd_state("XDQ7", "Seven, changed again", 37),
                redirect("XDQ8", "XDQ7", 19),
                xd_state("XDQ10", "Ten", 38),
                xd_state("XDQ11", "Eleven", 39),
                SyncItem::Deleted {
                    id: EntityId::parse("domain:d.example").unwrap(),
                    upstream: Upstream::revision(40, None),
                },
                xd_state("XDQ12", "Twelve", 41),
            ],
        ),
        (
            Mode::Snapshot,
            vec![
                xd_state("XDQ1", "One, changed", 30),
                domain_state("b.example", "Q9", &[], "B", 31),
                xd_state("XDQ10", "Ten, changed", 50),
                xd_state("XDQ12", "Twelve", 41),
            ],
        ),
    ]
}

/// A unit's items that a block takes are written in blocks where they come among items
/// it does not (0013 A92), for a provider that maps keys too, and what the sync writes
/// is what it writes one item to a unit (`batch` 1, every item by itself): the same
/// records, field by field, the same owners of keys, counts and job records.
#[test]
fn a_mixed_unit_writes_what_one_item_at_a_time_writes() {
    pollster::block_on(async {
        let run = |batch: usize| async move {
            let (store, pipeline) = setup();
            let actor = Attestation::by("instance:scatter");
            let mut outcomes = Vec::new();
            for (i, (mode, items)) in mixed_passes().into_iter().enumerate() {
                let outcome = run_sync(
                    &store,
                    &pipeline,
                    sync_header(mode),
                    actor.clone(),
                    items,
                    100,
                    registry(),
                    NOW + 10 * i as u64,
                    batch,
                )
                .await
                .unwrap();
                outcomes.push((outcome.counts, outcome.swept));
            }
            let records: Vec<_> = store.records(MIRROR_XD).iter().map(comparable).collect();
            let jobs: Vec<_> = store
                .records(INSTANCE_LOG)
                .iter()
                .filter(|r| r.header().payload_type == "scatter:v0/logevent")
                .map(params_of)
                .collect();
            (outcomes, records, jobs, owners(&store))
        };
        let one = run(1).await;
        let (counts, swept) = &one.0[1];
        assert_eq!(
            (
                counts.created,
                counts.merged,
                counts.cleared,
                counts.tombstoned
            ),
            (6, 4, 2, 3),
            "the second pass: b, c, XDQ20, XDQ10, XDQ11 and XDQ12 created; XDQ1, XDQ3 and \
             XDQ7 twice merged; a.example and d.example cleared; XDQ5, XDQ6 and XDQ4 tombstoned"
        );
        assert_eq!(*swept, 0);
        assert!(one.0[2].1 > 0, "the snapshot sweeps");
        for batch in [3, 6, 100] {
            let blocks = run(batch).await;
            assert_eq!(blocks.0, one.0, "batch {batch}: the same counts");
            assert_eq!(blocks.1, one.1, "batch {batch}: the same records");
            assert_eq!(blocks.2, one.2, "batch {batch}: the same job records");
            assert_eq!(blocks.3, one.3, "batch {batch}: the same owners of keys");
        }
    });
}

/// The ordinary write path hands the projections each change-set record's operation with
/// the body it was encoded into (`IngestStore::encoded`; 0013 A74): the record appended
/// carries those content bytes, and decoding it gives that operation, so what a store
/// keeps can stand for decoding it.
#[test]
fn the_write_path_hands_over_what_it_appends() {
    pollster::block_on(async {
        let (synced, pipeline) = setup();
        run_sync(
            &synced,
            &pipeline,
            sync_header(Mode::Upsert),
            Attestation::by("instance:scatter"),
            bootstrap_items(),
            100,
            registry(),
            NOW,
            2,
        )
        .await
        .unwrap();
        let encoded = synced.encoded_ops();
        let records = synced.records(MIRROR_XD);
        assert_eq!(records.len(), 4);
        for record in &records {
            let bytes = record.body().content().bytes().unwrap();
            let (_, op) = encoded
                .iter()
                .find(|(b, _)| b.as_slice() == bytes)
                .expect("each record's content was handed over");
            assert_eq!(&operation_of(record), op);
        }
    });
}

/// A bootstrap load hands each record's operation, with the body it was encoded into, to
/// the projections' warm hook on the preparing thread (0013 A74): the body is the appended
/// record's, byte for byte, and the operation is what decoding that record gives, so what
/// the hook keeps can stand for decoding it.
#[test]
fn a_bootstrap_load_warms_with_what_it_appends() {
    pollster::block_on(async {
        type Warmed = Vec<(String, Vec<u8>, Operation)>;
        let warmed: std::sync::Arc<std::sync::Mutex<Warmed>> = std::sync::Arc::default();
        let seen = std::sync::Arc::clone(&warmed);
        let warm: scatter_ingest::Warm = std::sync::Arc::new(move |graph, body, op, _| {
            seen.lock().unwrap().push((
                graph.to_string(),
                body.content().bytes().unwrap().to_vec(),
                op,
            ));
        });
        let (loaded, pipeline) = setup();
        scatter_ingest::run_bootstrap(
            &loaded,
            &pipeline,
            sync_header(Mode::Upsert),
            Attestation::by("instance:scatter"),
            registry(),
            NOW,
            2,
            1,
            |prepare| {
                let prepare = prepare.warmed_by(warm);
                bootstrap_items()
                    .into_iter()
                    .map(move |item| prepare.item(item))
                    .collect::<Vec<_>>()
            },
        )
        .await
        .unwrap();
        let warmed = warmed.lock().unwrap();
        let records = loaded.records(MIRROR_XD);
        assert_eq!(records.len(), 4);
        assert_eq!(warmed.len(), records.len(), "one call per record appended");
        for (record, (graph, bytes, op)) in records.iter().zip(warmed.iter()) {
            assert_eq!(graph, "mirror/internetdomains");
            assert_eq!(record.body().content().bytes().unwrap(), bytes.as_slice());
            assert_eq!(
                &operation_of(record),
                op,
                "decoding gives the operation warmed"
            );
        }
    });
}

/// What a mirror record is, but for its salts and hashes: the header fields a writer sets,
/// the operation and the attestation.
fn comparable(record: &Record) -> (Header, Operation, serde_json::Value) {
    let mut h = record.header().clone();
    h.commitment = [0; 32];
    (h, operation_of(record), attestation_of(record))
}

/// Bootstrap mode writes what the ordinary sync writes into an empty partition (0013 §9):
/// the same records, offsets, page and revision IDs, operations and attestations, the
/// same counts and the same job record, in blocks; and it refuses a partition that is
/// not empty.
#[test]
fn a_bootstrap_load_writes_what_a_sync_writes() {
    pollster::block_on(async {
        let actor = Attestation::by("instance:scatter");
        let (synced, pipeline) = setup();
        let ordinary = run_sync(
            &synced,
            &pipeline,
            sync_header(Mode::Upsert),
            actor.clone(),
            bootstrap_items(),
            100,
            registry(),
            NOW,
            2,
        )
        .await
        .unwrap();
        let (loaded, pipeline) = setup();
        let bootstrapped = scatter_ingest::run_bootstrap(
            &loaded,
            &pipeline,
            sync_header(Mode::Upsert),
            actor.clone(),
            registry(),
            NOW,
            2,
            1,
            |prepare| {
                bootstrap_items()
                    .into_iter()
                    .map(move |item| prepare.item(item))
                    .collect::<Vec<_>>()
            },
        )
        .await
        .unwrap();
        assert_eq!(bootstrapped.counts, ordinary.counts);
        assert_eq!(
            (
                bootstrapped.counts.created,
                bootstrapped.counts.unchanged,
                bootstrapped.counts.rejected,
                bootstrapped.counts.other
            ),
            (3, 1, 1, 1)
        );
        assert_eq!(bootstrapped.job_id, ordinary.job_id);
        let a: Vec<_> = synced.records(MIRROR_XD).iter().map(comparable).collect();
        let b: Vec<_> = loaded.records(MIRROR_XD).iter().map(comparable).collect();
        assert_eq!(a.len(), 4);
        assert_eq!(b, a, "the same records, field by field");
        // The job's finish record: the same counts, rejects and hash mismatches.
        let finish = |store: &MemoryIngest| {
            store
                .records(INSTANCE_LOG)
                .iter()
                .filter(|r| r.header().payload_type == "scatter:v0/logevent")
                .map(params_of)
                .next_back()
                .unwrap()
        };
        assert_eq!(finish(&loaded), finish(&synced));
        // A partition that holds records is the ordinary sync's.
        let err = scatter_ingest::run_bootstrap(
            &loaded,
            &pipeline,
            sync_header(Mode::Upsert),
            actor,
            registry(),
            NOW,
            2,
            1,
            |prepare| {
                bootstrap_items()
                    .into_iter()
                    .map(move |item| prepare.item(item))
                    .collect::<Vec<_>>()
            },
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("empty partition"), "{err}");
    });
}

/// A store that cannot run several units of work at once writes one block at a time
/// whatever the writers asked for (0013 §9, A83): the same counts and records as one writer.
#[test]
fn a_store_without_concurrent_units_writes_one_block_at_a_time() {
    pollster::block_on(async {
        let mut loads = Vec::new();
        for writers in [1, 4] {
            let (store, pipeline) = setup();
            let outcome = scatter_ingest::run_bootstrap(
                &store,
                &pipeline,
                sync_header(Mode::Upsert),
                Attestation::by("instance:scatter"),
                registry(),
                NOW,
                2,
                writers,
                |prepare| {
                    bootstrap_items()
                        .into_iter()
                        .map(move |item| prepare.item(item))
                        .collect::<Vec<_>>()
                },
            )
            .await
            .unwrap();
            let records: Vec<_> = store.records(MIRROR_XD).iter().map(comparable).collect();
            loads.push((outcome.counts, records));
        }
        assert_eq!(loads[1], loads[0]);
        assert_eq!(loads[0].1.len(), 4);
    });
}

/// A load whose process died leaves its job `running`; the next load of the same source
/// and graph marks it interrupted, and leaves a running job of another graph alone
/// (0011 A36).
#[test]
fn the_next_load_marks_a_dead_load_interrupted() {
    pollster::block_on(async {
        let (store, pipeline) = setup();
        let actor = Attestation::by("instance:scatter");
        // Two loads that died after their start record: one of this mirror, one of another
        // graph.
        let mut other = sync_header(Mode::Upsert);
        other.graph = "mirror/elsewhere".into();
        let mut dead = Vec::new();
        for header in [sync_header(Mode::Upsert), other] {
            let mut cx = store.begin().await.unwrap();
            let job = scatter_ingest::Job::start(
                &store,
                &pipeline,
                &mut cx,
                "",
                header,
                actor.clone(),
                NOW,
            )
            .await
            .unwrap();
            store.commit(cx).await.unwrap();
            dead.push(job.id);
        }
        let mut cx = store.begin().await.unwrap();
        assert_eq!(
            store
                .running_jobs(
                    &mut cx,
                    "",
                    "internetdomains",
                    "mirror/internetdomains",
                    true
                )
                .await
                .unwrap(),
            vec![dead[0]]
        );
        store.rollback(cx).await.unwrap();

        for _ in 0..2 {
            run_sync(
                &store,
                &pipeline,
                sync_header(Mode::Upsert),
                actor.clone(),
                bootstrap_items(),
                100,
                registry(),
                NOW,
                100,
            )
            .await
            .unwrap();
        }
        let log = events(&store, INSTANCE_LOG);
        let interrupts: Vec<_> = log.iter().filter(|(a, _)| a == "interrupt").collect();
        assert_eq!(
            interrupts,
            vec![&("interrupt".to_string(), dead[0].to_string())],
            "once, by the first load after it, and only the job of the same graph"
        );
        let record = store
            .records(INSTANCE_LOG)
            .into_iter()
            .find(|r| {
                r.header().payload_type == "scatter:v0/logevent" && params_of(r).get("by").is_some()
            })
            .unwrap();
        assert_eq!(params_of(&record), json!({"by": dead[1] + 1}));

        let mut cx = store.begin().await.unwrap();
        assert!(
            store
                .running_jobs(
                    &mut cx,
                    "",
                    "internetdomains",
                    "mirror/internetdomains",
                    true
                )
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            store
                .running_jobs(&mut cx, "", "internetdomains", "mirror/elsewhere", true)
                .await
                .unwrap(),
            vec![dead[1]]
        );
        store.rollback(cx).await.unwrap();
    });
}

/// A change source of three batches that logs when it is read and saved, and how many
/// records the mirror held at each save.
struct Scripted<'a> {
    store: &'a MemoryIngest,
    batches: std::collections::VecDeque<scatter_ingest::ChangeBatch>,
    read: u32,
    log: Log,
    /// A position whose save fails, as a crash before the batch's last commit would.
    fail_save: Option<u32>,
}

/// What a scripted follower did, in order: shared with its saver.
type Log = std::sync::Arc<std::sync::Mutex<Vec<String>>>;

/// The follower's jobs as the memory store committed them.
fn saved(store: &MemoryIngest) -> scatter_ingest::FollowState {
    store
        .state()
        .rows
        .get(&("follow".to_string(), "state".to_string()))
        .map(|v| serde_json::from_str(v).unwrap())
        .unwrap_or_default()
}

/// Sets the follower's jobs, as a run that stopped would have left them.
fn set_saved(store: &MemoryIngest, state: &scatter_ingest::FollowState) {
    store.state().rows.insert(
        ("follow".into(), "state".into()),
        serde_json::to_string(state).unwrap(),
    );
}

impl scatter_ingest::ChangeSource<MemoryIngest> for Scripted<'_> {
    type Position = u32;
    type Saver = ScriptedSave;

    async fn next(&mut self) -> Result<(scatter_ingest::ChangeBatch, u32), IngestError> {
        self.read += 1;
        self.log.lock().unwrap().push(format!("read {}", self.read));
        let batch = self
            .batches
            .pop_front()
            .unwrap_or(scatter_ingest::ChangeBatch {
                caught_up: true,
                ..Default::default()
            });
        Ok((batch, self.read))
    }

    async fn state(&mut self) -> Result<scatter_ingest::FollowState, IngestError> {
        Ok(saved(self.store))
    }

    fn saver(&self) -> ScriptedSave {
        ScriptedSave(self.log.clone(), self.fail_save)
    }
}

/// Saves a scripted follower's jobs in the memory store's unit of work, and logs each
/// position with the mirror's records as that unit of work holds them.
struct ScriptedSave(Log, Option<u32>);

impl scatter_ingest::SavePosition<MemoryIngest> for ScriptedSave {
    type Position = u32;

    async fn save(
        &self,
        cx: &mut scatter_ingest::memory::MemoryCx,
        at: Option<&u32>,
        state: &scatter_ingest::FollowState,
    ) -> Result<(), IngestError> {
        if at.is_some() && at == self.1.as_ref() {
            return Err(IngestError::Store("the process died".into()));
        }
        if let Some(at) = at {
            let held = cx
                .state
                .partitions
                .get(&MIRROR_XD)
                .map_or(0, |p| p.live().count());
            self.0
                .lock()
                .unwrap()
                .push(format!("save {at} with {held}"));
        }
        cx.put("follow", "state", &serde_json::to_string(state).unwrap());
        Ok(())
    }
}

// 0092 §3, A10: the follower reads the next batch while it writes one, and still writes
// the batches in order and saves each batch's position with its records, in the unit of
// work that commits them.
#[test]
fn the_follower_reads_ahead_and_saves_each_position_with_its_batch() {
    pollster::block_on(async {
        let (store, pipeline) = setup();
        let batch = |items: Vec<SyncItem>, caught_up: bool| scatter_ingest::ChangeBatch {
            rows: u64::try_from(items.len()).unwrap(),
            items,
            caught_up,
            ..Default::default()
        };
        let mut source = Scripted {
            store: &store,
            batches: [
                batch(vec![xd_state("XDQ1", "One", 10)], false),
                batch(
                    vec![xd_state("XDQ2", "Two", 20), xd_state("XDQ1", "Uno", 21)],
                    false,
                ),
                batch(vec![xd_state("XDQ3", "Three", 30)], true),
            ]
            .into(),
            read: 0,
            log: Log::default(),
            fail_save: None,
        };
        let out = scatter_ingest::run_follow(
            &store,
            &pipeline,
            "",
            "internetdomains",
            Attestation::by("instance:scatter"),
            &mut source,
            registry(),
            || NOW,
            100,
            true,
        )
        .await
        .unwrap();
        // The unit of work holds 1, 3, then 4 records as it saves: each position is saved
        // with its own batch. The memory store writes without waiting, so each save comes
        // before the read beside it is first polled.
        assert_eq!(
            *source.log.lock().unwrap(),
            [
                "read 1",
                "save 1 with 1",
                "read 2",
                "save 2 with 3",
                "read 3",
                "save 3 with 4",
            ]
        );
        assert_eq!((out.batches, out.rows, out.counts.created), (3, 4, 3));
        assert_eq!(out.counts.merged, 1);
        // Written in order: Q1's later revision is the one that stands.
        let records = store.records(MIRROR_XD);
        let revids: Vec<_> = records
            .iter()
            .filter_map(|r| r.header().revid)
            .map(|g| g & ((1 << 40) - 1))
            .collect();
        assert!(revids.windows(2).all(|w| w[0] < w[1]), "{revids:?}");
    });
}

// 0092 A6: a follower writes under one job a day. Its batches and its runs that day share
// the job, a load between them leaves it open, and the first batch of the next day
// finishes it with the day's counts and starts the next.
#[test]
#[allow(clippy::too_many_lines)]
fn a_follower_writes_under_one_job_a_day() {
    pollster::block_on(async {
        const DAY: u64 = 86_400_000_000;
        let (store, pipeline) = setup();
        let actor = Attestation::by("instance:scatter");
        let mut source = Scripted {
            store: &store,
            batches: std::collections::VecDeque::new(),
            read: 0,
            log: Log::default(),
            fail_save: None,
        };
        let starts = |store: &MemoryIngest| -> Vec<String> {
            events(store, INSTANCE_LOG)
                .into_iter()
                .filter(|(a, _)| a == "start")
                .map(|(_, k)| k)
                .collect()
        };

        // Two batches, then a second run the same day: one job, still open.
        let first = follow_at(
            (&store, &pipeline),
            &mut source,
            vec![
                vec![xd_state("XDQ1", "One", 10)],
                vec![xd_state("XDQ2", "Two", 20)],
            ],
            NOW,
        )
        .await;
        let second = follow_at(
            (&store, &pipeline),
            &mut source,
            vec![vec![xd_state("XDQ3", "Three", 30)]],
            NOW + 3_600_000_000,
        )
        .await;
        assert_eq!(first.job_id, second.job_id);
        let day_job = first.job_id;
        assert_eq!(starts(&store), [day_job.to_string()]);
        let open = saved(&store).open.unwrap();
        assert_eq!(
            (open.id, open.batches, open.counts.created),
            (day_job, 3, 3)
        );
        assert!(
            store
                .records(MIRROR_XD)
                .iter()
                .all(|r| params_of_attestation_job(r) == Some(day_job)),
            "every record names the day's job"
        );

        // A load of the same source and graph leaves the follower's open job alone.
        run_sync(
            &store,
            &pipeline,
            sync_header(Mode::Upsert),
            actor.clone(),
            vec![xd_state("XDQ9", "Nine", 90)],
            100,
            registry(),
            NOW + 7_200_000_000,
            100,
        )
        .await
        .unwrap();
        assert!(
            !events(&store, INSTANCE_LOG)
                .iter()
                .any(|(a, _)| a == "interrupt"),
            "the load marked the open job interrupted"
        );
        let mut cx = store.begin().await.unwrap();
        assert_eq!(
            store
                .running_jobs(
                    &mut cx,
                    "",
                    "internetdomains",
                    "mirror/internetdomains",
                    true
                )
                .await
                .unwrap(),
            vec![day_job]
        );
        store.rollback(cx).await.unwrap();

        // The next day: the day's job is finished with its counts, and another starts.
        let next = follow_at(
            (&store, &pipeline),
            &mut source,
            vec![vec![xd_state("XDQ4", "Four", 40)]],
            NOW + DAY,
        )
        .await;
        assert_ne!(next.job_id, day_job);
        let finish = store
            .records(INSTANCE_LOG)
            .into_iter()
            .find(|r| {
                r.header().key.as_deref() == Some(&day_job.to_string())
                    && params_of(r).get("counts").is_some()
            })
            .expect("the day's job is finished");
        let params = params_of(&finish);
        assert_eq!(params["counts"]["created"], 3);
        assert_eq!(
            (params["batches"].as_u64(), params["rows"].as_u64()),
            (Some(3), Some(3))
        );
        assert_eq!(
            starts(&store).len(),
            3,
            "the day's job, the load's, the next day's"
        );
        let open = saved(&store).open.unwrap();
        assert_eq!(
            (open.id, open.batches, open.day),
            (next.job_id, 1, (NOW + DAY) / DAY)
        );
    });
}

// 0092 A7: as the day's job closes, the follower compacts its mirror by the keys written
// since the job opened, and the finish record says how many records went.
#[test]
fn a_follower_compacts_its_mirror_as_the_day_closes() {
    pollster::block_on(async {
        const DAY: u64 = 86_400_000_000;
        let (store, pipeline) = setup();
        let mut source = Scripted {
            store: &store,
            batches: std::collections::VecDeque::new(),
            read: 0,
            log: Log::default(),
            fail_save: None,
        };
        let first = follow_at(
            (&store, &pipeline),
            &mut source,
            vec![
                vec![xd_state("XDQ1", "One", 10), xd_state("XDQ2", "Two", 20)],
                vec![xd_state("XDQ1", "Uno", 21)],
            ],
            NOW,
        )
        .await;
        assert_eq!(saved(&store).open.unwrap().compact_from, Some(0));
        assert_eq!(
            store.records(MIRROR_XD).len(),
            3,
            "nothing compacts mid-day"
        );

        follow_at(
            (&store, &pipeline),
            &mut source,
            vec![vec![xd_state("XDQ3", "Three", 30)]],
            NOW + DAY,
        )
        .await;
        let live: Vec<(String, u64)> = store
            .records(MIRROR_XD)
            .iter()
            .map(|r| {
                let h = r.header();
                (h.key.clone().unwrap(), h.offset)
            })
            .collect();
        assert_eq!(
            live,
            [("XDQ2".into(), 1), ("XDQ1".into(), 2), ("XDQ3".into(), 3)],
            "XDQ1's first state went"
        );
        let mut cx = store.begin().await.unwrap();
        assert!(store.read(&mut cx, MIRROR_XD, 0).await.unwrap().is_none());
        store.rollback(cx).await.unwrap();
        let finish = store
            .records(INSTANCE_LOG)
            .into_iter()
            .find(|r| {
                r.header().key.as_deref() == Some(&first.job_id.to_string())
                    && params_of(r).get("counts").is_some()
            })
            .expect("the day's job is finished");
        assert_eq!(params_of(&finish)["compacted"], 1);
        // The next day's job compacts from where the mirror stood when it opened.
        let next = saved(&store).open.unwrap();
        assert_eq!(next.compact_from, Some(3));
        // 0092 A8: the compaction ran beside the next day's first batch, so the closed
        // day's job is finished after the next day's has started, and nothing is left.
        let jobs: Vec<(String, String)> = events(&store, INSTANCE_LOG)
            .into_iter()
            .filter(|(a, _)| a == "start" || a == "finish")
            .collect();
        assert_eq!(
            jobs,
            [
                ("start".into(), first.job_id.to_string()),
                ("start".into(), next.id.to_string()),
                ("finish".into(), first.job_id.to_string()),
            ]
        );
        assert_eq!(saved(&store).closing, None);
    });
}

// 0013 §3 (A112): a tombstoned key keeps the record that claims its highest revision ID,
// for the sync to read, and that record keeps nothing of the entity: its content, comment
// and attestation parts are erased. A key whose newest record is a state keeps it whole.
#[test]
fn compaction_erases_the_parts_of_a_tombstoned_keys_kept_record() {
    pollster::block_on(async {
        const DAY: u64 = 86_400_000_000;
        let (store, pipeline) = setup();
        let mut source = Scripted {
            store: &store,
            batches: std::collections::VecDeque::new(),
            read: 0,
            log: Log::default(),
            fail_save: None,
        };
        follow_at(
            (&store, &pipeline),
            &mut source,
            vec![
                vec![xd_state("XDQ1", "One", 10), xd_state("XDQ2", "Two", 20)],
                vec![SyncItem::Deleted {
                    id: EntityId::parse("XDQ1").unwrap(),
                    // A deletion that names no revision, so the state before it is the
                    // record that claims the key's highest.
                    upstream: Upstream::version("deleted"),
                }],
            ],
            NOW,
        )
        .await;
        follow_at(
            (&store, &pipeline),
            &mut source,
            vec![vec![xd_state("XDQ3", "Three", 30)]],
            NOW + DAY,
        )
        .await;
        let live = store.records(MIRROR_XD);
        let erased = |r: &Record| -> Vec<bool> {
            r.body()
                .parts()
                .iter()
                .map(scatter_log::body::Part::is_erased)
                .collect()
        };
        let claim = live.iter().find(|r| r.header().offset == 0).unwrap();
        assert_eq!(claim.header().key.as_deref(), Some("XDQ1"));
        let claimed = claim.header().revid;
        assert!(claimed.is_some(), "the revision it claims stays");
        assert_eq!(erased(claim), [true, true, true]);
        claim.body().verify(&claim.header().commitment).unwrap();
        for r in live.iter().filter(|r| r.header().offset != 0) {
            assert_eq!(erased(r), [false, false, false], "{:?}", r.header());
        }
        let mut cx = store.begin().await.unwrap();
        assert_eq!(
            store
                .highest_revid(&mut cx, MIRROR_XD, "XDQ1")
                .await
                .unwrap(),
            claimed
        );
        store.rollback(cx).await.unwrap();
    });
}

// 0092 A8: a closed day's compaction left part done, by a crash or a stop, goes on from
// where it got to, and the job's finish counts what the earlier run removed as well.
#[test]
fn a_closed_days_compaction_goes_on_from_where_it_got_to() {
    pollster::block_on(async {
        const DAY: u64 = 86_400_000_000;
        let (store, pipeline) = setup();
        let mut source = Scripted {
            store: &store,
            batches: std::collections::VecDeque::new(),
            read: 0,
            log: Log::default(),
            fail_save: None,
        };
        let first = follow_at(
            (&store, &pipeline),
            &mut source,
            vec![
                vec![xd_state("XDQ1", "One", 10), xd_state("XDQ2", "Two", 20)],
                vec![xd_state("XDQ1", "Uno", 21)],
            ],
            NOW,
        )
        .await;
        // As a run stopped mid-compaction leaves it: the day closed, offset 0 done, and
        // 5 removed by then.
        let job = saved(&store).open.unwrap();
        set_saved(
            &store,
            &scatter_ingest::FollowState {
                open: None,
                closing: Some(scatter_ingest::Closing {
                    job,
                    partition: MIRROR_XD,
                    to: 3,
                    at: 1,
                    removed: 5,
                }),
            },
        );
        follow_at((&store, &pipeline), &mut source, vec![], NOW + DAY).await;
        assert_eq!(saved(&store), scatter_ingest::FollowState::default());
        let finish = store
            .records(INSTANCE_LOG)
            .into_iter()
            .find(|r| {
                r.header().key.as_deref() == Some(&first.job_id.to_string())
                    && params_of(r).get("counts").is_some()
            })
            .expect("the closed day's job is finished, with no batch of its own day");
        assert_eq!(params_of(&finish)["compacted"], 6);
        assert_eq!(
            store.records(MIRROR_XD).len(),
            2,
            "XDQ1, written again at offset 2, lost offset 0"
        );
    });
}

// 0092 A9: a run that stops when caught up compacts beside its batches, at least a window,
// and leaves the rest of a closed day's compaction, and the day's finish, to the next run:
// a follower run as passes, by a timer or the job queue, never stops for a whole day's
// compaction.
#[test]
fn a_pass_leaves_the_rest_of_a_days_compaction_to_the_next() {
    pollster::block_on(async {
        use scatter_ingest::compact::WINDOW;
        const DAY: u64 = 86_400_000_000;
        let (store, pipeline) = setup();
        let mut source = Scripted {
            store: &store,
            batches: std::collections::VecDeque::new(),
            read: 0,
            log: Log::default(),
            fail_save: None,
        };
        let first = follow_at(
            (&store, &pipeline),
            &mut source,
            vec![
                vec![xd_state("XDQ1", "One", 10), xd_state("XDQ2", "Two", 20)],
                vec![xd_state("XDQ1", "Uno", 21)],
            ],
            NOW,
        )
        .await;
        // A closed day three windows long, as a large day is; the offsets past the mirror's
        // end hold nothing, and compacting them removes nothing.
        let job = saved(&store).open.unwrap();
        set_saved(
            &store,
            &scatter_ingest::FollowState {
                open: None,
                closing: Some(scatter_ingest::Closing {
                    job,
                    partition: MIRROR_XD,
                    to: 3 * WINDOW,
                    at: 0,
                    removed: 0,
                }),
            },
        );
        let finished = |store: &MemoryIngest| {
            store.records(INSTANCE_LOG).into_iter().any(|r| {
                r.header().key.as_deref() == Some(&first.job_id.to_string())
                    && params_of(&r).get("counts").is_some()
            })
        };

        // A pass with nothing to write compacts one window, and leaves the rest.
        follow_at((&store, &pipeline), &mut source, vec![], NOW + DAY).await;
        let c = saved(&store).closing.expect("the day is still closing");
        assert_eq!((c.at, c.removed), (WINDOW, 1), "XDQ1 lost offset 0");
        assert!(!finished(&store));
        assert_eq!(store.records(MIRROR_XD).len(), 2);

        // Each later pass goes on from there, and the last one finishes the day's job.
        follow_at((&store, &pipeline), &mut source, vec![], NOW + DAY).await;
        assert_eq!(saved(&store).closing.map(|c| c.at), Some(2 * WINDOW));
        follow_at((&store, &pipeline), &mut source, vec![], NOW + DAY).await;
        assert_eq!(saved(&store).closing, None);
        assert!(finished(&store));
        let finish = store
            .records(INSTANCE_LOG)
            .into_iter()
            .find(|r| {
                r.header().key.as_deref() == Some(&first.job_id.to_string())
                    && params_of(r).get("counts").is_some()
            })
            .unwrap();
        assert_eq!(params_of(&finish)["compacted"], 1);
    });
}

/// One run of the follower over `items`, a batch each, at `at`.
// 0092 A10: a batch's units of work save the day's job as they commit, so a batch cut off
// before its last commit leaves the job it started saved, and the next run goes on under
// that job rather than starting a second one for the day; the position is saved only with
// the batch's last unit, so the batch is read again.
#[test]
fn a_batch_cut_off_leaves_its_job_saved_and_its_position_not() {
    pollster::block_on(async {
        let (store, pipeline) = setup();
        let items = || vec![xd_state("XDQ1", "One", 10), xd_state("XDQ2", "Two", 20)];
        let mut source = Scripted {
            store: &store,
            batches: [scatter_ingest::ChangeBatch {
                rows: 2,
                items: items(),
                caught_up: true,
                ..Default::default()
            }]
            .into(),
            read: 0,
            log: Log::default(),
            fail_save: Some(1),
        };
        // A unit of work an item: the first commits, the second does not.
        let cut = follow_by_one((&store, &pipeline), &mut source).await;
        assert!(cut.is_err());
        let open = saved(&store)
            .open
            .expect("the batch's first unit saved the job");
        assert_eq!(
            (open.batches, open.rows),
            (0, 0),
            "the batch is not counted"
        );
        assert_eq!(store.records(MIRROR_XD).len(), 1, "XDQ1's unit committed");
        assert!(
            !source
                .log
                .lock()
                .unwrap()
                .iter()
                .any(|l| l.starts_with("save")),
            "no position was saved"
        );

        // The batch read again, as the unsaved position has it, under the same job.
        source.fail_save = None;
        source.batches = [scatter_ingest::ChangeBatch {
            rows: 2,
            items: items(),
            caught_up: true,
            ..Default::default()
        }]
        .into();
        let again = follow_by_one((&store, &pipeline), &mut source)
            .await
            .unwrap();
        assert_eq!(again.job_id, open.id);
        let starts: Vec<_> = events(&store, INSTANCE_LOG)
            .into_iter()
            .filter(|(a, _)| a == "start")
            .collect();
        assert_eq!(starts, [("start".to_string(), open.id.to_string())]);
        let open = saved(&store).open.unwrap();
        assert_eq!((open.batches, open.rows), (1, 2));
        assert_eq!(open.counts.created + open.counts.unchanged, 2);
        assert_eq!(store.records(MIRROR_XD).len(), 2);
    });
}

/// Runs the follower once at `NOW`, a unit of work an item.
async fn follow_by_one(
    (store, pipeline): (&MemoryIngest, &Pipeline<MemoryIngest>),
    source: &mut Scripted<'_>,
) -> Result<scatter_ingest::FollowOutcome, IngestError> {
    scatter_ingest::run_follow(
        store,
        pipeline,
        "",
        "internetdomains",
        Attestation::by("instance:scatter"),
        source,
        registry(),
        || NOW,
        1,
        true,
    )
    .await
}

async fn follow_at(
    (store, pipeline): (&MemoryIngest, &Pipeline<MemoryIngest>),
    source: &mut Scripted<'_>,
    items: Vec<Vec<SyncItem>>,
    at: u64,
) -> scatter_ingest::FollowOutcome {
    source.batches = items
        .into_iter()
        .map(|items| scatter_ingest::ChangeBatch {
            rows: u64::try_from(items.len()).unwrap(),
            items,
            ..Default::default()
        })
        .collect();
    scatter_ingest::run_follow(
        store,
        pipeline,
        "",
        "internetdomains",
        Attestation::by("instance:scatter"),
        source,
        registry(),
        || at,
        100,
        true,
    )
    .await
    .unwrap()
}

/// The job a record's attestation names.
fn params_of_attestation_job(record: &Record) -> Option<u64> {
    let attestation = record.body().attestation().value().ok()??;
    attestation.get("job").and_then(Value::as_u64)
}

/// A provider that publishes no page IDs and no revision IDs gives each record the revision
/// ID of its own offset, in its range. A key of a type with a page slot, an OpenAlex work,
/// has the page ID its upstream number computes, the same on every instance; a key of a
/// type without one, a GDELT GKG record, its first record's offset. One at a time and in a
/// block alike (0015 A50, A66, A69).
#[test]
fn a_provider_without_page_ids_computes_or_takes_offsets() {
    pollster::block_on(async {
        async fn run(
            slug: &str,
            partition: u64,
            ops: &[Operation],
            block: bool,
        ) -> (Vec<(String, u64, u64)>, u64) {
            let request = Request::new(TENANT, Attestation::by("librarybase:1"), NOW);
            let (store, pipeline) = setup();
            store.create_partition(partition, "", &format!("mirror/{slug}"));
            let mut cx = store.begin().await.unwrap();
            if block {
                let entries: Vec<_> = ops
                    .iter()
                    .map(|o| BlockEntry {
                        request: &request,
                        payload: BlockPayload::Operation(o),
                    })
                    .collect();
                write_many(
                    &store,
                    &pipeline,
                    &mut cx,
                    partition,
                    &Graph::Mirror(slug.into()),
                    &entries,
                    scatter_projection::Budget::NONE,
                    registry(),
                )
                .await
                .unwrap();
            } else {
                for o in ops {
                    write_operation(&store, &pipeline, &mut cx, &request, o, registry())
                        .await
                        .unwrap();
                }
            }
            let next = store.next_id(&mut cx, "", &Sequence::Page).await.unwrap();
            store.commit(cx).await.unwrap();
            let ids = store
                .records(partition)
                .iter()
                .map(|r| {
                    let h = r.header();
                    (h.key.clone().unwrap(), h.page_id.unwrap(), h.revid.unwrap())
                })
                .collect();
            (ids, next)
        }
        let put = |id: &str| {
            op(json!({"op": "put", "id": id, "entity": item(id, id, &json!({})), "upstream": {}}))
        };

        // OpenAlex works: W has slot 0, so `OAW42` is page `2^39 | 42`.
        let oa = u64::from(registry().by_slug("openalex").unwrap().number);
        let ranged = |n: u64| (oa << 40) | n;
        let work = |n: u64| ranged((1 << 39) | n);
        let ops = [put("OAW1"), put("OAW42"), put("OAW1")];
        let (one, next_one) = run("openalex", 0x23, &ops, false).await;
        let (many, next_many) = run("openalex", 0x23, &ops, true).await;
        assert_eq!(
            one,
            vec![
                ("OAW1".to_string(), work(1), ranged(0)),
                ("OAW42".to_string(), work(42), ranged(1)),
                ("OAW1".to_string(), work(1), ranged(2)),
            ],
            "a work's page ID is computed from its number; a record's revision ID its offset"
        );
        assert_eq!(many, one, "a block derives the same IDs");
        assert_eq!(
            (next_one, next_many),
            (1, 1),
            "nothing drawn from the page sequence"
        );

        // GDELT GKG records have no slot: a key's first record's offset.
        let gd = u64::from(registry().by_slug("gdelt").unwrap().number);
        let at = |n: u64| (gd << 40) | n;
        let ops = [
            put("GDD20261121000000-1"),
            put("GDD20261121000000-2"),
            put("GDD20261121000000-1"),
        ];
        let (one, _) = run("gdelt", 0x24, &ops, false).await;
        let (many, _) = run("gdelt", 0x24, &ops, true).await;
        assert_eq!(
            one,
            vec![
                ("GDD20261121000000-1".to_string(), at(0), at(0)),
                ("GDD20261121000000-2".to_string(), at(1), at(1)),
                ("GDD20261121000000-1".to_string(), at(0), at(2)),
            ]
        );
        assert_eq!(many, one);
    });
}

// --- the hash guard's fail mode and adoption (0006 §2, A48) ------------------------------

/// A domain whose one snak carries a hash the recomputation does not give.
fn mismatched_domain() -> SyncItem {
    let mut domain = entity(json!({"type": "domain", "id": "domain:example.org",
        "labels": {"en": {"language": "en", "value": "example.org"}},
        "claims": {"P1": [{"mainsnak": {"snaktype": "value", "property": "P1", "hash": "0000000000000000000000000000000000000000",
            "datavalue": {"value": "a", "type": "string"}, "datatype": "string"}, "type": "statement", "rank": "normal"}]}}));
    domain.id = EntityId::parse("domain:example.org").unwrap();
    SyncItem::State {
        entity: Box::new(domain),
        upstream: Upstream::revision(30, None),
        upstream_id: Some("Q9".into()),
        upstream_aliases: Vec::new(),
    }
}

/// 0006 §2: with `ingest.hash_mismatch = fail`, the first mismatch fails the sync; the
/// units before it stay, and nothing of its own is written.
#[test]
fn a_sync_in_fail_mode_stops_at_the_first_hash_mismatch() {
    pollster::block_on(async {
        let (store, pipeline) = setup();
        let mut header = sync_header(Mode::Upsert);
        header.fail_on_hash_mismatch = true;
        let items = vec![
            xd_state("XDQ1", "One", 10),
            mismatched_domain(),
            xd_state("XDQ2", "Two", 20),
        ];
        let err = run_sync(
            &store,
            &pipeline,
            header,
            Attestation::by("instance:scatter"),
            items,
            100,
            registry(),
            NOW,
            1,
        )
        .await
        .unwrap_err();
        match &err {
            IngestError::HashMismatch { entity, kinds } => {
                assert_eq!(entity, "domain:example.org");
                assert_eq!(kinds.get("string"), Some(&1));
            }
            other => panic!("{other:?}"),
        }
        let ops = store.operations(MIRROR_XD);
        assert_eq!(
            ops.len(),
            1,
            "the unit before the mismatch stays, and no other"
        );
        let actions: Vec<String> = events(&store, INSTANCE_LOG)
            .into_iter()
            .map(|(action, _)| action)
            .collect();
        assert_eq!(actions, ["start", "fail"], "the job ends failed");

        // The same items with the default policy keep the hash and finish.
        let (store, pipeline) = setup();
        let out = run_sync(
            &store,
            &pipeline,
            sync_header(Mode::Upsert),
            Attestation::by("instance:scatter"),
            vec![
                xd_state("XDQ1", "One", 10),
                mismatched_domain(),
                xd_state("XDQ2", "Two", 20),
            ],
            100,
            registry(),
            NOW,
            1,
        )
        .await
        .unwrap();
        assert_eq!(out.counts.created, 3);
    });
}

/// An item whose two string statements carry upstream hashes: the first as Wikibase
/// computes it, the second not.
fn hashed_item(id: &str) -> Entity {
    let mut e = entity(item(
        id,
        "Six",
        &json!({"P1": [string_statement("P1", "a", "string"), string_statement("P1", "b", "string")]}),
    ));
    let hasher = scatter_wikibase_model::Hasher::local();
    let statements = e.statements.values_mut().next().unwrap();
    let right = hasher.snak(&statements[0].mainsnak);
    statements[0].mainsnak.hash = Some(right);
    statements[1].mainsnak.hash = Some("0000000000000000000000000000000000000000".into());
    e
}

/// 0006 §2, A48: an adoption runs the guard. A hash that matches is dropped, one that
/// differs is kept and counted, and in fail mode it fails the adoption.
#[test]
fn an_adoption_runs_the_hash_guard() {
    pollster::block_on(async {
        let (store, pipeline) = setup();
        let mut six = adopted("Q6", "Six", 41_877, 12);
        six.entity = Some(hashed_item("Q6"));
        let out = run_adoption(
            &store,
            &pipeline,
            TENANT,
            Attestation::by("librarybase:2"),
            adoption(true),
            vec![six.clone()],
            registry(),
            NOW,
            10,
        )
        .await
        .unwrap();
        assert_eq!(out.counts.adopted, 1);
        let local = store.records(LOCAL);
        let Operation::Adopt {
            entity: Some(stored),
            ..
        } = operation_of(&local[0])
        else {
            panic!("an adopt with an entity");
        };
        let hashes: Vec<Option<String>> = stored
            .all_statements()
            .map(|s| s.mainsnak.hash.clone())
            .collect();
        assert_eq!(
            hashes,
            [
                None,
                Some("0000000000000000000000000000000000000000".into())
            ],
            "the matching hash is dropped, the differing one kept"
        );
        let finish = store
            .records(TENANT_LOG)
            .into_iter()
            .rev()
            .find(|r| params_of(r).get("counts").is_some())
            .map(|r| params_of(&r))
            .unwrap();
        assert_eq!(finish["hash_mismatches"]["string"], 1);

        // In fail mode the adoption fails, and the revision is not written.
        let (store, pipeline) = setup();
        let mut failing = adoption(true);
        failing.fail_on_hash_mismatch = true;
        let err = run_adoption(
            &store,
            &pipeline,
            TENANT,
            Attestation::by("librarybase:2"),
            failing,
            vec![six],
            registry(),
            NOW,
            10,
        )
        .await
        .unwrap_err();
        assert!(
            matches!(&err, IngestError::HashMismatch { entity, .. } if entity == "Q6"),
            "{err}"
        );
        assert!(store.records(LOCAL).is_empty());
        let actions: Vec<String> = events(&store, TENANT_LOG)
            .into_iter()
            .map(|(action, _)| action)
            .collect();
        assert_eq!(actions.last().map(String::as_str), Some("fail"));
    });
}
