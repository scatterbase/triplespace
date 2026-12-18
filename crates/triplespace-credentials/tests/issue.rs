//! Carrying out a credential request (0122 §8, §9; 25 §4.1, §4.3).

use serde_json::json;
use triplespace_credentials::Achievement;
use triplespace_credentials::issue::{
    Act, AwardFacts, Holder, Link, Malformed, NameSource, Outcome, Reason, Request, RequestRef,
    RevokeFacts, Standing, Step, award, revoke,
};

fn id() -> RequestRef {
    RequestRef {
        partition: "log".into(),
        offset: 41,
    }
}

fn award_request() -> Request {
    Request::read(
        id(),
        "2026-12-17T10:00:00Z",
        &json!({"act": "award", "achievement": "Q12", "award": "Q1234"}),
        &json!({"holder": "Jane Doe", "name": "Jane Q. Doe", "name_source": "linkedin", "expires": "2029-12-17T10:00:00Z"}),
    )
    .unwrap()
}

fn facts() -> AwardFacts {
    AwardFacts {
        entitled: true,
        required_link: Some("wikimedia-central".into()),
        holder: Some(Holder {
            account: "https://registry.example/user/7f3a".into(),
            vanished: false,
            links: vec![
                Link {
                    issuer: "wikimedia-central".into(),
                    display_name: None,
                },
                Link {
                    issuer: "linkedin".into(),
                    display_name: Some("Jane Q. Doe".into()),
                },
            ],
            own_name: Some("Dr Jane".into()),
        }),
        achievement: Some(Achievement {
            item: "Q12".into(),
            name: "Certified Wikidata Editor".into(),
            description: "Passed the editing assessment.".into(),
            criteria: None,
        }),
        outcome: None,
    }
}

// 0122 §8; 25 §4.1: `params` hold `act` and the achievement, `request` the rest; an
// award's `request` statement is `{partition}/{offset}`.
#[test]
fn a_request_is_read_from_its_event() {
    let request = award_request();
    assert_eq!(request.id.to_string(), "log/41");
    assert_eq!(
        request.act,
        Act::Award {
            achievement: "Q12".into(),
            award: "Q1234".into(),
            holder: "Jane Doe".into(),
            name: "Jane Q. Doe".into(),
            name_source: NameSource::Issuer("linkedin".into()),
            expires: Some("2029-12-17T10:00:00Z".into()),
        }
    );
    let own = Request::read(
        id(),
        "t",
        &json!({"act": "award", "achievement": "Q12", "award": "Q1234"}),
        &json!({"holder": "Jane Doe", "name": "Dr Jane", "name_source": "self"}),
    )
    .unwrap();
    assert!(matches!(
        own.act,
        Act::Award {
            name_source: NameSource::Holder,
            expires: None,
            ..
        }
    ));
    let revoked = Request::read(
        id(),
        "t",
        &json!({"act": "revoke"}),
        &json!({"award": "Q1234", "reason": "Issued in error"}),
    )
    .unwrap();
    assert_eq!(
        revoked.act,
        Act::Revoke {
            award: "Q1234".into(),
            reason: "Issued in error".into()
        }
    );

    let read = |params, request| Request::read(id(), "t", &params, &request);
    assert_eq!(
        read(json!({"act": "suspend"}), json!({})),
        Err(Malformed("act"))
    );
    assert_eq!(
        read(json!({"act": "award"}), json!({})),
        Err(Malformed("achievement"))
    );
    assert_eq!(
        read(json!({"act": "award", "achievement": "Q12"}), json!({})),
        Err(Malformed("award"))
    );
    assert_eq!(
        read(
            json!({"act": "award", "achievement": "Q12", "award": "Q1234"}),
            json!({"holder": "", "name": "x", "name_source": "self"})
        ),
        Err(Malformed("holder"))
    );
    assert_eq!(
        read(
            json!({"act": "award", "achievement": "Q12", "award": "Q1234"}),
            json!({"holder": "h", "name": "x", "name_source": "self", "expires": 5})
        ),
        Err(Malformed("expires"))
    );
    assert_eq!(
        read(json!({"act": "revoke"}), json!({"award": "Q1"})),
        Err(Malformed("reason"))
    );
}

// 0122 §9; 25 §4.3: an award carries only what the request says, `awarded` being the
// request's time, and its credential is built from it under the ID the request was given when filed (A17).
#[test]
fn a_sound_request_is_awarded_from_the_request_alone() {
    let request = award_request();
    let Step::Award(grant) = award(&request, &facts()) else {
        panic!("not awarded");
    };
    assert_eq!(grant.request.to_string(), "log/41");
    assert_eq!(grant.recipient, "https://registry.example/user/7f3a");
    assert_eq!(grant.name, "Jane Q. Doe");
    assert_eq!(grant.name_source, NameSource::Issuer("linkedin".into()));
    assert_eq!(grant.awarded, "2026-12-17T10:00:00Z");
    assert_eq!(grant.expires.as_deref(), Some("2029-12-17T10:00:00Z"));
    let built = grant.award(Some("The name is as LinkedIn gives it.".into()));
    assert_eq!(
        (built.item.as_str(), built.achievement.item.as_str()),
        ("Q1234", "Q12")
    );
    assert_eq!(built.awarded, request.at);
}

// 0122 §9; 25 §4.3: each check that fails refuses with its reason, in the chapter's order.
#[test]
fn each_failed_check_refuses_with_its_reason() {
    let request = award_request();
    let refused = |change: fn(&mut AwardFacts)| {
        let mut f = facts();
        change(&mut f);
        match award(&request, &f) {
            Step::Refuse(reason) => reason.code(),
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(refused(|f| f.entitled = false), "ts-not-entitled");
    assert_eq!(refused(|f| f.holder = None), "ts-credential-recipient");
    assert_eq!(
        refused(|f| f.holder.as_mut().unwrap().vanished = true),
        "ts-credential-recipient"
    );
    assert_eq!(
        refused(|f| f.holder.as_mut().unwrap().links.remove(0).issuer.clear()),
        "ts-credential-link-required"
    );
    assert_eq!(
        refused(|f| f.achievement = None),
        "ts-credential-achievement"
    );
    assert_eq!(
        refused(|f| f.holder.as_mut().unwrap().links[1].display_name = Some("Someone Else".into())),
        "ts-credential-name"
    );
    // Entitlement is judged before anything about the holder is said.
    assert_eq!(
        refused(|f| {
            f.entitled = false;
            f.holder = None;
        }),
        "ts-not-entitled"
    );

    // A registry that requires no link asks for none, and a name the holder provided is
    // matched against that name alone.
    let mut open = facts();
    open.required_link = None;
    open.holder.as_mut().unwrap().links.remove(0);
    assert!(matches!(award(&request, &open), Step::Award(_)));
    let own = Request::read(
        id(),
        "t",
        &json!({"act": "award", "achievement": "Q12", "award": "Q1234"}),
        &json!({"holder": "Jane Doe", "name": "Jane Q. Doe", "name_source": "self"}),
    )
    .unwrap();
    assert_eq!(award(&own, &facts()), Step::Refuse(Reason::Name));
}

// 0122 §9, A16; 25 §4.3: carrying out a request is idempotent. One that an award or a
// refusal already names is done, whatever has changed since; an award is written whole,
// so there is none to finish.
#[test]
fn a_request_already_answered_is_done() {
    let request = award_request();
    let with = |outcome| {
        let mut f = facts();
        f.outcome = Some(outcome);
        f.entitled = false;
        f.holder = None;
        award(&request, &f)
    };
    assert_eq!(with(Outcome::Refused), Step::Done);
    assert_eq!(
        with(Outcome::Awarded {
            award: "Q1234".into()
        }),
        Step::Done
    );
}

// 0122 §9; 25 §4.3: a revocation writes the request's time and reason, once.
#[test]
fn a_revocation_is_written_once() {
    let request = Request::read(
        id(),
        "2027-01-05T09:00:00Z",
        &json!({"act": "revoke"}),
        &json!({"award": "Q1234", "reason": "Issued in error"}),
    )
    .unwrap();
    let sound = RevokeFacts {
        entitled: true,
        award: Some(Standing::Stands),
        refused: false,
    };
    assert_eq!(
        revoke(&request, &sound),
        Step::Revoke {
            award: "Q1234".into(),
            at: "2027-01-05T09:00:00Z".into(),
            reason: "Issued in error".into()
        }
    );
    assert_eq!(
        revoke(
            &request,
            &RevokeFacts {
                award: Some(Standing::Revoked),
                ..sound
            }
        ),
        Step::Done
    );
    assert_eq!(
        revoke(
            &request,
            &RevokeFacts {
                refused: true,
                entitled: false,
                ..sound
            }
        ),
        Step::Done
    );
    assert_eq!(
        revoke(
            &request,
            &RevokeFacts {
                entitled: false,
                ..sound
            }
        ),
        Step::Refuse(Reason::NotEntitled)
    );
    let refused = revoke(
        &request,
        &RevokeFacts {
            award: None,
            ..sound
        },
    );
    assert_eq!(refused, Step::Refuse(Reason::Award));
    assert_eq!(Reason::Award.code(), "ts-credential-award");
    // Each function answers only its own kind of request.
    assert_eq!(award(&request, &facts()), Step::Done);
    assert_eq!(revoke(&award_request(), &sound), Step::Done);
}
