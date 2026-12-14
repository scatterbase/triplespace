//! The mapping test of 0006 §2 (01 §3.2): for every Wikibase entity in
//! `docs/samples/wikibase-1.43` and `docs/samples/wikidata`, canonical JSON → canonical CBOR
//! → canonical JSON reproduces the bytes.
//!
//! The mapping is part of the record format, since the content hash and a client signature
//! are computed over the CBOR, so this test runs on the codec the write path uses
//! (`cbor::Value::from_json`, `encode`, the strict `decode`) and not on the model alone,
//! which `scatter-wikibase-model`'s own round trip covers.

use std::path::PathBuf;

use scatter_log::cbor;
use scatter_wikibase_model::{Entity, Hasher};
use serde_json::Value;

fn samples() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/samples")
}

/// Every entity of every `wbgetentities` snapshot in the two sample sets, by file and ID.
fn entities() -> Vec<(String, String, Value)> {
    let mut out = Vec::new();
    for set in ["wikibase-1.43", "wikidata"] {
        let dir = samples().join(set);
        let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir)
            .expect("samples dir")
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|e| e == "json"))
            .collect();
        paths.sort();
        for path in paths {
            let v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            let Some(Value::Object(entities)) = v.get("entities") else {
                continue;
            };
            let file = path.file_name().unwrap().to_string_lossy().into_owned();
            for (id, entity) in entities {
                out.push((file.clone(), id.clone(), entity.clone()));
            }
        }
    }
    out
}

/// 0006 §2: canonical JSON → CBOR → canonical JSON reproduces the bytes, for every sample.
#[test]
fn every_sample_entity_round_trips_through_cbor() {
    // The samples are in the repository, not in a published package.
    if !samples().is_dir() {
        return;
    }
    let all = entities();
    assert!(!all.is_empty(), "no entity samples found");
    for (file, id, original) in all {
        let at = format!("{file}: {id}");
        // The storage form, as ingest writes it: the hash guard has dropped every
        // recomputable hash, and `numeric-id` and page metadata are gone.
        let mut parsed = Entity::from_value(original).unwrap_or_else(|e| panic!("{at}: {e}"));
        let mismatches = Hasher::local().reconcile(&mut parsed.entity);
        assert!(mismatches.is_empty(), "{at}: hash mismatches");
        let canonical = parsed.entity.to_canonical_json();
        let json: Value = serde_json::from_str(&canonical).unwrap();

        // JSON → CBOR, as the write path does it, then the strict decoder, which re-encodes
        // and refuses bytes that differ.
        let bytes = cbor::Value::from_json(&json)
            .encode()
            .unwrap_or_else(|e| panic!("{at}: encode: {e}"));
        let decoded = cbor::decode(&bytes).unwrap_or_else(|e| panic!("{at}: decode: {e}"));
        assert_eq!(decoded.encode().unwrap(), bytes, "{at}: not canonical");

        // CBOR → JSON: the same value, and the same canonical bytes once read back.
        let back = decoded
            .to_json()
            .unwrap_or_else(|e| panic!("{at}: to JSON: {e}"));
        assert_eq!(back, json, "{at}: CBOR changed the JSON value");
        let reparsed = Entity::from_value(back).unwrap_or_else(|e| panic!("{at}: reparse: {e}"));
        assert_eq!(
            reparsed.entity.to_canonical_json(),
            canonical,
            "{at}: canonical JSON differs after CBOR"
        );

        // Strings stay strings: an amount or a time is text in the CBOR, as in the JSON.
        assert_eq!(
            text_count(&decoded),
            json_string_count(&json),
            "{at}: a string changed type"
        );
    }
}

fn text_count(v: &cbor::Value) -> usize {
    match v {
        cbor::Value::Text(_) => 1,
        cbor::Value::Array(a) => a.iter().map(text_count).sum(),
        cbor::Value::Map(m) => m.iter().map(|(k, v)| text_count(k) + text_count(v)).sum(),
        _ => 0,
    }
}

fn json_string_count(v: &Value) -> usize {
    match v {
        Value::String(_) => 1,
        Value::Array(a) => a.iter().map(json_string_count).sum(),
        Value::Object(o) => o.values().map(|v| 1 + json_string_count(v)).sum(),
        _ => 0,
    }
}
