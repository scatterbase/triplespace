//! A stored document is served only once bound to its route (0128 §2; 25 §5.4).

use ed25519_dalek::{SigningKey, VerifyingKey};
use serde_json::Value;
use triplespace_credentials::{
    Achievement, Award, Check, Contexts, ProofOptions, Refused, Registry, ServedCredential,
    ServedStatusList, StatusList, credential, proof_key_ids, sign,
};

const BASE: &str = "https://registry.example/w/rest.php/triplespace/v0";
const SHORT: &str = "https://registry.example/rest.php/triplespace/v0";
const REGISTRIES: [Registry<'static>; 2] = [
    Registry {
        base: BASE,
        name: "",
    },
    Registry {
        base: SHORT,
        name: "",
    },
];

fn issuer() -> SigningKey {
    SigningKey::from_bytes(&[7; 32])
}

/// Seconds past 2026-12-17T10:00 as µs, for times written `2026-12-17T10:00:{ss}Z`.
fn time_of(text: &str) -> Option<u64> {
    let seconds = text.strip_prefix("2026-12-17T10:00:")?.strip_suffix('Z')?;
    Some(seconds.parse::<u64>().ok()? * 1_000_000)
}

/// Key `k1` is the issuer's, in force for proofs made before second 50.
fn key_of(id: &str, created: &str) -> Result<VerifyingKey, String> {
    if id != "k1" {
        return Err(format!("no signing key {id} is registered"));
    }
    match time_of(created) {
        Some(t) if t < 50_000_000 => Ok(issuer().verifying_key()),
        Some(_) => Err("key k1 was not in force when it was signed".into()),
        None => Err("its proof's created is not a time".into()),
    }
}

fn check(contexts: &Contexts) -> Check<'_> {
    Check {
        registries: &REGISTRIES,
        contexts,
        key_of: &key_of,
        time_of: &time_of,
    }
}

fn award(item: &str) -> Award {
    Award {
        item: item.into(),
        achievement: Achievement {
            item: "Q12".into(),
            name: "Certified Editor".into(),
            description: "Passed the assessment.".into(),
            criteria: None,
        },
        recipient: "https://registry.example/user/7f3a".into(),
        name: "A. Holder".into(),
        name_source: None,
        awarded: "2026-12-17T10:00:00Z".into(),
        expires: None,
    }
}

fn signed_by(doc: &Value, key: &SigningKey, method: &str, created: &str) -> Vec<u8> {
    let options = ProofOptions {
        created: created.into(),
        verification_method: method.into(),
    };
    sign(doc, &options, &Contexts::pinned(), key)
        .unwrap()
        .to_string()
        .into_bytes()
}

fn signed(doc: &Value) -> Vec<u8> {
    signed_by(
        doc,
        &issuer(),
        &REGISTRIES[0].key("k1"),
        "2026-12-17T10:00:01Z",
    )
}

fn list(n: u64, valid_from: &str) -> Vec<u8> {
    let doc = StatusList::new().credential(&REGISTRIES[0], n, valid_from, "2027-12-17T10:00:00Z");
    signed(&doc)
}

// 0128 §2; 25 §5.4 checks 1 and 2: a credential is served as the document of its own
// award's route, under either base, and by no other route.
#[test]
fn a_credential_is_served_only_by_its_own_route() {
    let contexts = Contexts::pinned();
    let check = check(&contexts);
    let stored = signed(&credential(&REGISTRIES[0], &award("Q7")).unwrap());
    let served = ServedCredential::check("Q7", stored.clone(), &check).unwrap();
    assert_eq!(served.bytes(), stored.as_slice());
    assert_eq!(served.document()["id"], format!("{BASE}/credential/Q7"));
    let short = signed(&credential(&REGISTRIES[1], &award("Q7")).unwrap());
    // The proof's key is named under the first base, the document under the second.
    ServedCredential::check("Q7", short, &check).unwrap();

    // Another award's credential is not this award's, though it is signed and valid.
    assert_eq!(
        ServedCredential::check("Q8", stored.clone(), &check),
        Err(Refused::Id(format!(
            "{BASE}/credential/Q8 or {SHORT}/credential/Q8"
        )))
    );
    // An `id` that merely ends like the route is not the route's.
    let mut elsewhere = credential(&REGISTRIES[0], &award("Q7")).unwrap();
    elsewhere["id"] = format!("https://evil.example/x{BASE}/credential/Q7").into();
    assert!(matches!(
        ServedCredential::check("Q7", signed(&elsewhere), &check),
        Err(Refused::Id(_))
    ));
    // A status list is no award's credential, and bytes that are no object are nothing.
    assert_eq!(
        ServedCredential::check("Q7", list(0, "2026-12-17T10:00:00Z"), &check),
        Err(Refused::Kind("OpenBadgeCredential"))
    );
    assert_eq!(
        ServedCredential::check("Q7", b"[]".to_vec(), &check),
        Err(Refused::NotAnObject)
    );
    assert_eq!(
        ServedCredential::check("WDQ7", stored, &check),
        Err(Refused::NotAnItem("WDQ7".into()))
    );
}

// 0128 §2; 25 §5.4 check 1: the proof is by an issuer's key of this registry, named by
// the key route's own IRI, in force when the proof says it was made.
#[test]
fn a_document_needs_a_proof_by_an_issuers_key() {
    let contexts = Contexts::pinned();
    let check = check(&contexts);
    let doc = credential(&REGISTRIES[0], &award("Q7")).unwrap();
    let refused = |stored: Vec<u8>| match ServedCredential::check("Q7", stored, &check) {
        Err(Refused::Proof(why)) => why,
        other => panic!("{other:?}"),
    };
    assert_eq!(refused(doc.to_string().into_bytes()), "it has no proof");
    // Another key's signature under the issuer's key's name.
    let thief = SigningKey::from_bytes(&[9; 32]);
    let forged = signed_by(
        &doc,
        &thief,
        &REGISTRIES[0].key("k1"),
        "2026-12-17T10:00:01Z",
    );
    assert_eq!(refused(forged), "the signature does not verify");
    // A key the registry does not hold, and a method that only ends like a key's route.
    let unknown = signed_by(
        &doc,
        &thief,
        &REGISTRIES[0].key("k2"),
        "2026-12-17T10:00:01Z",
    );
    assert_eq!(refused(unknown), "no signing key k2 is registered");
    let method = format!("https://evil.example/{}", REGISTRIES[0].key("k1"));
    let foreign = signed_by(&doc, &issuer(), &method, "2026-12-17T10:00:01Z");
    assert_eq!(refused(foreign), "its proof names no key of this registry");
    // Signed after the key stopped being in force.
    let late = signed_by(
        &doc,
        &issuer(),
        &REGISTRIES[0].key("k1"),
        "2026-12-17T10:00:55Z",
    );
    assert_eq!(refused(late), "key k1 was not in force when it was signed");
    // A document changed after it was signed.
    let mut changed: Value = serde_json::from_slice(&signed(&doc)).unwrap();
    changed["name"] = "Another achievement".into();
    assert_eq!(
        refused(changed.to_string().into_bytes()),
        "the signature does not verify"
    );
}

// 0128 §2; 25 §5.4 check 3: a credential's `credentialStatus` names the list and the
// position its award's ID gives, so one award's credential cannot point at another's bit.
#[test]
fn a_credential_names_its_own_status_entry() {
    let contexts = Contexts::pinned();
    let check = check(&contexts);
    let position = Refused::Status { list: 0, index: 7 };
    let own = credential(&REGISTRIES[0], &award("Q7")).unwrap();
    let other = credential(&REGISTRIES[0], &award("Q8")).unwrap();

    // Signed by the issuer, named by its route, and pointing at award Q8's bit.
    let mut swapped = own.clone();
    swapped["credentialStatus"] = other["credentialStatus"].clone();
    assert_eq!(
        ServedCredential::check("Q7", signed(&swapped), &check),
        Err(position.clone())
    );
    // No status entry at all, so that no revocation could reach it.
    let mut none = own.clone();
    none.as_object_mut().unwrap().remove("credentialStatus");
    assert_eq!(
        ServedCredential::check("Q7", signed(&none), &check),
        Err(position.clone())
    );
    // The right position in a list of another registry.
    let mut foreign = own.clone();
    foreign["credentialStatus"]["statusListCredential"] =
        "https://evil.example/credential/status/0".into();
    assert_eq!(
        ServedCredential::check("Q7", signed(&foreign), &check),
        Err(position)
    );
    // The award's own entry among several is enough.
    let mut several = own.clone();
    several["credentialStatus"] =
        serde_json::json!([other["credentialStatus"], own["credentialStatus"]]);
    ServedCredential::check("Q7", signed(&several), &check).unwrap();
    // A far award's list and index.
    let far = signed(&credential(&REGISTRIES[0], &award("Q131073")).unwrap());
    ServedCredential::check("Q131073", far, &check).unwrap();
}

// 0128 §2; 25 §5.4 check 4: a status list is served as list `n`'s own, and not where
// another stored version of it was signed later, so that a list from before a revocation,
// uploaded again, does not undo it.
#[test]
fn a_status_list_is_not_served_older_than_one_stored() {
    let contexts = Contexts::pinned();
    let check = check(&contexts);
    let first = list(0, "2026-12-17T10:00:01Z");
    let second = list(0, "2026-12-17T10:00:02Z");

    let served = ServedStatusList::check(0, second.clone(), [first.as_slice()], &check).unwrap();
    assert_eq!(served.bytes(), second.as_slice());
    assert_eq!(served.valid_from(), 2_000_000);
    // The older list uploaded again is the newest version, and is refused.
    assert_eq!(
        ServedStatusList::check(0, first.clone(), [second.as_slice()], &check),
        Err(Refused::RolledBack)
    );
    // A list signed at the same moment as the one before it is served.
    ServedStatusList::check(0, first.clone(), [first.as_slice()], &check).unwrap();

    // A later version that does not pass the checks counts for nothing: one signed by
    // another key, one of another list, and bytes that are no document.
    let thief = SigningKey::from_bytes(&[9; 32]);
    let doc = StatusList::new().credential(
        &REGISTRIES[0],
        0,
        "2026-12-17T10:00:09Z",
        "2027-12-17T10:00:00Z",
    );
    let forged = signed_by(
        &doc,
        &thief,
        &REGISTRIES[0].key("k1"),
        "2026-12-17T10:00:09Z",
    );
    let other_list = list(1, "2026-12-17T10:00:09Z");
    let others = [forged.as_slice(), other_list.as_slice(), b"{".as_slice()];
    ServedStatusList::check(0, first.clone(), others, &check).unwrap();

    // List 1 is not list 0, and an award's credential is no list.
    assert!(matches!(
        ServedStatusList::check(1, first.clone(), [], &check),
        Err(Refused::Id(_))
    ));
    let award = signed(&credential(&REGISTRIES[0], &award("Q7")).unwrap());
    assert_eq!(
        ServedStatusList::check(0, award, [], &check),
        Err(Refused::Kind("BitstringStatusListCredential"))
    );
    // A `validFrom` that is no time cannot be compared, so the list is not served.
    let undated = signed(&StatusList::new().credential(
        &REGISTRIES[0],
        0,
        "2026-12-17",
        "2027-12-17T10:00:00Z",
    ));
    assert_eq!(
        ServedStatusList::check(0, undated, [], &check),
        Err(Refused::ValidFrom)
    );
}

// 0128 §2: the caller reads the standing of the keys a document's proofs name.
#[test]
fn the_keys_a_documents_proofs_name_are_listed() {
    let doc = credential(&REGISTRIES[0], &award("Q7")).unwrap();
    assert_eq!(proof_key_ids(&signed(&doc), &REGISTRIES), ["k1"]);
    let method = format!("https://evil.example/{}", REGISTRIES[0].key("k1"));
    let foreign = signed_by(&doc, &issuer(), &method, "2026-12-17T10:00:01Z");
    assert!(proof_key_ids(&foreign, &REGISTRIES).is_empty());
    assert!(proof_key_ids(b"not json", &REGISTRIES).is_empty());
}
