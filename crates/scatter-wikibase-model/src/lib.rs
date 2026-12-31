//! The Wikibase data model (ADR 0005 §2; [wikibase-compat.md](../../../docs/api/wikibase-compat.md)
//! §2–3), with the three entity ID forms of 0017 §1 and the keyed entity types of 0009 §3 and
//! 0017 §5.
//!
//! The model mirrors Wikibase's canonical JSON faithfully. 0006 §2 makes the stored form
//! "the JSON's structure and nothing else", and 0004 §7 says stored values are never
//! changed, so this crate holds what a source asserted, in the shape it asserted it:
//! sitelinks stay keyed by site with their title and URL, values keep the strings
//! Wikibase gives them, and property order inside qualifiers and references is data.
//! Normalization (URLs, value keys, IDs) is a function over the model, in
//! `scatter-normalize` and the projections, not a transformation at parse time.
//!
//! Two derivable fields are dropped at ingest and recomputed on output (0006 §2, as
//! amended): the `hash` on snaks and references, and `numeric-id` beside `id` on entity
//! values. [`json::Form::Storage`] is the form without them, which the log stores;
//! [`json::Form::Wikibase`] is what the API serves. [`hash::Hasher`] reproduces Wikibase's
//! own hash computation, PHP serializations and all, so that a recomputed hash equals the
//! one Wikidata serves for mirrored data; [`hash::Hasher::reconcile`] is the ingest guard
//! that checks it does, and keeps upstream's hash in place where it does not.
//!
//! What Triplespace adds over the model is in the crates above it (0115 §13): statement keys,
//! the search document and badges in `scatter-wikibase-fusion`, and value IRIs stored as
//! entity IDs in `scatter-wikibase-ids`, which the [`Hasher`] reaches through [`ValueIriMap`].
//!
//! Canonical JSON ([`json::canonical`]) sorts object keys the way the core deterministic
//! CBOR encoding does (by encoded bytes: shorter keys first, then bytewise), so that
//! JSON → CBOR → JSON reproduces the bytes.
//!
//! This crate is pure (0005 §3, rule 2) and, through `scatter-wikibase-shape`, has to build
//! for `wasm32-unknown-unknown`.

#![forbid(unsafe_code)]

// The README's example compiles and runs as a doctest (0115 §3).
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct ReadmeDoctests;

mod decimal;
pub mod entity;
pub mod format;
pub mod hash;
pub mod id;
pub mod iris;
pub mod json;
pub mod parse;
mod php;
pub mod sites;
pub mod statement;
pub mod value;

pub use entity::{Entity, EntityType, PageInfo, ParsedEntity, Sitelink, Term};
pub use hash::{HashMismatches, Hasher};
pub use id::{EntityId, IdParseError, LexemePart, StatementId, Subject};
pub use iris::{ValueIriMap, map_value_iris};
pub use json::{Form, JsonError};
pub use php::float_string as php_float_string;
pub use sites::{Site, SiteRegistry, SiteRegistryError};
pub use statement::{Rank, Reference, Snak, SnakKind, Statement};
pub use value::{
    DataType, DataValue, EntityIdValue, GlobeCoordinate, MonolingualText, Quantity, Time, ValueType,
};

/// The default site-alias registry, embedded at build time from `registry/sites.toml`, a
/// symlink to the repository's `docs/registry/sites.toml` that `cargo package` stores as a
/// file (0115 §2).
pub const SITES_TOML: &str = include_str!("../registry/sites.toml");

#[cfg(test)]
mod registry_tests {
    /// The embedded registry is the repository's: this fails a checkout that did not make
    /// the symlink, or a copy that has drifted (0115 §2).
    #[test]
    fn embedded_registry_is_the_repository_s() {
        let docs = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../docs/registry/sites.toml"
        );
        if let Ok(text) = std::fs::read_to_string(docs) {
            assert_eq!(super::SITES_TOML, text);
        }
    }
}
