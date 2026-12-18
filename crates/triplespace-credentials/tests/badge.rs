//! The Open Badges mapping and the status lists (25 §5.1), held to a second
//! implementation: pyld's canonical forms and Python's GZIP (`tests/fixtures/README.md`).

use ed25519_dalek::SigningKey;
use serde_json::Value;
use triplespace_credentials::{
    Achievement, Award, Contexts, LIST_SIZE, NotAnItem, Position, ProofOptions, Registry,
    StatusError, StatusList, achievement, canonical, credential, sign, verify,
};

fn fixture(name: &str) -> String {
    let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn json(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

const REGISTRY: Registry<'static> = Registry {
    base: "https://registry.example",
    name: "Example Registry",
};

fn award() -> Award {
    Award {
        item: "Q1234".into(),
        achievement: Achievement {
            item: "Q12".into(),
            name: "Certified Wikidata Editor".into(),
            description: "Passed the editing assessment.".into(),
            criteria: Some("https://registry.example/wiki/Criteria".into()),
        },
        recipient: "https://registry.example/user/7f3a".into(),
        name: "Zoë \"Zed\" O'Neil\n日本語".into(),
        name_source: Some("The name is as LinkedIn gives it.".into()),
        awarded: "2026-12-17T10:00:00Z".into(),
        expires: Some("2029-12-17T10:00:00Z".into()),
    }
}

// 0122 §10; 25 §5.1: an award's credential names the issuer profile, the holder by
// account IRI with the name the award shows, the achievement, the award's dates and its
// status entry; its canonical form is pyld's, so no term of it is dropped; and it signs.
#[test]
fn an_award_is_an_open_badge_credential() {
    let contexts = Contexts::pinned();
    let doc = credential(&REGISTRY, &award()).unwrap();
    assert_eq!(doc, json(&fixture("mapped-award.json")));
    assert_eq!(
        canonical(&doc, &contexts).unwrap(),
        fixture("mapped-award.nq")
    );

    let key = SigningKey::from_bytes(&[7; 32]);
    let options = ProofOptions {
        created: "2026-12-17T10:00:01Z".into(),
        verification_method: REGISTRY.key("k1"),
    };
    let signed = sign(&doc, &options, &contexts, &key).unwrap();
    let public = key.verifying_key();
    assert_eq!(
        verify(&signed, &contexts, |_| Some(public)).unwrap(),
        "https://registry.example/credential/key/k1"
    );
}

// 25 §5.1: an award that never lapses has no `validUntil`, one whose name needs no word
// has no description, and an achievement with no `criteria` statement still has the
// member Open Badges requires. An ID that is not a local item's has no status entry.
#[test]
fn what_an_award_lacks_is_left_out() {
    let mut plain = award();
    plain.expires = None;
    plain.name_source = None;
    plain.achievement.criteria = None;
    let doc = credential(&REGISTRY, &plain).unwrap();
    assert!(doc.get("validUntil").is_none() && doc.get("description").is_none());
    assert_eq!(
        doc["credentialSubject"]["achievement"]["criteria"],
        serde_json::json!({})
    );
    canonical(&doc, &Contexts::pinned()).unwrap();

    for id in ["WDQ42", "Q", "Q01", "P12", "Q1x", "q5"] {
        let mut foreign = award();
        foreign.item = id.into();
        assert_eq!(
            credential(&REGISTRY, &foreign),
            Err(NotAnItem(id.into())),
            "{id}"
        );
    }
}

// 25 §5.2: the achievement a registry serves is the node its credentials embed, with
// the contexts; its canonical form is pyld's.
#[test]
fn an_achievement_is_served_as_the_credential_embeds_it() {
    let award = award();
    let doc = achievement(
        &Registry {
            base: "https://registry.example/",
            ..REGISTRY
        },
        &award.achievement,
    );
    assert_eq!(doc, json(&fixture("mapped-achievement.json")));
    assert_eq!(
        canonical(&doc, &Contexts::pinned()).unwrap(),
        fixture("mapped-achievement.nq")
    );
    let embedded = &credential(&REGISTRY, &award).unwrap()["credentialSubject"]["achievement"];
    for (field, value) in embedded.as_object().unwrap() {
        assert_eq!(&doc[field], value, "{field}");
    }
}

// 25 §5.1: the award `Q{n}` is at list `n ÷ 131072`, index `n mod 131072`.
#[test]
fn an_awards_position_comes_from_its_id() {
    let at = |id| Position::of_award(id).map(|p| (p.list, p.index));
    assert_eq!(at("Q1"), Some((0, 1)));
    assert_eq!(at("Q131071"), Some((0, 131_071)));
    assert_eq!(at("Q131072"), Some((1, 0)));
    assert_eq!(at("Q1000000"), Some((7, 82_496)));
    assert_eq!(at("Q99999999999999999999999"), None);
    assert_eq!(
        Position::of(131_073).entry(&REGISTRY),
        serde_json::json!({
            "id": "https://registry.example/credential/status/1#1",
            "type": "BitstringStatusListEntry",
            "statusPurpose": "revocation",
            "statusListIndex": "1",
            "statusListCredential": "https://registry.example/credential/status/1",
        })
    );
}

// 0122 §10; 25 §5.1: a list has a bit set for every revoked award in it, the first bit
// being the highest of the first byte. Python's reading of what this crate writes, and
// this crate's reading of what Python wrote, agree (`fixtures/status-bits.json`).
#[test]
fn a_status_list_is_a_compressed_bitstring() {
    let reference = json(&fixture("status-bits.json"));
    let set: Vec<u64> = reference["set"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n.as_u64().unwrap())
        .collect();

    // What Python wrote, read here.
    let theirs = StatusList::decode(reference["encodedList"].as_str().unwrap()).unwrap();
    for index in 0..LIST_SIZE {
        assert_eq!(
            theirs.get(index),
            Some(set.contains(&u64::from(index))),
            "{index}"
        );
    }
    assert_eq!(theirs.get(LIST_SIZE), None);

    // The same list built here: awards of other lists are passed over, and the order
    // does not matter.
    let size = u64::from(LIST_SIZE);
    let mut awards: Vec<u64> = set.iter().map(|n| n + size).collect();
    awards.extend([5, 3 * size + 9]);
    let ours = StatusList::of_revoked(1, awards.iter().rev().copied());
    assert_eq!(ours, theirs);
    assert_eq!(ours, StatusList::of_revoked(1, awards));
    // What this crate writes, as Python read it back when the fixture was made.
    assert_eq!(ours.encode(), reference["ours"].as_str().unwrap());
    assert_eq!(StatusList::decode(&ours.encode()).unwrap(), ours);

    assert_eq!(StatusList::decode("zabc"), Err(StatusError::Multibase));
    assert_eq!(StatusList::decode("uAAAA"), Err(StatusError::Compression));
    assert_eq!(StatusList::decode("u-_=="), Err(StatusError::Multibase));
    assert_eq!(
        StatusList::decode(reference["short"].as_str().unwrap()),
        Err(StatusError::Short)
    );
    assert_eq!(
        StatusList::decode(reference["huge"].as_str().unwrap()),
        Err(StatusError::Compression)
    );
}

// 25 §5.1: a status list is a credential the issuer signs, naming the issuer profile;
// its canonical form is pyld's, and its bits are read back from it.
#[test]
fn a_status_list_is_a_signed_credential() {
    let contexts = Contexts::pinned();
    let bits = StatusList::of_revoked(0, [1234, 7]);
    let doc = bits.credential(&REGISTRY, 0, "2026-12-17T10:00:00Z", "2027-12-17T10:00:00Z");
    assert_eq!(doc, json(&fixture("mapped-status.json")));
    assert_eq!(
        canonical(&doc, &contexts).unwrap(),
        fixture("mapped-status.nq")
    );

    let key = SigningKey::from_bytes(&[7; 32]);
    let options = ProofOptions {
        created: "2026-12-17T10:00:01Z".into(),
        verification_method: REGISTRY.key("k1"),
    };
    let signed = sign(&doc, &options, &contexts, &key).unwrap();
    let public = key.verifying_key();
    verify(&signed, &contexts, |_| Some(public)).unwrap();
    let read = StatusList::of_credential(&signed).unwrap();
    let entry = Position::of_award("Q1234").unwrap();
    assert_eq!(read.get(entry.index), Some(true));
    assert_eq!(read.get(8), Some(false));
    assert_eq!(
        StatusList::of_credential(&serde_json::json!({})),
        Err(StatusError::NoList)
    );
}
