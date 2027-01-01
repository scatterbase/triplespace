//! The response envelope (mediawiki-compat §2.1, §2.4): JSON, HTTP 200 even for an API
//! error, which travels as `{"error": {"code", "info"}}` with a `MediaWiki-API-Error`
//! header, or as the lists another `errorformat` asks for ([`crate::message`]); warnings
//! under `warnings`; `Set-Cookie` when a session was opened or ended.

use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response;
use serde_json::{Map, Value, json};

use crate::message::{Form, Message, Param};

/// An Action API error. A warning is one too: it says what it does in the same way.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{code}: {info}")]
pub struct ApiError {
    /// The code, `badtoken`.
    pub code: String,
    /// Human-readable, in English: the message's text where it has a key.
    pub info: String,
    /// Extra fields beside `code` and `info` (an `editconflict` carries the current
    /// revision, 0012 §4).
    pub extra: Map<String, Value>,
    /// The message `info` is the text of; none where the error has no key yet (18 §2.6).
    keyed: Option<Box<Message>>,
}

// An `ApiError` is returned by value throughout, so it stays well under the size at which
// `clippy::result_large_err` asks for a box (128 bytes): a growing error fails here first.
const _: () = assert!(std::mem::size_of::<ApiError>() <= 96);

impl ApiError {
    /// A new error whose text is no message yet: its key is `rawmessage`. One that a client
    /// or a translation would want a key for is made with [`ApiError::says`].
    pub fn new(code: impl Into<String>, info: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            info: info.into(),
            extra: Map::new(),
            keyed: None,
        }
    }

    /// A new error that says a message of the build's bundle, `i18n/en.json`, with its
    /// parameters as plain text (18 §2.6).
    pub fn says(
        code: impl Into<String>,
        key: &'static str,
        params: &[&dyn std::fmt::Display],
    ) -> Self {
        let params = params.iter().map(|p| Param::Text(p.to_string())).collect();
        Self::of(code, key, params)
    }

    fn of(code: impl Into<String>, key: &'static str, params: Vec<Param>) -> Self {
        let message = Message {
            key: key.into(),
            params,
        };
        Self {
            code: code.into(),
            info: message.english(),
            extra: Map::new(),
            keyed: Some(Box::new(message)),
        }
    }

    /// A warning that says a message, under the code MediaWiki gives one: the key without
    /// its prefix.
    #[must_use]
    pub fn warning(key: &'static str, params: &[&dyn std::fmt::Display]) -> Self {
        let code = ["ts-apiwarn-", "apiwarn-"]
            .iter()
            .find_map(|p| key.strip_prefix(p))
            .unwrap_or(key);
        Self::says(code, key, params)
    }

    /// The warning about something a client should stop using: MediaWiki's code for each is
    /// `deprecation`.
    #[must_use]
    pub fn deprecation(key: &'static str, params: &[&dyn std::fmt::Display]) -> Self {
        Self::says("deprecation", key, params)
    }

    /// `failed-save`: an edit, a move or an upload that could not be stored, and why.
    #[must_use]
    pub fn failed_save(why: &dyn std::fmt::Display) -> Self {
        Self::says("failed-save", "wikibase-api-failed-save", &[why])
    }

    /// The message it says.
    #[must_use]
    pub fn message(&self) -> Message {
        self.keyed
            .as_deref()
            .cloned()
            .unwrap_or_else(|| Message::raw(&self.info))
    }

    /// With an extra field.
    #[must_use]
    pub fn with(mut self, key: &str, value: Value) -> Self {
        self.extra.insert(key.to_string(), value);
        self
    }

    /// `missingparam`.
    #[must_use]
    pub fn missing_param(name: &str) -> Self {
        Self::says("missingparam", "paramvalidator-missingparam", &[&name])
    }

    /// `missingparam`, where one of several parameters has to be there.
    #[must_use]
    pub fn one_of(names: &[&str]) -> Self {
        Self::about("missingparam", "apierror-missingparam-one-of", names)
    }

    /// `missingparam`, where one or more of several parameters have to be there.
    #[must_use]
    pub fn at_least_one_of(names: &[&str]) -> Self {
        Self::about(
            "missingparam",
            "apierror-missingparam-at-least-one-of",
            names,
        )
    }

    /// `invalidparammix`: parameters that exclude each other.
    #[must_use]
    pub fn not_together(names: &[&str]) -> Self {
        Self::about("invalidparammix", "apierror-invalidparammix", names)
    }

    /// An error about several parameters, whose message takes their names and number.
    #[must_use]
    pub fn about(code: &str, key: &'static str, names: &[&str]) -> Self {
        let listed = names.iter().map(ToString::to_string).collect();
        Self::of(
            code,
            key,
            vec![Param::Names(listed), Param::Number(names.len())],
        )
    }

    /// `invalidtitle`.
    #[must_use]
    pub fn bad_title(title: &str) -> Self {
        Self::says("invalidtitle", "apierror-invalidtitle", &[&title])
    }

    /// `badvalue`.
    #[must_use]
    pub fn bad_value(name: &str, value: &str) -> Self {
        Self::says(
            "badvalue",
            "paramvalidator-badvalue-enumnotmulti",
            &[&name, &value],
        )
    }

    /// `badinteger`.
    #[must_use]
    pub fn bad_integer(name: &str, value: &str) -> Self {
        Self::says("badinteger", "paramvalidator-badinteger", &[&name, &value])
    }

    /// `mustbeposted`.
    #[must_use]
    pub fn must_be_posted(module: &str) -> Self {
        Self::says("mustbeposted", "apierror-mustbeposted", &[&module])
    }

    /// The warning about one value of a list that is not one of those a parameter takes.
    #[must_use]
    pub fn unrecognized_value(name: &str, value: &str) -> Self {
        Self::of(
            "unrecognizedvalues",
            "paramvalidator-unrecognizedvalues",
            vec![
                Param::Text(name.to_owned()),
                Param::Text(value.to_owned()),
                Param::List(vec![value.to_owned()]),
                Param::Number(1),
            ],
        )
        .with("values", json!([value]))
    }

    /// `permissiondenied`, naming what is missing (0016 §7; 0024 §8).
    #[must_use]
    pub fn permission_denied(what: &str) -> Self {
        Self::says("permissiondenied", "apierror-permissiondenied", &[&what])
    }

    /// `internal_api_error_*` for a failure of ours.
    #[must_use]
    pub fn internal(e: impl std::fmt::Display) -> Self {
        let text = e.to_string();
        // A frozen or deleted tenant's record tables refuse every insert (0111 §10, A3):
        // MediaWiki's answer for a wiki that takes no writes.
        if is_frozen(&text) {
            return Self::read_only();
        }
        Self::says(
            "internal_api_error",
            "apierror-exceptioncaught",
            &[&"internal", &text],
        )
    }

    fn read_only() -> Self {
        Self::says("readonly", "apierror-readonly", &[])
    }

    /// The error as it is answered: whatever a module called the failure, a write a frozen
    /// tenant refused is `readonly` (0111 A3).
    fn answered(&self) -> std::borrow::Cow<'_, Self> {
        if is_frozen(&self.info) {
            let mut e = Self::read_only();
            e.extra.clone_from(&self.extra);
            std::borrow::Cow::Owned(e)
        } else {
            std::borrow::Cow::Borrowed(self)
        }
    }

    /// `bc`'s `error` object, without the pointer to the documentation.
    fn object(&self) -> Map<String, Value> {
        let mut e = Map::new();
        e.insert("code".into(), json!(self.code));
        e.insert("info".into(), json!(self.info));
        e.extend(self.extra.clone());
        e
    }
}

/// Where an error points its reader.
const DOCREF: &str =
    "See https://www.mediawiki.org/wiki/API:Errors_and_warnings for notice on API errors.";

impl From<tokio_postgres::Error> for ApiError {
    fn from(e: tokio_postgres::Error) -> Self {
        Self::internal(e)
    }
}

impl From<deadpool_postgres::PoolError> for ApiError {
    fn from(e: deadpool_postgres::PoolError) -> Self {
        Self::internal(e)
    }
}

impl From<triplespace_accounts::AccountsError> for ApiError {
    fn from(e: triplespace_accounts::AccountsError) -> Self {
        Self::internal(e)
    }
}

impl From<scatter_projection::ProjectionError> for ApiError {
    fn from(e: scatter_projection::ProjectionError) -> Self {
        Self::internal(e)
    }
}

/// What a module produced.
#[derive(Debug, Default)]
pub struct ApiResponse {
    /// The body, without `warnings`.
    pub body: Map<String, Value>,
    /// Warnings by module.
    pub warnings: Vec<(String, ApiError)>,
    /// Warnings by module that `bc` gives in Wikibase's form: each a message object listed
    /// under the module's `messages`.
    pub messages: Vec<(String, ApiError)>,
    /// A `Set-Cookie` header to send.
    pub set_cookie: Option<String>,
    /// The error, if the request failed.
    pub error: Option<ApiError>,
    /// An error said beside the results and not in place of them, as `wbparsevalue` says the
    /// first value it could not read: the request did not fail.
    pub beside: Option<ApiError>,
    /// A body sent as it is, with its content type, in place of the JSON: what
    /// `exportnowrap` asks for (0047 §8.1). Warnings and the JSON body are then dropped,
    /// as MediaWiki drops them.
    pub raw: Option<(&'static str, String)>,
}

impl ApiResponse {
    /// A successful response with a body.
    #[must_use]
    pub fn ok(body: Value) -> Self {
        let body = match body {
            Value::Object(m) => m,
            other => {
                let mut m = Map::new();
                m.insert("result".into(), other);
                m
            }
        };
        Self {
            body,
            ..Self::default()
        }
    }

    /// A failed response.
    #[must_use]
    pub fn err(e: ApiError) -> Self {
        Self {
            error: Some(e),
            ..Self::default()
        }
    }

    /// Adds a warning.
    pub fn warn(&mut self, module: &str, what: ApiError) {
        self.warnings.push((module.to_string(), what));
    }

    /// Adds a warning in Wikibase's form, a message object under the module's
    /// `messages`.
    pub fn message(&mut self, module: &str, what: ApiError) {
        self.messages.push((module.to_string(), what));
    }

    /// Whether it says anything but its results.
    #[must_use]
    pub fn says_something(&self) -> bool {
        self.error.is_some()
            || self.beside.is_some()
            || !(self.warnings.is_empty() && self.messages.is_empty())
    }

    /// The JSON body, its errors and warnings in the form asked for (0012 §4, A108).
    #[must_use]
    pub fn to_value(&self, form: &Form) -> Value {
        let docref = if form.v2 { "docref" } else { "*" };
        let mut out = match &self.error {
            Some(_) => Map::new(),
            None => self.body.clone(),
        };
        if let Some(e) = self.error.as_ref().or(self.beside.as_ref()) {
            let e = e.answered();
            let failed = self.error.is_some();
            if form.lists() {
                out.insert("errors".into(), json!([form.entry(&e, form.module_of(&e))]));
                if failed {
                    out.insert(docref.into(), json!(DOCREF));
                }
            } else {
                let mut object = e.object();
                if failed {
                    object.insert(docref.into(), json!(DOCREF));
                }
                out.insert("error".into(), Value::Object(object));
            }
        }
        if !(self.warnings.is_empty() && self.messages.is_empty()) {
            let warnings = if form.lists() {
                self.warnings
                    .iter()
                    .chain(&self.messages)
                    .map(|(module, w)| form.entry(w, &crate::message::path_of(module)))
                    .collect()
            } else {
                Value::Object(self.warnings_by_module(form.v2))
            };
            out.insert("warnings".into(), warnings);
        }
        Value::Object(out)
    }

    /// `bc`'s warnings: one text for each module, a line for each warning, and Wikibase's
    /// `messages`.
    fn warnings_by_module(&self, v2: bool) -> Map<String, Value> {
        let mut by_module = Map::new();
        for (module, w) in &self.warnings {
            let entry = &mut by_module.entry(module.clone()).or_insert_with(|| json!({}))
                [if v2 { "warnings" } else { "*" }];
            *entry = match entry.as_str() {
                Some(said) => json!(format!("{said}\n{}", w.info)),
                None => json!(w.info),
            };
        }
        for (module, w) in &self.messages {
            let entry =
                &mut by_module.entry(module.clone()).or_insert_with(|| json!({}))["messages"];
            if entry.is_null() {
                *entry = json!([]);
            }
            if let Value::Array(list) = entry {
                list.push(json!({
                    "name": w.message().key,
                    "parameters": [],
                    "html": {"*": crate::html_escape(&w.info)},
                }));
            }
        }
        by_module
    }

    /// The HTTP response of a request refused before its module could run.
    pub fn refused(e: ApiError, form: &Form) -> Response {
        let refused = Self::err(e);
        let mut r: Response = Response::new(refused.to_value(form).to_string().into());
        *r.status_mut() = StatusCode::OK;
        r.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json; charset=utf-8"),
        );
        // An answer built here is private (03 §10.4); the dispatcher builds the public ones.
        let mut r = crate::http_cache::private(r);
        refused.headers(&mut r);
        r
    }

    /// The error's code and the cookie, as headers of the HTTP response.
    pub fn headers(&self, r: &mut Response) {
        if let Some(e) = &self.error
            && let Ok(v) = HeaderValue::from_str(&e.answered().code)
        {
            r.headers_mut().insert("MediaWiki-API-Error", v);
        }
        if let Some(c) = &self.set_cookie
            && let Ok(v) = HeaderValue::from_str(c)
        {
            r.headers_mut().insert(header::SET_COOKIE, v);
        }
    }
}

/// Whether an error is a frozen tenant's refusal of a write (`log.refuse_frozen`).
#[must_use]
pub fn is_frozen(error: &str) -> bool {
    error.contains("ts-tenant-frozen") || error.contains("TSFRZ")
}
