//! `wbparsevalue` and `wbformatvalue` (mediawiki-compat §4; 18 §2.3; 0012 A107): a data value
//! from the text a person writes, and a data value as text, wikitext or HTML.
//!
//! The readings and the forms are Wikibase's, held to a capture of Wikidata's answers by the
//! tests of `scatter-wikibase-model`, whose [`parse`] and [`format`](mod@format) do the work. What is here is
//! the modules' parameters, answers and errors, and what needs the wiki: a property's data type,
//! whether an entity exists, and its label.

use std::fmt::Write as _;

use scatter_keyed::KeyedRegistry;
use scatter_wikibase_ids::{IdForm, TriplespaceId as _};
use scatter_wikibase_model::entity::EntityType;
use scatter_wikibase_model::id::EntityId;
use scatter_wikibase_model::parse::{self, TimeOptions};
use scatter_wikibase_model::value::{
    DataType, DataValue, EntityIdValue, MonolingualText, Time, ValueType,
};
use scatter_wikibase_model::{format, value::GlobeCoordinate};
use scatter_wikibase_shape::formatter;
use serde_json::{Map, Value, json};

use crate::api::Ctx;
use crate::entity_json::{canonical_in, is_source_id, title_of, value_iris};
use crate::http_cache::Subject;
use crate::languages::TERM_LANGUAGES;
use crate::modules::entities::{check_form, entity_json_tagged, parse_id, too_many};
use crate::modules::search::language_chain;
use crate::response::{ApiError, ApiResponse};

/// The data types both modules take, as `paraminfo` lists them.
pub(super) const DATA_TYPES: &[&str] = &[
    "commonsMedia",
    "edtf",
    "external-id",
    "geo-shape",
    "globe-coordinate",
    "localMedia",
    "math",
    "monolingualtext",
    "musical-notation",
    "quantity",
    "string",
    "tabular-data",
    "time",
    "url",
    "wikibase-domain",
    "wikibase-form",
    "wikibase-item",
    "wikibase-keyword",
    "wikibase-lexeme",
    "wikibase-notation",
    "wikibase-property",
    "wikibase-remote",
    "wikibase-sense",
];

/// The names `parser` takes beside the data types', from before Wikibase had `datatype`.
pub(super) const OLD_PARSERS: &[&str] = &["globecoordinate", "null", "wikibase-entityid"];

/// The forms `generate` names.
pub(super) const FORMATS: &[&str] = &[
    "text/html",
    "text/html; disposition=verbose",
    "text/html; disposition=verbose-preview",
    "text/plain",
    "text/x-wiki",
];

/// The schemes a URL value may have, which are Wikibase's own.
const URL_SCHEMES: [&str; 5] = ["ftp", "http", "https", "irc", "mailto"];

/// The codes a monolingual text may have beside a term's: uncoded, undetermined, and no
/// linguistic content.
const TEXT_LANGUAGES: [&str; 3] = ["mis", "und", "zxx"];

/// The languages that write numbers as English does, `1,234.5`, by their first subtag.
const ENGLISH_NUMBERS: [&str; 9] = ["en", "mul", "cy", "ga", "he", "ja", "ko", "th", "zh"];

const COMMONS: &str = "commons.wikimedia.org";

// ---------------------------------------------------------------------------------------
// What both ask of the wiki
// ---------------------------------------------------------------------------------------

/// An entity the caller may read, as much of it as these modules need.
struct Found {
    title: String,
    labels: Value,
    datatype: Option<DataType>,
}

/// An entity, or `None` where there is none the caller may read. The answer is about it either
/// way, so that creating it, or showing it, purges one that says there is none (03 §10.4).
async fn find(ctx: &mut Ctx, id: &EntityId) -> Result<Option<Found>, ApiError> {
    let (served, tags) = entity_json_tagged(ctx, id, id.as_str()).await?;
    ctx.subjects.push(Subject::Entity(id.as_str().to_owned()));
    ctx.subjects.extend(tags);
    if served.get("missing").is_some() {
        return Ok(None);
    }
    Ok(Some(Found {
        title: served["title"].as_str().unwrap_or(id.as_str()).to_string(),
        labels: served["labels"].clone(),
        datatype: served["datatype"].as_str().map(DataType::parse),
    }))
}

/// An ID as a client wrote it, in the form the tenant's entities are stored under.
async fn named(ctx: &Ctx, text: &str) -> Result<EntityId, ApiError> {
    let id = parse_id(text)?;
    let registry = ctx.registry().await?;
    check_form(&id, registry)?;
    Ok(canonical_in(id, registry))
}

/// The `entity-type` of an ID, where its form says one: a source's (`mhc:Q1`) is that of the
/// ID after the source's name.
async fn type_of(ctx: &Ctx, id: &EntityId) -> Result<Option<String>, ApiError> {
    let own = if is_source_id(id, ctx.registry().await?) {
        id.as_str()
            .split_once(':')
            .and_then(|(_, rest)| EntityId::parse(rest).ok())
    } else {
        None
    };
    Ok(own
        .as_ref()
        .unwrap_or(id)
        .implied_entity_type()
        .map(str::to_string))
}

fn mixed(a: &str, b: &str) -> ApiError {
    ApiError::new(
        "invalidparammix",
        format!("The parameters \"{a}\" and \"{b}\" can not be used together."),
    )
}

fn no_property() -> ApiError {
    ApiError::says("param-illegal", "wikibase-api-invalid-property-id", &[])
}

/// A `datatype` parameter's data type: `badvalue` for one that is not listed.
fn listed(ctx: &Ctx) -> Result<Option<DataType>, ApiError> {
    match ctx.params.get("datatype") {
        Some(d) if DATA_TYPES.contains(&d) => Ok(Some(DataType::parse(d))),
        Some(d) => Err(ApiError::bad_value("datatype", d)),
        None => Ok(None),
    }
}

/// The language a request asks for: `options`' `lang`, else `uselang`, else English. The wiki's
/// own is not the default, so that a program reads and writes the same values on every wiki.
fn language(ctx: &Ctx, options: &Map<String, Value>) -> String {
    options
        .get("lang")
        .and_then(Value::as_str)
        .or_else(|| ctx.params.get("uselang"))
        .filter(|l| *l != "user" && *l != "content")
        .unwrap_or("en")
        .to_ascii_lowercase()
}

/// A number an option gives, as a number or as its text.
fn number(option: &Value) -> Option<f64> {
    option
        .as_f64()
        .or_else(|| option.as_str()?.trim().parse().ok())
        .filter(|n| n.is_finite())
}

// ---------------------------------------------------------------------------------------
// wbparsevalue
// ---------------------------------------------------------------------------------------

/// How the values of a request are read.
enum Reader {
    /// As the values of a data type.
    Type(DataType),
    /// As entity IDs of any type.
    AnyEntity,
    /// Not at all.
    Null,
}

/// Why a text is no value of its type.
struct Malformed {
    info: String,
    format: &'static str,
    /// The message key's ending: `-time`, `-quantity`, or none.
    key: &'static str,
}

impl Malformed {
    fn new(info: impl Into<String>, format: &'static str, key: &'static str) -> Self {
        Self {
            info: info.into(),
            format,
            key,
        }
    }

    /// The error, whose code is its message's key.
    fn error(&self) -> ApiError {
        let key = match self.key {
            "-time" => "wikibase-parse-error-time",
            "-quantity" => "wikibase-parse-error-quantity",
            _ => "wikibase-parse-error",
        };
        ApiError::says(key, key, &[])
    }
}

/// What a value has against it, once read: Wikibase's code for it, the message's parameters
/// and its text.
#[derive(Debug, PartialEq, Eq)]
struct Problem {
    code: &'static str,
    parameters: Vec<String>,
    text: String,
}

impl Problem {
    fn new(code: &'static str, parameter: &str, text: impl Into<String>) -> Self {
        Self {
            code,
            parameters: vec![parameter.to_string()],
            text: text.into(),
        }
    }
}

/// Which reader a request names, by exactly one of its three parameters.
async fn reader(ctx: &mut Ctx) -> Result<Reader, ApiError> {
    let given = |name| ctx.params.get(name).is_some();
    for (a, b) in [
        ("datatype", "property"),
        ("datatype", "parser"),
        ("property", "parser"),
    ] {
        if given(a) && given(b) {
            return Err(mixed(a, b));
        }
    }
    if let Some(datatype) = listed(ctx)? {
        return Ok(Reader::Type(datatype));
    }
    if let Some(property) = ctx.params.get("property").map(str::to_string) {
        let id = named(ctx, &property).await.map_err(|_| no_property())?;
        let found = find(ctx, &id).await?.ok_or_else(no_property)?;
        // Another entity has no data type, and a type this build does not know has no reader.
        return found.datatype.map_or_else(
            || Err(no_property()),
            |d| match d.value_type() {
                Some(_) => Ok(Reader::Type(d)),
                None => Err(no_datatype()),
            },
        );
    }
    let Some(parser) = ctx.params.get("parser").map(str::to_string) else {
        return Err(no_datatype());
    };
    ctx.warn(
        "wbparsevalue",
        ApiError::deprecation("paramvalidator-param-deprecated", &[&"parser"]),
    );
    match parser.as_str() {
        "null" => Ok(Reader::Null),
        "wikibase-entityid" => Ok(Reader::AnyEntity),
        "globecoordinate" => Ok(Reader::Type(DataType::GlobeCoordinate)),
        p if DATA_TYPES.contains(&p) => Ok(Reader::Type(DataType::parse(p))),
        p => Err(ApiError::bad_value("parser", p)),
    }
}

fn no_datatype() -> ApiError {
    ApiError::says("param-illegal", "wikibase-api-not-recognized-datatype", &[])
}

/// The `options` of a request: a JSON object, or none.
fn options(ctx: &Ctx) -> Option<Map<String, Value>> {
    match ctx.params.get("options") {
        None => Some(Map::new()),
        Some(text) => match serde_json::from_str(text) {
            Ok(Value::Object(m)) => Some(m),
            // PHP writes an empty map as an empty list.
            Ok(Value::Array(a)) if a.is_empty() => Some(Map::new()),
            _ => None,
        },
    }
}

/// Reads a time: an option that names no precision or no calendar makes every value malformed,
/// as in Wikibase.
fn read_time(text: &str, options: &Map<String, Value>) -> Option<Time> {
    let precision = match options.get("precision") {
        None | Some(Value::Null) => None,
        Some(p) => {
            Some((0u8..=14).find(|n| number(p).is_some_and(|p| (p - f64::from(*n)).abs() < 1e-9))?)
        }
    };
    let calendar = match options.get("calendar") {
        None | Some(Value::Null) => None,
        Some(c) => Some(parse::calendar(c.as_str()?)?),
    };
    parse::time(
        text,
        &TimeOptions {
            precision,
            calendar,
        },
    )
}

/// Reads a quantity. A number with a point or a comma in it is another number in a language
/// that writes the two the other way round, and is refused in one, not guessed at.
fn read_quantity(text: &str, options: &Map<String, Value>, language: &str) -> Option<DataValue> {
    let first = language.split('-').next().unwrap_or(language);
    if text.contains(['.', ',']) && !ENGLISH_NUMBERS.contains(&first) {
        return None;
    }
    let unit = options.get("unit").and_then(Value::as_str).unwrap_or("1");
    parse::quantity(text, unit).map(DataValue::Quantity)
}

fn read_coordinate(text: &str, options: &Map<String, Value>) -> Option<GlobeCoordinate> {
    let precision = match options.get("precision") {
        None | Some(Value::Null) => None,
        Some(p) => Some(number(p).filter(|p| *p > 0.0 && *p <= 360.0)?),
    };
    parse::coordinate(
        text,
        precision,
        options.get("globe").and_then(Value::as_str),
    )
}

/// Reads an entity ID, in any form a parameter takes one. A keyed type's may be given without
/// the type's prefix, `example.org` for `domain:example.org` (0009 §2).
async fn read_entity(
    ctx: &Ctx,
    text: &str,
    datatype: Option<&DataType>,
) -> Result<Option<EntityIdValue>, ApiError> {
    let keyed = datatype
        .and_then(DataType::entity_type)
        .filter(|t| KeyedRegistry::default_registry().by_name(t).is_some())
        .filter(|t| {
            text.split_once(':')
                .is_none_or(|(prefix, _)| !prefix.trim().eq_ignore_ascii_case(t))
        })
        .map(|t| format!("{t}:{}", text.trim()));
    let Ok(id) = named(ctx, keyed.as_deref().unwrap_or(text)).await else {
        return Ok(None);
    };
    Ok(type_of(ctx, &id)
        .await?
        .map(|entity_type| EntityIdValue { entity_type, id }))
}

/// Reads one text as a value.
async fn read(
    ctx: &Ctx,
    reader: &Reader,
    text: &str,
    options: &Map<String, Value>,
    language: &str,
) -> Result<Result<DataValue, Malformed>, ApiError> {
    let datatype = match reader {
        Reader::Type(d) => Some(d),
        Reader::AnyEntity => None,
        Reader::Null => {
            return Ok(Ok(DataValue::Unknown {
                value_type: "unknown".into(),
                value: json!(text),
            }));
        }
    };
    let kind = datatype.map_or(Some(ValueType::EntityId), DataType::value_type);
    Ok(match kind {
        Some(ValueType::Time) => read_time(text, options)
            .map(DataValue::Time)
            .ok_or_else(|| {
                Malformed::new(
                    "The value is not recognized by the configured parsers",
                    "time",
                    "-time",
                )
            }),
        Some(ValueType::Quantity) => read_quantity(text, options, language)
            .ok_or_else(|| Malformed::new("Malformed quantity", "quantity", "-quantity")),
        Some(ValueType::GlobeCoordinate) => read_coordinate(text, options)
            .map(DataValue::GlobeCoordinate)
            .ok_or_else(|| {
                Malformed::new(
                    "The format of the coordinate could not be determined.",
                    "globe-coordinate",
                    "",
                )
            }),
        Some(ValueType::MonolingualText) => options
            .get("valuelang")
            .and_then(Value::as_str)
            .filter(|l| !l.is_empty())
            .map(|language| {
                DataValue::MonolingualText(MonolingualText {
                    text: trimmed(text),
                    language: language.to_string(),
                })
            })
            .ok_or_else(|| {
                Malformed::new(
                    "Cannot construct a MonolingualTextValue without a language code.",
                    "monolingual-text",
                    "",
                )
            }),
        Some(ValueType::EntityId) => read_entity(ctx, text, datatype)
            .await?
            .map(DataValue::EntityId)
            .ok_or_else(|| {
                Malformed::new(
                    format!(
                        "The serialization \"{text}\" is not recognized by the configured id builders"
                    ),
                    "entity-id-value",
                    "",
                )
            }),
        Some(ValueType::String) | None => Ok(DataValue::String(trimmed(text))),
    })
}

/// A text as Wikibase stores one: no blanks around it, and a space for a tab or a line's end.
fn trimmed(text: &str) -> String {
    text.trim().replace(['\t', '\n', '\r', '\u{b}'], " ")
}

/// What is wrong with a URL as a value, if anything.
fn url_problem(url: &str) -> Option<Problem> {
    let scheme = url.split_once(':').map(|(s, _)| s).filter(|s| {
        s.starts_with(|c: char| c.is_ascii_alphabetic())
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    });
    let Some(scheme) = scheme else {
        return Some(Problem::new(
            "url-scheme-missing",
            url,
            format!("This URL misses a scheme like \"https://\": {url}"),
        ));
    };
    if !URL_SCHEMES.contains(&scheme.to_ascii_lowercase().as_str()) {
        return Some(Problem::new(
            "bad-url-scheme",
            scheme,
            format!("An URL scheme \"{scheme}\" is not supported."),
        ));
    }
    let rest = &url[scheme.len() + 1..];
    let named = if scheme.eq_ignore_ascii_case("mailto") {
        rest.split_once('@')
            .is_some_and(|(who, host)| !who.is_empty() && !host.is_empty())
    } else {
        rest.strip_prefix("//")
            .is_some_and(|r| !r.is_empty() && !r.starts_with(['/', '?', '#']))
    };
    let odd = |c: char| c.is_whitespace() || c.is_control() || "[]<>\"{}|\\^`".contains(c);
    (!named || rest.contains(odd)).then(|| {
        Problem::new(
            "bad-url",
            url,
            format!(
                "URLs are not allowed to contain certain characters like spaces or square brackets: {url}"
            ),
        )
    })
}

/// What is wrong with a file's name as a value, if anything. Whether Commons has the file is
/// not asked: it would send what the caller is typing to another site.
fn file_problem(name: &str) -> Option<Problem> {
    if name.contains(|c: char| "/\\:#<>[]|{}".contains(c) || c.is_control()) {
        return Some(Problem::new(
            "illegal-file-chars",
            name,
            "File names are not allowed to contain characters like colons or slashes",
        ));
    }
    let extension = name.rsplit_once('.').is_some_and(|(_, e)| !e.is_empty());
    (!extension).then(|| Problem::new("check-file-type", name, "File extension is missing."))
}

/// What a value of a data type has against it, but for what the wiki knows. The lengths
/// Wikibase allows are its settings and not the data types', and a write here checks none.
fn problems(
    datatype: Option<&DataType>,
    value: &DataValue,
    unit_known: impl Fn(&str) -> bool,
) -> Vec<Problem> {
    let empty = || Problem::new("too-short", "1", "Must be at least one character long");
    match (datatype, value) {
        (_, DataValue::String(s)) if s.is_empty() => vec![empty()],
        (Some(DataType::Url), DataValue::String(s)) => url_problem(s).into_iter().collect(),
        (Some(DataType::CommonsMedia | DataType::LocalMedia), DataValue::String(s)) => {
            file_problem(s).into_iter().collect()
        }
        (_, DataValue::MonolingualText(t)) => {
            let known = TERM_LANGUAGES.contains(&t.language)
                || TEXT_LANGUAGES.contains(&t.language.as_str());
            let unknown = || {
                Problem::new(
                    "not-a-language",
                    &t.language,
                    format!("\"{}\" is not a known language code.", t.language),
                )
            };
            t.text
                .is_empty()
                .then(empty)
                .into_iter()
                .chain((!known).then(unknown))
                .collect()
        }
        // Wikibase keeps no time finer than a day.
        (_, DataValue::Time(t)) if t.precision > 11 => vec![Problem {
            code: "too-high",
            parameters: vec!["11".into(), t.precision.to_string()],
            text: "Out of range, must be no higher than 11".into(),
        }],
        (_, DataValue::Quantity(q)) if !unit_known(&q.unit) => {
            vec![Problem::new(
                "not-allowed",
                &q.unit,
                format!("Illegal value: {}", q.unit),
            )]
        }
        _ => Vec::new(),
    }
}

/// What an entity value has against it: that it is of another type than the data type's, or
/// that the wiki has no such entity the caller may read. An entity of another site that the
/// wiki holds no copy of may well exist there, and has nothing against it.
async fn entity_problem(
    ctx: &mut Ctx,
    datatype: Option<&DataType>,
    value: &EntityIdValue,
) -> Result<Option<Problem>, ApiError> {
    if let Some(want) = datatype.and_then(DataType::entity_type)
        && want != value.entity_type
    {
        return Ok(Some(Problem::new(
            "bad-entity-type",
            &value.entity_type,
            format!("Unexpected entity type {}", value.entity_type),
        )));
    }
    if value.id.form() != IdForm::Local || find(ctx, &value.id).await?.is_some() {
        return Ok(None);
    }
    let id = value.id.as_str();
    Ok(Some(Problem::new(
        "no-such-entity",
        id,
        format!("{id} not found"),
    )))
}

/// Whether a unit is one a quantity here may have: none, or an entity of this wiki or of a site
/// it knows, by its IRI.
fn unit_known(iris: &scatter_wikibase_ids::value_iri::ValueIris, unit: &str) -> bool {
    unit == "1" || iris.store(unit) != unit
}

/// A message object, with its text as `formatversion` has it.
fn message(name: &str, parameters: &[String], text: &str, v2: bool) -> Value {
    let html = escape_text(text);
    json!({
        "name": name,
        "parameters": parameters,
        "html": if v2 { json!(html) } else { json!({"*": html}) },
    })
}

/// A value's JSON as Wikibase serves it: an entity's with the `numeric-id` beside its ID.
fn value_json(value: &DataValue) -> (Value, Value) {
    let mut wire = serde_json::to_value(value).unwrap_or_default();
    let (mut inner, kind) = (wire["value"].take(), wire["type"].take());
    if let (DataValue::EntityId(e), Some(m)) = (value, inner.as_object_mut())
        && let Some(n) = e.id.numeric_id()
    {
        m.insert("numeric-id".into(), json!(n));
    }
    (inner, kind)
}

/// Runs `wbparsevalue`.
///
/// A value that cannot be read, or that `validate` finds something against, is an entry of
/// `results` that says so, and the first of them is also the answer's `error`, beside the
/// results and not in place of them.
pub async fn wbparsevalue(ctx: &mut Ctx) -> Result<ApiResponse, ApiError> {
    ctx.caller.require("read")?;
    let texts = ctx
        .params
        .parts("values")
        .ok_or_else(|| ApiError::missing_param("values"))?;
    if texts.len() > 50 {
        return Err(too_many("values"));
    }
    if texts.iter().any(String::is_empty) {
        return Err(ApiError::missing_param("values"));
    }
    let reader = reader(ctx).await?;
    let options = options(ctx)
        .ok_or_else(|| ApiError::new("malformed-options", "Malformed options parameter"))?;
    let language = language(ctx, &options);
    let validate = ctx.params.flag("validate");
    let v2 = ctx.formatversion == 2;
    let datatype = match &reader {
        Reader::Type(d) => Some(d),
        _ => None,
    };
    let iris = value_iris(ctx.registry().await?, &ctx.tenant.public_base);

    let mut results = Vec::new();
    let mut first: Option<ApiError> = None;
    for text in &texts {
        let mut out = Map::from_iter([("raw".to_string(), json!(text))]);
        match read(ctx, &reader, text, &options, &language).await? {
            Err(malformed) => {
                let e = malformed.error();
                out.insert("error".into(), json!("ValueParsers\\ParseException"));
                out.insert("error-info".into(), json!(malformed.info));
                out.insert("expected-format".into(), json!(malformed.format));
                out.insert(
                    "messages".into(),
                    json!([message(&e.code, &[], &e.info, v2)]),
                );
                first.get_or_insert(e);
            }
            Ok(value) => {
                let (inner, kind) = value_json(&value);
                out.insert("value".into(), inner);
                out.insert("type".into(), kind);
                if validate {
                    let mut found = problems(datatype, &value, |u| unit_known(&iris, u));
                    if let DataValue::EntityId(e) = &value {
                        found.extend(entity_problem(ctx, datatype, e).await?);
                    }
                    if found.is_empty() {
                        out.insert("valid".into(), if v2 { json!(true) } else { json!("") });
                    } else {
                        if v2 {
                            out.insert("valid".into(), json!(false));
                        }
                        let name = |p: &Problem| format!("wikibase-validator-{}", p.code);
                        let messages: Vec<Value> = found
                            .iter()
                            .map(|p| message(&name(p), &p.parameters, &p.text, v2))
                            .collect();
                        let codes: Vec<&str> = found.iter().map(|p| p.code).collect();
                        out.insert("error".into(), json!("ValidationError"));
                        out.insert("messages".into(), json!(messages));
                        out.insert("validation-errors".into(), json!(codes));
                        first.get_or_insert_with(|| ApiError::new(name(&found[0]), &found[0].text));
                    }
                }
            }
        }
        results.push(Value::Object(out));
    }
    let mut response = ApiResponse::ok(json!({"results": results}));
    response.beside = first;
    Ok(response)
}

// ---------------------------------------------------------------------------------------
// wbformatvalue
// ---------------------------------------------------------------------------------------

/// What a value is written as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Form {
    Plain,
    Html,
    Wiki,
}

/// Escapes a text for HTML, leaving its quotes: for a message.
fn escape_text(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Escapes a text for HTML, as Wikibase's formatters do.
fn escape_html(text: &str) -> String {
    escape_text(text)
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Escapes a text for wikitext, so that it is read as itself wherever it is put:
/// MediaWiki's `wfEscapeWikiText`, for the marks that could begin something.
fn escape_wiki(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut at_start = true;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let next = chars.peek().copied();
        let escape = match c {
            '"' | '&' | '\'' | '<' | '=' | '>' | '[' | ']' | '{' | '|' | '}' | ';' | '~' => true,
            // A list, an indent, a rule or a preformatted line, where one may begin.
            '#' | '*' | ':' | ' ' | '-' | '\n' if at_start => true,
            // `://` begins a link, `__` a behaviour switch.
            ':' => next == Some('/'),
            '_' => next == Some('_'),
            _ => false,
        };
        if escape {
            let _ = write!(out, "&#{};", u32::from(c));
        } else {
            out.push(c);
        }
        at_start = c == '\n';
    }
    out
}

impl Form {
    fn of(generate: &str) -> Option<Self> {
        FORMATS.contains(&generate).then_some(match generate {
            "text/plain" => Self::Plain,
            "text/x-wiki" => Self::Wiki,
            // Verbose HTML is a value with a table of its parts, which the site draws itself.
            _ => Self::Html,
        })
    }

    fn text(self, text: &str) -> String {
        match self {
            Self::Plain => text.to_string(),
            Self::Html => escape_html(text),
            Self::Wiki => escape_wiki(text),
        }
    }

    /// A value with something said about it.
    fn noted(self, value: &str, note: &str) -> String {
        match self {
            Self::Plain => format!("{value} ({note})"),
            _ => format!(
                "{value} <span class=\"error wb-format-error\">{}</span>",
                escape_text(note)
            ),
        }
    }
}

fn url_title(title: &str) -> String {
    scatter_wikitext::html::url_encode_title(title)
}

/// An external identifier, linked by its property's formatter URL.
fn identifier(form: Form, formatter: &str, text: &str) -> String {
    let (plain, url) = (form.text(text), formatter::link(formatter, text));
    match form {
        Form::Plain => plain,
        Form::Html => format!(
            "<a class=\"wb-external-id external\" href=\"{}\" rel=\"nofollow\">{plain}</a>",
            escape_html(&url)
        ),
        Form::Wiki => format!("[{url} {plain}]"),
    }
}

/// The formatter URL of a property the caller may read (06 §1.2; 0003 A28).
async fn formatter_of(ctx: &Ctx, property: &EntityId) -> Result<Option<String>, ApiError> {
    let id = canonical_in(property.clone(), ctx.registry().await?);
    let asked = std::slice::from_ref(&id);
    let found = crate::formatters::of(&ctx.app, ctx.db(), &ctx.reader(), &ctx.tenant.slug, asked)
        .await
        .map_err(ApiError::internal)?;
    Ok(found.into_values().next())
}

/// A string by its data type: a URL and a file on Commons are links. An external identifier
/// is one by its property ([`identifier`]), and by its data type alone is its text.
fn string(form: Form, datatype: Option<&DataType>, text: &str) -> String {
    let plain = form.text(text);
    match (form, datatype) {
        (Form::Plain, _) => plain,
        (_, Some(DataType::Url)) if url_problem(text).is_none() => match form {
            Form::Html => {
                format!("<a rel=\"nofollow\" class=\"external free\" href=\"{plain}\">{plain}</a>")
            }
            _ => text.to_string(),
        },
        (_, Some(d @ (DataType::CommonsMedia | DataType::LocalMedia)))
            if file_problem(text).is_none() =>
        {
            let page = url_title(&format!("File:{text}"));
            match (form, d) {
                (Form::Wiki, _) => format!("[[File:{text}|frameless]]"),
                (_, DataType::LocalMedia) => {
                    format!("<a title=\"File:{plain}\" href=\"/wiki/{page}\">{plain}</a>")
                }
                _ => format!("<a class=\"extiw\" href=\"//{COMMONS}/wiki/{page}\">{plain}</a>"),
            }
        }
        (_, Some(DataType::GeoShape | DataType::TabularData)) => {
            let url = format!("https://{COMMONS}/wiki/{}", url_title(text));
            match form {
                Form::Wiki => format!("[{url} {plain}]"),
                _ => format!("<a class=\"extiw\" href=\"{url}\">{plain}</a>"),
            }
        }
        _ => plain,
    }
}

/// An entity's label in the first language of `chain` that has one, or its ID.
fn label_of(found: &Found, id: &EntityId, chain: &[String]) -> String {
    chain
        .iter()
        .find_map(|l| found.labels[l.as_str()]["value"].as_str())
        .unwrap_or(id.as_str())
        .to_string()
}

/// An entity by its label, linked to its page.
async fn entity(
    ctx: &mut Ctx,
    form: Form,
    value: &EntityIdValue,
    chain: &[String],
) -> Result<String, ApiError> {
    let id = &value.id;
    let Some(found) = find(ctx, id).await? else {
        let plain = form.text(id.as_str());
        // Only of an entity of the wiki's own can it be said that there is none.
        return Ok(match form {
            Form::Html if id.form() == IdForm::Local => {
                let kind = match value.entity_type.as_str() {
                    "item" => "Item",
                    "property" => "Property",
                    _ => "Entity",
                };
                format!("{plain} <span class=\"wb-entity-undefinedinfo\">(Deleted {kind})</span>")
            }
            Form::Wiki if id.form() == IdForm::Local => {
                format!(
                    "[[{}]]",
                    title_of(id, &EntityType::parse(&value.entity_type)).1
                )
            }
            _ => plain,
        });
    };
    let label = label_of(&found, id, chain);
    let title = &found.title;
    Ok(match form {
        Form::Plain => label,
        Form::Html => format!(
            "<a title=\"{}\" href=\"/wiki/{}\">{}</a>",
            escape_html(title),
            url_title(title),
            escape_html(&label)
        ),
        Form::Wiki if label == id.as_str() => format!("[[{title}]]"),
        Form::Wiki => format!("[[{title}|{}]]", escape_wiki(&label)),
    })
}

/// A unit by its label: that of the entity its IRI names, or the IRI where it names none here.
async fn unit(ctx: &mut Ctx, iri: &str, chain: &[String]) -> Result<String, ApiError> {
    let iris = value_iris(ctx.registry().await?, &ctx.tenant.public_base);
    let stored = iris.store(iri).into_owned();
    let Ok(id) = named(ctx, &stored).await else {
        return Ok(iri.to_string());
    };
    Ok(match find(ctx, &id).await? {
        Some(found) => label_of(&found, &id, chain),
        None => id.as_str().to_string(),
    })
}

/// A time, with its calendar where the form or `showcalendar` asks for it.
fn time(form: Form, t: &Time, options: &Map<String, Value>) -> String {
    let text = form.text(&format::time(t));
    if form == Form::Html {
        return match format::calendar_to_show(t) {
            Some(name) => format!("{text}<sup class=\"wb-calendar-name\">{name}</sup>"),
            None => text,
        };
    }
    let calendar = match options.get("showcalendar") {
        Some(Value::Bool(true)) => format::calendar_name(t),
        Some(Value::String(s)) if s == "auto" => format::calendar_to_show(t),
        _ => None,
    };
    match calendar {
        Some(name) => format!("{text} ({name})"),
        None => text,
    }
}

/// The data value a request gives.
fn datavalue(ctx: &Ctx) -> Result<DataValue, ApiError> {
    let bad = |why: &str| ApiError::new("baddatavalue", why);
    let given: Value = serde_json::from_str(ctx.params.required("datavalue")?)
        .map_err(|_| bad("Failed to decode datavalue"))?;
    if !given.is_object() {
        return Err(bad("Failed to decode datavalue"));
    }
    if given.get("type").is_none() {
        return Err(bad("DataValue type is missing"));
    }
    let illegal = || {
        ApiError::new(
            "param-illegal",
            "An illegal set of parameters have been used.",
        )
    };
    match serde_json::from_value(given) {
        Ok(DataValue::Unknown { .. }) | Err(_) => Err(illegal()),
        Ok(value) => Ok(value),
    }
}

/// Runs `wbformatvalue`.
pub async fn wbformatvalue(ctx: &mut Ctx) -> Result<ApiResponse, ApiError> {
    ctx.caller.require("read")?;
    let generate = ctx.params.get("generate").unwrap_or("text/x-wiki");
    let form = Form::of(generate).ok_or_else(|| ApiError::bad_value("generate", generate))?;
    let value = datavalue(ctx)?;
    if ctx.params.get("datatype").is_some() && ctx.params.get("property").is_some() {
        return Err(mixed("datatype", "property"));
    }
    let mut datatype = listed(ctx)?;
    let mut note = None;
    let mut formatter = None;
    if let Some(property) = ctx.params.get("property").map(str::to_string) {
        let id = named(ctx, &property).await.map_err(|_| no_property())?;
        let found = find(ctx, &id).await?;
        match found.and_then(|f| f.datatype) {
            None => {
                note = Some(format!(
                    "Property {} not found, cannot determine the data type to use.",
                    id.as_str()
                ));
            }
            Some(d) => {
                let kind = value.value_type_name();
                if let Some(want) = d.value_type().map(ValueType::name)
                    && want != kind
                {
                    note = Some(format!(
                        "The value's type \"{kind}\" does not match Property's type \"{want}\"."
                    ));
                } else {
                    if d == DataType::ExternalId && form != Form::Plain {
                        formatter = formatter_of(ctx, &id).await?;
                    }
                    datatype = Some(d);
                }
            }
        }
    }
    // Options that cannot be read are passed over, as in Wikibase.
    let options = options(ctx).unwrap_or_default();
    let chain = language_chain(&language(ctx, &options), false);
    let text = match &value {
        DataValue::String(s) => match &formatter {
            Some(f) => identifier(form, f, s),
            None => string(form, datatype.as_ref(), s),
        },
        DataValue::EntityId(e) => {
            let id = named(ctx, e.id.as_str()).await.map_err(|_| {
                ApiError::new(
                    "param-illegal",
                    "An illegal set of parameters have been used.",
                )
            })?;
            let value = EntityIdValue {
                entity_type: e.entity_type.clone(),
                id,
            };
            entity(ctx, form, &value, &chain).await?
        }
        DataValue::Time(t) => time(form, t, &options),
        DataValue::GlobeCoordinate(g) => form.text(&format::coordinate(g)),
        DataValue::MonolingualText(t) => {
            let (text, lang) = (form.text(&t.text), escape_html(&t.language));
            match form {
                Form::Plain => text,
                Form::Wiki => format!("<span lang=\"{lang}\">{text}</span>"),
                // The language by its code: the API has no table of languages' names.
                Form::Html => format!(
                    "<span lang=\"{lang}\" class=\"wb-monolingualtext-value\">{text}</span> \
                     <span class=\"wb-monolingualtext-language-name\" dir=\"auto\">({lang})</span>"
                ),
            }
        }
        DataValue::Quantity(q) => {
            let amount = form.text(&format::amount(q));
            if q.unit == "1" {
                amount
            } else {
                let unit = form.text(&unit(ctx, &q.unit, &chain).await?);
                match form {
                    Form::Html => format!("{amount} <span class=\"wb-unit\">{unit}</span>"),
                    _ => format!("{amount} {unit}"),
                }
            }
        }
        // Refused above; the model may gain a kind this does not know.
        other => {
            return Err(ApiError::new(
                "param-illegal",
                format!("No formatter for \"{}\".", other.value_type_name()),
            ));
        }
    };
    let text = match note {
        Some(note) => form.noted(&text, &note),
        None => text,
    };
    Ok(ApiResponse::ok(json!({"result": text})))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 18 §2.3: a value written as wikitext begins no list, no link and no signature.
    #[test]
    fn wikitext_is_read_as_the_text_it_was() {
        assert_eq!(escape_wiki("a # b - c: d"), "a # b - c: d");
        assert_eq!(escape_wiki("# a\n* b"), "&#35; a\n&#42; b");
        assert_eq!(
            escape_wiki("http://x __TOC__ ~~~~"),
            "http&#58;//x &#95;_TOC&#95;_ &#126;&#126;&#126;&#126;"
        );
        assert_eq!(
            escape_wiki("{{a|b=c}}"),
            "&#123;&#123;a&#124;b&#61;c&#125;&#125;"
        );
    }

    /// 18 §2.3: a URL that is no link is written as its text, so that no value puts a script
    /// in a page.
    #[test]
    fn only_a_url_is_linked() {
        let html = |url| string(Form::Html, Some(&DataType::Url), url);
        assert!(html("https://example.org/a?b=\u{27}c").starts_with("<a "));
        for not_one in [
            "javascript:alert(1)",
            "https://a.example/\"onclick=x",
            "a",
            "",
        ] {
            assert_eq!(html(not_one), escape_html(not_one));
        }
        assert_eq!(url_problem("mailto:").map(|p| p.code), Some("bad-url"));
    }
}
