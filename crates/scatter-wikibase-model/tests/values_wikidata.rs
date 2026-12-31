//! The parsers and the formatters against what Wikidata's `wbparsevalue` and `wbformatvalue`
//! answer (`docs/samples/wikidata/values.json`; `tools/capture_values.py`).

use scatter_wikibase_model::format;
use scatter_wikibase_model::parse::{self, TimeOptions};
use scatter_wikibase_model::value::DataValue;
use serde_json::{Value, json};

/// Where the parsers differ from Wikidata on purpose: the text, and what they give, `None` for a
/// refusal.
const DIFFERENT: [(&str, Option<&str>); 8] = [
    // PHP's date parser, where Wikibase's own have given up: a month is not its first day, and
    // neither a time of day nor a grouped number is a date.
    ("Sept 1994", Some("+1994-09-00T00:00:00Z")),
    ("1,994", None),
    ("00:00", None),
    // Refused by Wikibase, and plain enough.
    ("1994 (Gregorian)", Some("+1994-00-00T00:00:00Z")),
    ("19. century CE", Some("+1900-00-00T00:00:00Z")),
    // A fraction as other languages write it, which Wikibase reads as another number.
    ("1,23", None),
    ("12,5", None),
    ("1.234,5", None),
];

fn read(datatype: &str, options: &Value, text: &str) -> Option<Value> {
    let value = match datatype {
        "time" => DataValue::Time(parse::time(
            text,
            &TimeOptions {
                precision: options["precision"]
                    .as_u64()
                    .and_then(|p| u8::try_from(p).ok()),
                calendar: options["calendar"].as_str().and_then(parse::calendar),
            },
        )?),
        "quantity" => DataValue::Quantity(parse::quantity(
            text,
            options["unit"].as_str().unwrap_or("1"),
        )?),
        _ => DataValue::GlobeCoordinate(parse::coordinate(
            text,
            options["precision"].as_f64(),
            options["globe"].as_str(),
        )?),
    };
    Some(serde_json::to_value(value).unwrap()["value"].clone())
}

/// JSON with every number as a float: PHP writes a whole one as an integer.
fn floats(v: &Value) -> Value {
    match v {
        Value::Number(n) => json!(n.as_f64()),
        Value::Object(m) => m.iter().map(|(k, v)| (k.clone(), floats(v))).collect(),
        other => other.clone(),
    }
}

fn cases() -> Vec<Value> {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/samples/wikidata/values.json"
    );
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

// 18 §2.3
#[test]
fn values_are_read_as_wikidata_reads_them() {
    let cases = cases();
    let (mut checked, mut wrong) = (0, Vec::new());
    for case in &cases {
        let request = &case["request"];
        let datatype = request["datatype"].as_str().unwrap_or("");
        if request["action"] != "wbparsevalue"
            || !matches!(datatype, "time" | "quantity" | "globe-coordinate")
        {
            continue;
        }
        let options: Value = request["options"]
            .as_str()
            .and_then(|o| serde_json::from_str(o).ok())
            .unwrap_or(json!({}));
        // The names and the separators of other languages are not read, and a precision that
        // is not one is the module's to refuse.
        if options.get("lang").is_some()
            || (datatype == "time"
                && options
                    .get("precision")
                    .is_some_and(|p| p.as_u64().is_none_or(|p| p > 14)))
        {
            continue;
        }
        for result in case["response"]["results"].as_array().into_iter().flatten() {
            let raw = result["raw"].as_str().unwrap();
            let got = read(datatype, &options, raw);
            checked += 1;
            if let Some((_, want)) = DIFFERENT.iter().find(|(text, _)| *text == raw) {
                let got = got.as_ref().map(|v| v["time"].as_str().unwrap_or("?"));
                assert_eq!(got, *want, "{raw}");
                continue;
            }
            let want = result.get("value").map(floats);
            let got = got.as_ref().map(floats);
            if got != want {
                wrong.push(format!(
                    "{datatype} {raw:?}\n  gives {got:?}\n  wants {want:?}"
                ));
            }
        }
    }
    assert!(checked > 150, "only {checked} values in the capture");
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

// 18 §2.3
#[test]
fn values_are_written_as_wikidata_writes_them() {
    let (mut checked, mut wrong) = (0, Vec::new());
    for case in cases() {
        let request = &case["request"];
        if request["action"] != "wbformatvalue"
            || request["generate"] != "text/plain"
            || request.get("options").is_some()
        {
            continue;
        }
        let Ok(value) = serde_json::from_str::<DataValue>(request["datavalue"].as_str().unwrap())
        else {
            continue;
        };
        let got = match &value {
            DataValue::Time(t) => format::time(t),
            DataValue::Quantity(q) if q.unit == "1" => format::amount(q),
            DataValue::GlobeCoordinate(g) => format::coordinate(g),
            _ => continue,
        };
        checked += 1;
        if case["response"]["result"] != got.as_str() {
            wrong.push(format!(
                "{} gives {got:?}, not {}",
                request["datavalue"], case["response"]
            ));
        }
    }
    assert!(checked > 30, "only {checked} values in the capture");
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
