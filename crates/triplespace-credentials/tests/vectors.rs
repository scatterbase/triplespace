//! The W3C's own test vectors for `eddsa-rdfc-2022` (`docs/samples/vc-di-eddsa/`), and
//! an Open Badges award and status list against a second implementation's canonical form.

use ed25519_dalek::SigningKey;
use serde_json::Value;
use sha2::{Digest, Sha256};
use triplespace_credentials::{
    CanonError, Contexts, ProofError, ProofOptions, canonical, multibase, public_key,
    public_key_multibase, sign, verify,
};

fn sample(path: &str) -> String {
    let root = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/samples/vc-di-eddsa/"
    );
    std::fs::read_to_string(format!("{root}{path}")).unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn fixture(path: &str) -> String {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/");
    std::fs::read_to_string(format!("{root}{path}")).unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn json(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, b| {
        write!(out, "{b:02x}").unwrap();
        out
    })
}

/// The pinned contexts, with the two the W3C's examples name.
fn contexts() -> Contexts {
    Contexts::pinned()
        .with(
            "https://www.w3.org/ns/credentials/examples/v2",
            sample("contexts/examples-v2.json"),
        )
        .with(
            "https://w3id.org/citizenship/v4rc1",
            sample("contexts/citizenship-v4rc1.json"),
        )
}

/// The vectors' key: the seed is the private multibase value past its two-byte prefix.
fn vector_key() -> SigningKey {
    let keys = json(&sample("keyPair.json"));
    let secret = multibase::decode(keys["privateKeyMultibase"].as_str().unwrap()).unwrap();
    assert_eq!(secret[..2], [0x80, 0x26]);
    let key = SigningKey::from_bytes(secret[2..].try_into().unwrap());
    let public = keys["publicKeyMultibase"].as_str().unwrap();
    assert_eq!(public_key_multibase(&key.verifying_key()), public);
    assert_eq!(public_key(public).unwrap(), key.verifying_key());
    key
}

// 0122 §10; 25 §5.1: the canonical forms, the hashes and the signature of the
// specification's first vector, byte for byte.
#[test]
fn the_alumni_vector_is_reproduced() {
    let contexts = contexts();
    let key = vector_key();
    let doc = json(&sample("unsigned.json"));
    let config = json(&sample("alumni/proofConfigDataInt.json"));

    let document = canonical(&doc, &contexts).unwrap();
    assert_eq!(document, sample("alumni/canonDocDataInt.txt"));
    assert_eq!(
        hex(&Sha256::digest(document.as_bytes())),
        sample("alumni/docHashDataInt.txt").trim()
    );
    let proof = canonical(&config, &contexts).unwrap();
    assert_eq!(proof, sample("alumni/proofCanonDataInt.txt"));
    assert_eq!(
        hex(&Sha256::digest(proof.as_bytes())),
        sample("alumni/proofHashDataInt.txt").trim()
    );

    let options = ProofOptions {
        created: config["created"].as_str().unwrap().into(),
        verification_method: config["verificationMethod"].as_str().unwrap().into(),
    };
    let signed = sign(&doc, &options, &contexts, &key).unwrap();
    let expected = json(&sample("alumni/signedDataInt.json"));
    assert_eq!(signed, expected);
    let value = signed["proof"]["proofValue"].as_str().unwrap();
    assert_eq!(value, sample("alumni/sigBTC58DataInt.txt").trim());
    assert_eq!(
        hex(&multibase::decode(value).unwrap()),
        sample("alumni/sigHexDataInt.txt").trim()
    );

    let public = key.verifying_key();
    let method = verify(&expected, &contexts, |_| Some(public)).unwrap();
    assert_eq!(method, options.verification_method);
}

// 25 §5.1: what a proof refuses. A changed document, another key, an unknown key, a
// document signed twice, and a proof whose own contexts are not the document's.
#[test]
fn a_proof_covers_the_document() {
    let contexts = contexts();
    let public = vector_key().verifying_key();
    let signed = json(&sample("alumni/signedDataInt.json"));

    let mut changed = signed.clone();
    changed["credentialSubject"]["alumniOf"] = "Another School".into();
    assert_eq!(
        verify(&changed, &contexts, |_| Some(public)),
        Err(ProofError::BadSignature)
    );

    let other = SigningKey::from_bytes(&[7; 32]).verifying_key();
    assert_eq!(
        verify(&signed, &contexts, |_| Some(other)),
        Err(ProofError::BadSignature)
    );
    assert_eq!(
        verify(&signed, &contexts, |_| None),
        Err(ProofError::UnknownKey)
    );

    // Key order and white space are not part of what is signed.
    let pretty = json(&serde_json::to_string_pretty(&signed).unwrap());
    assert!(verify(&pretty, &contexts, |_| Some(public)).is_ok());

    // One valid proof is enough, and a proof of another kind is passed over.
    let mut two = signed.clone();
    two["proof"] = serde_json::json!([{ "type": "SomethingElse" }, signed["proof"]]);
    assert!(verify(&two, &contexts, |_| Some(public)).is_ok());
    let mut none = signed.clone();
    none["proof"] = serde_json::json!({ "type": "SomethingElse" });
    assert_eq!(
        verify(&none, &contexts, |_| Some(public)),
        Err(ProofError::NoProof)
    );

    let mut foreign = signed.clone();
    foreign["proof"]["@context"] = "https://example.org/other".into();
    assert_eq!(
        verify(&foreign, &contexts, |_| Some(public)),
        Err(ProofError::ProofContext)
    );

    let options = ProofOptions {
        created: "2026-12-17T10:00:00Z".into(),
        verification_method: "urn:k".into(),
    };
    assert_eq!(
        sign(
            &signed,
            &options,
            &contexts,
            &SigningKey::from_bytes(&[7; 32])
        ),
        Err(ProofError::AlreadyProved)
    );
}

// 25 §5.1: a term no context defines is refused, not dropped, and so is a context that is
// not pinned.
#[test]
fn an_undefined_term_is_refused() {
    let pinned = Contexts::pinned();
    let mut doc = json(&fixture("award.json"));
    assert!(canonical(&doc, &pinned).is_ok());
    doc["credentialSubject"]["nickname"] = "Zed".into();
    assert!(
        matches!(canonical(&doc, &pinned), Err(CanonError::Undefined(line)) if line.contains("nickname"))
    );

    // The examples context is not among the pinned ones.
    let alumni = json(&sample("unsigned.json"));
    assert!(
        matches!(canonical(&alumni, &pinned), Err(CanonError::Syntax(why)) if why.contains("not pinned"))
    );
    assert_eq!(
        canonical(&serde_json::json!({ "name": "x" }), &pinned),
        Err(CanonError::NoContext)
    );
}

// 25 §5.1: the specification's second vector has a node of two types that each bring a
// context, which `oxjsonld` 0.2.8 reads wrongly, applying only the last (0122 A11). The
// check for undefined terms turns that into a refusal. When this test fails because the
// document is read, the processor is fixed: compare with the vector as the first test does.
#[test]
fn two_scoped_types_on_one_node_are_refused() {
    let doc = json(&sample("employmentAuth.json"));
    match canonical(&doc, &contexts()) {
        Err(CanonError::Undefined(_)) => {}
        Ok(form) => {
            assert_eq!(form, sample("employment/canonDocDataInt.txt"));
            panic!("the processor now reads two scoped types: check the whole vector here");
        }
        Err(other) => panic!("{other}"),
    }
}

// 0122 §10; 25 §5.1: an Open Badges award and a status list in a registry's shape. Their
// canonical forms are those of pyld 2.0.4 (`tests/fixtures/README.md`), and a proof made
// over them verifies.
#[test]
fn an_award_and_a_status_list_are_signed() {
    let contexts = Contexts::pinned();
    let key = SigningKey::from_bytes(&[7; 32]);
    let public = key.verifying_key();
    let options = json(&fixture("proof.json"));
    for name in ["award", "status"] {
        let doc = json(&fixture(&format!("{name}.json")));
        assert_eq!(
            canonical(&doc, &contexts).unwrap(),
            fixture(&format!("{name}.nq")),
            "{name}"
        );
        let mut config = options.clone();
        config["@context"] = doc["@context"].clone();
        assert_eq!(
            canonical(&config, &contexts).unwrap(),
            fixture(&format!("{name}.proof.nq")),
            "{name}"
        );

        let options = ProofOptions {
            created: options["created"].as_str().unwrap().into(),
            verification_method: options["verificationMethod"].as_str().unwrap().into(),
        };
        let signed = sign(&doc, &options, &contexts, &key).unwrap();
        assert_eq!(signed["proof"]["cryptosuite"], "eddsa-rdfc-2022");
        assert_eq!(
            verify(&signed, &contexts, |_| Some(public)).unwrap(),
            options.verification_method
        );
        let mut later = signed.clone();
        later["validUntil"] = "2099-01-01T00:00:00Z".into();
        assert_eq!(
            verify(&later, &contexts, |_| Some(public)),
            Err(ProofError::BadSignature)
        );
    }
}
