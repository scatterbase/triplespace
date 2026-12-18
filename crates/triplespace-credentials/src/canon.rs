//! A document's canonical form (25 §5.1): the N-Quads of its JSON-LD expansion, with
//! blank nodes named by RDFC-1.0. This is the one encoding a proof is made over.

use oxjsonld::{JsonLdParser, JsonLdRemoteDocument};
use oxrdf::Dataset;
use oxrdf::dataset::{CanonicalizationAlgorithm, CanonicalizationHashAlgorithm};
use serde_json::{Value, json};

use crate::Contexts;

/// A vocabulary no context defines. A term the document's contexts leave undefined
/// expands into it, where it can be seen.
const UNDEFINED: &str = "urn:x-triplespace-undefined:";

/// Why a document has no canonical form.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum CanonError {
    /// The document is not a JSON object with an `@context`.
    #[error("the document has no @context")]
    NoContext,
    /// The document is not valid JSON-LD, or names a context that is not pinned.
    #[error("the document is not valid JSON-LD: {0}")]
    Syntax(String),
    /// A term of the document is defined by none of its contexts, so a proof would not
    /// cover it. Carries the statement the term would have made.
    #[error("a term of the document is not defined by its contexts: {0}")]
    Undefined(String),
}

/// The canonical form of `doc`: its expansion as N-Quads, one statement a line, sorted,
/// with blank nodes named by RDFC-1.0 over SHA-256. Contexts are read from `contexts`
/// alone.
///
/// **A document with a term its contexts do not define is refused** (JSON-LD's safe
/// mode, which Data Integrity asks of a signer): expansion drops such a term without a
/// word, so the proof would cover less than the document shows. They are found by
/// expanding a second time under a catch-all vocabulary, put first so that a vocabulary
/// of the document's own still wins, and looking for what landed in it. This also turns
/// a processor's failure to apply a context into a refusal.
pub fn canonical(doc: &Value, contexts: &Contexts) -> Result<String, CanonError> {
    let own = match doc.get("@context") {
        Some(Value::Array(list)) => list.clone(),
        Some(one) => vec![one.clone()],
        None => return Err(CanonError::NoContext),
    };
    let mut probe = doc.clone();
    let mut widened = vec![json!({ "@vocab": UNDEFINED })];
    widened.extend(own);
    probe["@context"] = widened.into();
    let probed = expand(&probe, contexts)?;
    if let Some(line) = probed.iter().find(|line| line.contains(UNDEFINED)) {
        return Err(CanonError::Undefined(line.trim_end().to_owned()));
    }
    Ok(expand(doc, contexts)?.concat())
}

/// The sorted canonical N-Quads lines of `doc`, with no check for undefined terms.
fn expand(doc: &Value, contexts: &Contexts) -> Result<Vec<String>, CanonError> {
    let bytes = serde_json::to_vec(doc).map_err(|e| CanonError::Syntax(e.to_string()))?;
    let pinned = contexts.clone();
    let parser = JsonLdParser::new()
        .for_slice(&bytes)
        .with_load_document_callback(move |url, _| {
            let text = pinned
                .get(url)
                .ok_or_else(|| format!("the context {url} is not pinned"))?;
            Ok(JsonLdRemoteDocument {
                document: text.as_bytes().to_vec(),
                document_url: url.to_owned(),
            })
        });
    let mut dataset = Dataset::new();
    for quad in parser {
        dataset.insert(&quad.map_err(|e| CanonError::Syntax(e.to_string()))?);
    }
    dataset.canonicalize(CanonicalizationAlgorithm::Rdfc10 {
        hash_algorithm: CanonicalizationHashAlgorithm::Sha256,
    });
    let mut lines: Vec<String> = dataset.iter().map(|quad| format!("{quad} .\n")).collect();
    lines.sort_unstable();
    Ok(lines)
}
