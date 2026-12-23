//! The response envelope (mediawiki-compat §2.1, §2.4): JSON, HTTP 200 even for an API
//! error, which travels as `{"error": {"code", "info"}}` with a `MediaWiki-API-Error`
//! header; warnings under `warnings`; `Set-Cookie` when a session was opened or ended.

use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value, json};

/// An Action API error.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{code}: {info}")]
pub struct ApiError {
    /// The code, `badtoken`.
    pub code: String,
    /// Human-readable.
    pub info: String,
    /// Extra fields beside `code` and `info` (an `editconflict` carries the current
    /// revision, 0012 §4).
    pub extra: Map<String, Value>,
}

// An `ApiError` is returned by value throughout, so it stays well under the size at which
// `clippy::result_large_err` asks for a box (128 bytes): a growing error fails here first.
const _: () = assert!(std::mem::size_of::<ApiError>() <= 96);

impl ApiError {
    /// A new error.
    pub fn new(code: impl Into<String>, info: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            info: info.into(),
            extra: Map::new(),
        }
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
        Self::new(
            "missingparam",
            format!("The \"{name}\" parameter must be set."),
        )
    }

    /// `badvalue`.
    #[must_use]
    pub fn bad_value(name: &str, value: &str) -> Self {
        Self::new(
            "badvalue",
            format!("Unrecognized value for parameter \"{name}\": {value}."),
        )
    }

    /// `permissiondenied`, naming what is missing (0016 §7; 0024 §8).
    #[must_use]
    pub fn permission_denied(what: &str) -> Self {
        Self::new(
            "permissiondenied",
            format!("The action you have requested is limited to users with the \"{what}\" right."),
        )
    }

    /// `internal_api_error_*` for a failure of ours.
    #[must_use]
    pub fn internal(e: impl std::fmt::Display) -> Self {
        let text = e.to_string();
        // A frozen or deleted tenant's record tables refuse every insert (0111 §10, A3):
        // MediaWiki's answer for a wiki that takes no writes.
        if is_frozen(&text) {
            return Self::new("readonly", "The wiki is currently in read-only mode.");
        }
        Self::new("internal_api_error", format!("[internal] {text}"))
    }

    /// The error as the response body.
    #[must_use]
    pub fn to_value(&self) -> Value {
        let mut e = Map::new();
        // Whatever a module called the failure, a write a frozen tenant refused is
        // `readonly` (0111 A3).
        if is_frozen(&self.info) {
            e.insert("code".into(), Value::String("readonly".into()));
            e.insert(
                "info".into(),
                Value::String("The wiki is currently in read-only mode.".into()),
            );
        } else {
            e.insert("code".into(), Value::String(self.code.clone()));
            e.insert("info".into(), Value::String(self.info.clone()));
        }
        for (k, v) in &self.extra {
            e.insert(k.clone(), v.clone());
        }
        e.insert(
            "*".into(),
            Value::String(
                "See https://www.mediawiki.org/wiki/API:Errors_and_warnings for notice on API errors."
                    .into(),
            ),
        );
        json!({"error": Value::Object(e)})
    }
}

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
    pub warnings: Vec<(String, String)>,
    /// Warnings by module in Wikibase's form: each a message object listed under the
    /// module's `messages`.
    pub messages: Vec<(String, Value)>,
    /// A `Set-Cookie` header to send.
    pub set_cookie: Option<String>,
    /// The error, if the request failed.
    pub error: Option<ApiError>,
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
    pub fn warn(&mut self, module: &str, text: &str) {
        self.warnings.push((module.to_string(), text.to_string()));
    }

    /// Adds a warning in Wikibase's form, a message object under the module's
    /// `messages`.
    pub fn message(&mut self, module: &str, message: Value) {
        self.messages.push((module.to_string(), message));
    }

    /// The JSON body.
    #[must_use]
    pub fn to_value(&self) -> Value {
        let mut out = match &self.error {
            Some(e) => e.to_value(),
            None => Value::Object(self.body.clone()),
        };
        if !(self.warnings.is_empty() && self.messages.is_empty())
            && let Value::Object(m) = &mut out
        {
            let mut w = Map::new();
            for (module, text) in &self.warnings {
                let entry = w.entry(module.clone()).or_insert_with(|| json!({}));
                if let Value::Object(e) = entry {
                    let star = e.entry("*").or_insert_with(|| json!(""));
                    if let Value::String(s) = star {
                        if !s.is_empty() {
                            s.push('\n');
                        }
                        s.push_str(text);
                    }
                }
            }
            for (module, message) in &self.messages {
                let entry = w.entry(module.clone()).or_insert_with(|| json!({}));
                if let Value::Object(e) = entry
                    && let Value::Array(list) = e.entry("messages").or_insert_with(|| json!([]))
                {
                    list.push(message.clone());
                }
            }
            m.insert("warnings".into(), Value::Object(w));
        }
        out
    }
}

impl IntoResponse for ApiResponse {
    fn into_response(self) -> Response {
        let (content_type, body) = match &self.raw {
            Some((ct, body)) if self.error.is_none() => (*ct, body.clone()),
            _ => (
                "application/json; charset=utf-8",
                self.to_value().to_string(),
            ),
        };
        let mut r: Response = Response::new(body.into());
        *r.status_mut() = StatusCode::OK;
        r.headers_mut()
            .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
        // An answer built here is private (03 §10.4); the dispatcher builds the public ones.
        let mut r = crate::http_cache::private(r);
        if let Some(e) = &self.error
            && let Ok(v) = HeaderValue::from_str(&e.code)
        {
            r.headers_mut().insert("MediaWiki-API-Error", v);
        }
        if let Some(c) = &self.set_cookie
            && let Ok(v) = HeaderValue::from_str(c)
        {
            r.headers_mut().insert(header::SET_COOKIE, v);
        }
        r
    }
}

/// Whether an error is a frozen tenant's refusal of a write (`log.refuse_frozen`).
#[must_use]
pub fn is_frozen(error: &str) -> bool {
    error.contains("ts-tenant-frozen") || error.contains("TSFRZ")
}
