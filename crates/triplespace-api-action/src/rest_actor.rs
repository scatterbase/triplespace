//! An actor as the REST API writes one (09 §9.9; 0128 §1, A8): an object of its key and its
//! name, or `null` for an actor hidden from the reader. [`actor_json`] is the one function
//! from a [`ShownActor`] to that shape, for the routes of `triplespace-api-rest` and for
//! the modules here that answer one of them. A feed's row says more of who made a change
//! (16 §3.1): [`feed_actor_json`] writes that, and nothing outside this module writes an
//! actor of the REST API.

use std::collections::HashMap;

use scatter_log_postgres::PgClient;
use serde_json::{Value, json};
use triplespace_projections::acl_read::Viewer;
use triplespace_projections::shown::ShownActor;

use crate::auth::Caller;

/// An actor as the REST API writes one: its key and name, or `null` for an actor hidden
/// from the reader.
// implements 0128 §1 (A12)
#[must_use]
pub fn actor_json(actor: &ShownActor) -> Value {
    match actor.key() {
        Some(key) => json!({"key": key, "name": actor.name()}),
        None => Value::Null,
    }
}

/// The actor of a feed's row (16 §3.1): its key, name, kind and IRI, as far as it has them;
/// `{"hidden": true}` and nothing else for an actor hidden from the reader or withheld on
/// the record, which `withheld` says; and an empty object for a row with no actor, whose
/// attestation was erased. A feed tells the three apart, so its actor is not `null`.
#[must_use]
pub fn feed_actor_json(actor: Option<&ShownActor>, withheld: bool) -> Value {
    let mut a = serde_json::Map::new();
    if withheld || actor.is_some_and(ShownActor::is_hidden) {
        a.insert("hidden".into(), json!(true));
    } else if let Some(actor) = actor {
        // A hidden actor has none of these to give (09 §9.9).
        if let Some(k) = actor.key() {
            a.insert("key".into(), json!(k));
        }
        if let Some(n) = actor.name() {
            a.insert("name".into(), json!(n));
        }
        if let Some(k) = actor.kind() {
            a.insert("kind".into(), json!(k));
        }
        if let Some(i) = actor.iri() {
            a.insert("iri".into(), json!(i));
        }
    }
    Value::Object(a)
}

/// One of the caller's own accounts in the shape of [`actor_json`] (0128 A8): the caller
/// itself, a subsidiary it operates, or an account its own request has just made. These
/// are told to their holder as the session's identity is, which no viewer decides
/// (09 §9.9).
#[must_use]
pub fn own_actor_json(key: &str, name: Option<&str>) -> Value {
    json!({"key": key, "name": name})
}

/// The caller itself, as [`own_actor_json`] writes it: the account that has just made the
/// record a route answers with.
#[must_use]
pub fn caller_json(caller: &Caller) -> Value {
    match caller.identity.actor_key.as_deref() {
        Some(key) => own_actor_json(key, caller.identity.name.as_deref()),
        None => Value::Null,
    }
}

/// The actors some records name, as `caller` may see them on `tenant` now: what
/// [`named_json`] writes from. A record of the instance may name an account of another
/// tenant, which the viewer shows by its key alone, and not at all where a tenant of the
/// instance hides its name (09 §9.9; 0128 A9).
///
/// # Errors
///
/// The database's.
pub async fn shown_to<C: PgClient>(
    client: &C,
    tenant: &str,
    caller: &Caller,
    keys: impl IntoIterator<Item = String>,
) -> Result<HashMap<String, ShownActor>, String> {
    let mut keys: Vec<String> = keys.into_iter().collect();
    keys.sort();
    keys.dedup();
    let at = scatter_actors::Timestamp(crate::edit::now_micros());
    Viewer::for_actors(tenant, &caller.effective, at)
        .actors(client, &keys)
        .await
}

/// The actor a record names, as [`shown_to`] found its reader may see it: `null` for a
/// record that names none, as for an actor hidden from the reader.
#[must_use]
pub fn named_json<S: std::hash::BuildHasher>(
    shown: &HashMap<String, ShownActor, S>,
    key: Option<&str>,
) -> Value {
    key.and_then(|k| shown.get(k))
        .map_or(Value::Null, actor_json)
}

#[cfg(test)]
mod tests {
    use super::*;

    // 0128 §1; 09 §9.9: one shape, and nothing of a hidden actor.
    #[test]
    fn an_actor_is_an_object_of_its_key_and_name_or_null() {
        let alice = ShownActor::in_fixture("librarybase:7", Some("Alice"), None, None);
        assert_eq!(
            actor_json(&alice),
            json!({"key": "librarybase:7", "name": "Alice"})
        );
        // Another tenant's account has no name here.
        let elsewhere = ShownActor::in_fixture("other:1", None, None, None);
        assert_eq!(
            actor_json(&elsewhere),
            json!({"key": "other:1", "name": null})
        );
        assert_eq!(actor_json(&ShownActor::hidden()), Value::Null);
        let shown = HashMap::from([
            ("librarybase:7".to_string(), alice),
            ("librarybase:8".to_string(), ShownActor::hidden()),
        ]);
        assert_eq!(
            named_json(&shown, Some("librarybase:7"))["name"],
            json!("Alice")
        );
        assert_eq!(named_json(&shown, Some("librarybase:8")), Value::Null);
        assert_eq!(named_json(&shown, Some("librarybase:9")), Value::Null);
        assert_eq!(named_json(&shown, None), Value::Null);
    }

    // 0128 §1; 09 §9.9; 16 §3.1: a feed's actor says no more of a hidden actor than that
    // it is hidden, whichever way it is: by its account, or on the record.
    #[test]
    fn a_feed_tells_a_hidden_actor_from_none() {
        let alice = ShownActor::in_fixture("librarybase:7", Some("Alice"), None, None);
        assert_eq!(
            feed_actor_json(Some(&alice), false),
            json!({"key": "librarybase:7", "name": "Alice"})
        );
        let hidden = json!({"hidden": true});
        assert_eq!(feed_actor_json(Some(&alice), true), hidden);
        assert_eq!(feed_actor_json(Some(&ShownActor::hidden()), false), hidden);
        assert_eq!(feed_actor_json(None, false), json!({}));
    }
}
