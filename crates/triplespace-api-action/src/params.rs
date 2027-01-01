//! Request parameters (mediawiki-compat §2.2–2.3): the query string and a form body merged
//! into one map, with MediaWiki's conventions — a boolean is true if present at all, a
//! multi-value list splits on `|` or U+001F, `formatversion` is 1 or 2.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use scatter_normalize::text;

use crate::response::ApiError;

/// The parameters of one request.
#[derive(Debug, Clone, Default)]
pub struct Params {
    map: BTreeMap<String, String>,
    /// Whether the request was a POST.
    pub posted: bool,
    /// Whether the body carried the token (a token in the query string is `mustpostparams`).
    in_body: std::collections::BTreeSet<String>,
    /// The files a `multipart/form-data` body carried, by field name (`xml` for
    /// `action=import`).
    files: BTreeMap<String, Vec<u8>>,
    /// Whether the URL or the body says `origin=*`, whatever the other says.
    from_anyone: bool,
    /// The parameters whose text was changed as it was read ([`kept`]); a JSON one is read
    /// when its module asks for it ([`Params::json`]).
    changed: Arc<Mutex<BTreeSet<String>>>,
}

/// A parameter's text as it is read (18 §1.9; mediawiki-compat §2.3): MediaWiki's reading,
/// with U+FFFD for a character that cannot be kept, but without its NFC. The U+001F that
/// separates a list which begins with one is kept, and so is a password, which is stored
/// nowhere and has to be the one it was.
fn kept<'a>(name: &str, value: &'a str) -> Cow<'a, str> {
    if name.ends_with("password") || name == "retype" {
        return Cow::Borrowed(value);
    }
    if !value.starts_with(LIST) {
        return text::kept(value);
    }
    let parts: Vec<Cow<'_, str>> = value.split(LIST).map(text::kept).collect();
    if parts.iter().all(|p| matches!(p, Cow::Borrowed(_))) {
        return Cow::Borrowed(value);
    }
    Cow::Owned(parts.join("\u{1f}"))
}

/// Reads a JSON document that a request carries, the strings in it as any parameter's text
/// is read: Wikibase cleans those of its JSON so too. [`Params::json`] reads a parameter.
///
/// # Errors
///
/// What is not JSON, or not the JSON of a `T`.
pub fn json<T: serde::de::DeserializeOwned>(document: &str) -> serde_json::Result<T> {
    serde_json::from_str(&text::kept_json(document))
}

/// What separates the values of a list that begins with it, so that one may hold a bar.
const LIST: char = '\u{1f}';

/// Whether a parameter is `origin=*`.
fn says_anyone(name: &str, value: &str) -> bool {
    name == "origin" && value == "*"
}

impl Params {
    /// Whether the request is one any site may send (`origin=*`; 18 §1.7), which has no
    /// account.
    #[must_use]
    pub fn from_anyone(&self) -> bool {
        self.from_anyone
    }

    /// From a query string and an optional `application/x-www-form-urlencoded` body.
    #[must_use]
    pub fn parse(query: Option<&str>, body: Option<&str>, posted: bool) -> Self {
        let mut p = Self {
            posted,
            ..Self::default()
        };
        if let Some(q) = query {
            for (k, v) in url::form_urlencoded::parse(q.as_bytes()) {
                p.from_anyone |= says_anyone(&k, &v);
                p.set(k.into_owned(), &v);
            }
        }
        if let Some(b) = body {
            for (k, v) in url::form_urlencoded::parse(b.as_bytes()) {
                p.in_body.insert(k.to_string());
                p.from_anyone |= says_anyone(&k, &v);
                p.set(k.into_owned(), &v);
            }
        }
        p
    }

    /// Adds a field a `multipart/form-data` body carried: a text field as a body
    /// parameter, a file under its field name.
    pub fn add_part(&mut self, name: &str, text: Option<String>, file: Option<Vec<u8>>) {
        if let Some(f) = file {
            self.files.insert(name.to_string(), f);
        }
        if let Some(t) = text {
            self.in_body.insert(name.to_string());
            self.from_anyone |= says_anyone(name, &t);
            self.set(name.to_string(), &t);
        }
    }

    /// Sets a parameter a request carried, its text as it is read ([`kept`]). One given
    /// twice is the last.
    fn set(&mut self, name: String, value: &str) {
        let read = kept(&name, value);
        if matches!(read, Cow::Owned(_)) {
            self.noted().insert(name.clone());
        } else {
            self.noted().remove(&name);
        }
        self.map.insert(name, read.into_owned());
    }

    fn noted(&self) -> MutexGuard<'_, BTreeSet<String>> {
        self.changed.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The parameters whose text was changed as it was read, by name: what `badutf8` warns
    /// of.
    #[must_use]
    pub fn changed(&self) -> Vec<String> {
        self.noted().iter().cloned().collect()
    }

    /// Reads `document`, which the parameter `name` is or holds, as [`json`] does, and notes
    /// the parameter where a string in it was changed.
    ///
    /// # Errors
    ///
    /// As [`json`].
    pub fn json<T: serde::de::DeserializeOwned>(
        &self,
        name: &str,
        document: &str,
    ) -> serde_json::Result<T> {
        let read = text::kept_json(document);
        if matches!(read, Cow::Owned(_)) {
            self.noted().insert(name.to_string());
        }
        serde_json::from_str(&read)
    }

    /// A file a multipart body carried.
    #[must_use]
    pub fn file(&self, name: &str) -> Option<&[u8]> {
        self.files.get(name).map(Vec::as_slice)
    }

    /// The same parameters with every `{from}{rest}` also readable as `{to}{rest}`: how
    /// `prop=deletedrevisions` (`drv*`) reuses `prop=revisions` (`rv*`).
    #[must_use]
    pub fn with_prefix_as(&self, from: &str, to: &str) -> Self {
        let mut p = self.clone();
        for (k, v) in &self.map {
            if let Some(rest) = k.strip_prefix(from) {
                p.map.insert(format!("{to}{rest}"), v.clone());
            }
        }
        p
    }

    /// The same parameters with `name` set to `value`, or removed when `value` is `None`: how
    /// a generator hands `action=query` the page set it produced.
    #[must_use]
    pub fn with(&self, name: &str, value: Option<String>) -> Self {
        let mut p = self.clone();
        match value {
            Some(v) => {
                p.map.insert(name.to_owned(), v);
            }
            None => {
                p.map.remove(name);
            }
        }
        p
    }

    /// A parameter's value.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&str> {
        self.map.get(name).map(String::as_str)
    }

    /// A required parameter: `missingparam` when absent.
    pub fn required(&self, name: &str) -> Result<&str, ApiError> {
        self.get(name).ok_or_else(|| ApiError::missing_param(name))
    }

    /// A boolean: present (with any value) is true (compat §2.3).
    #[must_use]
    pub fn flag(&self, name: &str) -> bool {
        self.map.contains_key(name)
    }

    /// A multi-value parameter, split on `|` or U+001F; empty when absent.
    #[must_use]
    pub fn list(&self, name: &str) -> Vec<String> {
        let mut parts = self.parts(name).unwrap_or_default();
        parts.retain(|s| !s.is_empty());
        parts
    }

    /// The values of a multi-value parameter with the empty ones among them, for a module that
    /// refuses those; none for an empty parameter, `None` for an absent one.
    #[must_use]
    pub fn parts(&self, name: &str) -> Option<Vec<String>> {
        let v = self.get(name)?;
        // A list that begins with U+001F is separated by it, so that a value may hold a bar.
        let (list, sep) = v.strip_prefix(LIST).map_or((v, '|'), |rest| (rest, LIST));
        Some(if v.is_empty() {
            Vec::new()
        } else {
            list.split(sep).map(str::to_string).collect()
        })
    }

    /// An integer within a range.
    pub fn int(&self, name: &str, default: u64, min: u64, max: u64) -> Result<u64, ApiError> {
        let Some(v) = self.get(name) else {
            return Ok(default);
        };
        let n: u64 = v.parse().map_err(|_| ApiError::bad_integer(name, v))?;
        Ok(n.clamp(min, max))
    }

    /// `formatversion`: 1 (default) or 2.
    pub fn formatversion(&self) -> Result<u8, ApiError> {
        match self.get("formatversion").unwrap_or("1") {
            "1" => Ok(1),
            "2" | "latest" => Ok(2),
            v => Err(ApiError::bad_value("formatversion", v)),
        }
    }

    /// Whether the parameter came in the body rather than the query string.
    #[must_use]
    pub fn in_body(&self, name: &str) -> bool {
        self.in_body.contains(name)
    }

    /// Every parameter name, for the `unrecognizedparams` warning.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.map.keys().map(String::as_str)
    }

    /// Every parameter and its value, by name.
    pub fn pairs(&self) -> impl Iterator<Item = (&str, &str)> {
        self.map.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_and_splits() {
        let p = Params::parse(
            Some("action=query&bot=0"),
            Some("token=abc%2B%5C&ids=Q1|Q2"),
            true,
        );
        assert_eq!(p.get("action"), Some("query"));
        assert!(p.flag("bot"), "present is true, whatever the value");
        assert_eq!(p.get("token"), Some(r"abc+\"));
        assert!(p.in_body("token") && !p.in_body("action"));
        assert_eq!(p.list("ids"), vec!["Q1", "Q2"]);
        assert_eq!(p.formatversion().unwrap(), 1);
        assert!(p.required("missing").is_err());
    }

    #[test]
    fn text_that_cannot_be_kept_is_replaced_and_named() {
        let mut p = Params::parse(
            Some("titles=A%00B&ids=%1FQ1%1FQ|2&summary=fine%09%0A&page=x%00&page=y"),
            Some("tags=%1Fa%00%1Fb%7Cc&password=p%00&data=%7B%22a%22%3A%22%5Cu0000%22%7D"),
            true,
        );
        p.add_part("text", Some("t\u{1}\u{1f}".into()), None);
        p.add_part("lgpassword", Some("\0".into()), None);
        assert_eq!(p.get("titles"), Some("A\u{fffd}B"));
        assert_eq!(p.list("ids"), ["Q1", "Q|2"], "the separator is kept");
        assert_eq!(p.list("tags"), ["a\u{fffd}", "b|c"]);
        assert_eq!(p.get("text"), Some("t\u{fffd}\u{fffd}"));
        assert_eq!(
            p.get("password"),
            Some("p\0"),
            "a password is as it was sent"
        );
        assert_eq!(p.get("lgpassword"), Some("\0"));
        // What JSON holds escaped is changed, and named, when it is read as JSON.
        assert_eq!(p.changed(), ["tags", "text", "titles"]);
        let data: serde_json::Value = p.json("data", p.get("data").unwrap()).unwrap();
        assert_eq!(data, serde_json::json!({"a": "\u{fffd}"}));
        // The last of a parameter given twice counts.
        assert_eq!(p.get("page"), Some("y"));
        assert_eq!(
            p.changed(),
            ["data", "tags", "text", "titles"],
            "each parameter that was changed, by name"
        );
    }
}
