//! The `eddsa-rdfc-2022` Data Integrity proof (25 §5.1; 0122 §10): an Ed25519 signature
//! over the hash of the proof options' canonical form and the hash of the document's.

use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::canon::{CanonError, canonical};
use crate::{Contexts, multibase};

/// The cryptosuite's name, as a proof's `cryptosuite` gives it.
pub const CRYPTOSUITE: &str = "eddsa-rdfc-2022";
const PROOF_TYPE: &str = "DataIntegrityProof";
const PURPOSE: &str = "assertionMethod";

/// What a proof says of itself, beside its value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProofOptions {
    /// When the proof was made, as an `xsd:dateTime` such as `2026-12-17T10:00:00Z`.
    pub created: String,
    /// The IRI of the key's verification method (25 §5.2).
    pub verification_method: String,
}

/// Why a proof was not made, or did not verify.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ProofError {
    /// The document or its proof options have no canonical form.
    #[error(transparent)]
    Canon(#[from] CanonError),
    /// The document is not a JSON object.
    #[error("the document is not a JSON object")]
    NotAnObject,
    /// The document to sign already carries a proof.
    #[error("the document already has a proof")]
    AlreadyProved,
    /// The document carries no `eddsa-rdfc-2022` proof for the purpose of asserting it.
    #[error("the document has no {CRYPTOSUITE} proof")]
    NoProof,
    /// A proof names its own `@context`, and the document's does not begin with it.
    #[error("the proof's @context is not the start of the document's")]
    ProofContext,
    /// A proof's value or verification method is missing or malformed.
    #[error("the proof is malformed: {0}")]
    Malformed(&'static str),
    /// No verification method a proof names is known to the caller.
    #[error("no proof names a known key")]
    UnknownKey,
    /// The signature is not the key's over this document and these options.
    #[error("the signature does not verify")]
    BadSignature,
}

/// The 64 bytes the signature covers: SHA-256 of the options' canonical form, then
/// SHA-256 of the document's. The options are read under the document's contexts.
fn hash_data(
    doc: &Map<String, Value>,
    options: &Map<String, Value>,
    contexts: &Contexts,
) -> Result<[u8; 64], ProofError> {
    let mut config = options.clone();
    config.insert(
        "@context".into(),
        doc.get("@context").cloned().unwrap_or(Value::Null),
    );
    let config = canonical(&Value::Object(config), contexts)?;
    let document = canonical(&Value::Object(doc.clone()), contexts)?;
    let mut out = [0; 64];
    out[..32].copy_from_slice(&Sha256::digest(config.as_bytes()));
    out[32..].copy_from_slice(&Sha256::digest(document.as_bytes()));
    Ok(out)
}

/// `doc` with a `proof` by `key`: the document unchanged but for that member.
///
/// The proof covers the document's canonical form ([`canonical`]), so a document with a
/// term its contexts do not define is refused rather than signed in part.
pub fn sign(
    doc: &Value,
    options: &ProofOptions,
    contexts: &Contexts,
    key: &SigningKey,
) -> Result<Value, ProofError> {
    let object = doc.as_object().ok_or(ProofError::NotAnObject)?;
    if object.contains_key("proof") {
        return Err(ProofError::AlreadyProved);
    }
    let mut proof = json!({
        "type": PROOF_TYPE,
        "cryptosuite": CRYPTOSUITE,
        "created": options.created,
        "verificationMethod": options.verification_method,
        "proofPurpose": PURPOSE,
    });
    let fields = proof.as_object().ok_or(ProofError::NotAnObject)?;
    let signature = key.sign(&hash_data(object, fields, contexts)?);
    proof["proofValue"] = multibase::encode(&signature.to_bytes()).into();
    let mut signed = object.clone();
    signed.insert("proof".into(), proof);
    Ok(Value::Object(signed))
}

/// Checks a signed document, and answers with the verification method whose proof
/// verified. `key_of` gives the public key of a verification method, or `None` for one
/// the caller does not know.
///
/// One valid proof is enough (25 §5.1): of the document's proofs, those by this
/// cryptosuite for asserting it are tried in turn, and proofs of any other kind are
/// passed over. Whether the key was valid when the proof was made is the caller's to
/// decide, from the answer.
pub fn verify(
    signed: &Value,
    contexts: &Contexts,
    key_of: impl Fn(&str) -> Option<VerifyingKey>,
) -> Result<String, ProofError> {
    let mut doc = signed.as_object().ok_or(ProofError::NotAnObject)?.clone();
    let proofs = match doc.remove("proof") {
        Some(Value::Array(list)) => list,
        Some(one) => vec![one],
        None => return Err(ProofError::NoProof),
    };
    let mut failure = ProofError::NoProof;
    for proof in &proofs {
        let Some(proof) = proof.as_object() else {
            continue;
        };
        let is = |field: &str, value: &str| proof.get(field).and_then(Value::as_str) == Some(value);
        if !(is("type", PROOF_TYPE)
            && is("cryptosuite", CRYPTOSUITE)
            && is("proofPurpose", PURPOSE))
        {
            continue;
        }
        match verify_one(&doc, proof, contexts, &key_of) {
            Ok(method) => return Ok(method),
            Err(e) => failure = e,
        }
    }
    Err(failure)
}

fn verify_one(
    doc: &Map<String, Value>,
    proof: &Map<String, Value>,
    contexts: &Contexts,
    key_of: &impl Fn(&str) -> Option<VerifyingKey>,
) -> Result<String, ProofError> {
    let mut options = proof.clone();
    let value = options.remove("proofValue");
    let value = value
        .as_ref()
        .and_then(Value::as_str)
        .ok_or(ProofError::Malformed("proofValue"))?;
    let method = proof
        .get("verificationMethod")
        .and_then(Value::as_str)
        .ok_or(ProofError::Malformed("verificationMethod"))?;
    // A proof may carry the contexts it was made under; the document's must begin with them.
    if let Some(own) = options.remove("@context") {
        let list = |v: &Value| match v {
            Value::Array(list) => list.clone(),
            one => vec![one.clone()],
        };
        let of_doc = doc.get("@context").map(list).unwrap_or_default();
        if !of_doc.starts_with(&list(&own)) {
            return Err(ProofError::ProofContext);
        }
    }
    let bytes = multibase::decode(value).map_err(|_| ProofError::Malformed("proofValue"))?;
    let signature =
        Signature::from_slice(&bytes).map_err(|_| ProofError::Malformed("proofValue"))?;
    let key = key_of(method).ok_or(ProofError::UnknownKey)?;
    let data = hash_data(doc, &options, contexts)?;
    key.verify(&data, &signature)
        .map_err(|_| ProofError::BadSignature)?;
    Ok(method.to_owned())
}
