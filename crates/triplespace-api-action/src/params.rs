//! Request parameters (mediawiki-compat §2.2–2.3): the query string and a form body merged
//! into one map, with MediaWiki's conventions — a boolean is true if present at all, a
//! multi-value list splits on `|` or U+001F, `formatversion` is 1 or 2.

use std::collections::BTreeMap;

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
}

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
                p.map.insert(k.into_owned(), v.into_owned());
            }
        }
        if let Some(b) = body {
            for (k, v) in url::form_urlencoded::parse(b.as_bytes()) {
                p.in_body.insert(k.to_string());
                p.from_anyone |= says_anyone(&k, &v);
                p.map.insert(k.into_owned(), v.into_owned());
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
            self.map.insert(name.to_string(), t);
        }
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
        let (list, sep) = v
            .strip_prefix('\u{1f}')
            .map_or((v, '|'), |rest| (rest, '\u{1f}'));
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
}
