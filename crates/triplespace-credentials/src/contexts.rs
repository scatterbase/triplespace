//! The JSON-LD contexts a credential may name (25 §5.1): local copies, never fetched.
//!
//! A context is part of what a proof covers, since it decides which IRI each term of the
//! document stands for. A processor that fetched it would sign, or accept, whatever the
//! context's host served that day.

use std::collections::BTreeMap;

/// The Verifiable Credentials 2.0 context.
pub const CREDENTIALS_V2: &str = "https://www.w3.org/ns/credentials/v2";
/// The Open Badges 3.0 context, version 3.0.3.
pub const OPEN_BADGES_V3: &str = "https://purl.imsglobal.org/spec/ob/v3p0/context-3.0.3.json";

/// A set of contexts by URL. A document naming any other is refused.
#[derive(Debug, Clone, Default)]
pub struct Contexts(BTreeMap<String, String>);

impl Contexts {
    /// The contexts a registry's credentials use: Verifiable Credentials 2.0 and Open
    /// Badges 3.0.3, as the files in this crate's `contexts/` directory.
    pub fn pinned() -> Self {
        Self::default()
            .with(
                CREDENTIALS_V2,
                include_str!("../contexts/credentials-v2.json"),
            )
            .with(OPEN_BADGES_V3, include_str!("../contexts/ob-3.0.3.json"))
    }

    /// The set with one more context, the JSON document `text` under `url`.
    #[must_use]
    pub fn with(mut self, url: impl Into<String>, text: impl Into<String>) -> Self {
        self.0.insert(url.into(), text.into());
        self
    }

    /// The context document at `url`, if the set holds it.
    pub fn get(&self, url: &str) -> Option<&str> {
        self.0.get(url).map(String::as_str)
    }
}
