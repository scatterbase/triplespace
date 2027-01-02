//! Role bindings read (06 §1.3; 23 §2.2): which of a tenant's properties play a role, from
//! the tenant's `role` records in `view.registry`, and what a property that plays
//! `key-scheme` says of another property's values (04 §3.9).
//!
//! A `role` record is keyed `role:{name}` and holds `{"kind": "role", "name": …,
//! "properties": ["P17", …]}`.

use scatter_log_postgres::PgClient;
use scatter_wikibase_model::entity::Entity;
use scatter_wikibase_model::id::EntityId;
use scatter_wikibase_model::statement::{Rank, SnakKind};
use scatter_wikibase_model::value::DataValue;

/// The kind of a role record.
pub const KIND: &str = "role";

/// The role whose properties restrict the keys a property of a keyed data type takes
/// (04 §3.9; 0110 A7).
pub const KEY_SCHEME: &str = "key-scheme";

/// The role whose properties say, on another property, where its external identifiers link
/// to (06 §1.2; 0003 A28).
pub const FORMATTER_URL: &str = "formatter-url";

/// Whether `name` is shaped as a role name: lowercase ASCII letters, digits and single
/// hyphens, starting with a letter, at most 64 characters (`time-point`, `key-scheme`).
#[must_use]
pub fn is_role_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && !name.ends_with('-')
        && !name.contains("--")
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// The properties a record binds, in the order it names them, each once. Whether each is
/// a property the tenant holds is checked when the record is written.
#[must_use]
pub fn properties_of(record: &serde_json::Value) -> Vec<EntityId> {
    let mut out: Vec<EntityId> = Vec::new();
    let listed = record
        .get("properties")
        .and_then(serde_json::Value::as_array);
    for p in listed.into_iter().flatten() {
        if let Some(id) = p.as_str().and_then(|s| EntityId::parse(s).ok())
            && !out.contains(&id)
        {
            out.push(id);
        }
    }
    out
}

/// The properties a tenant binds to `role`; none where it has no record. One a redirect of
/// the tenant's retired is the one it stands for, which its statements are served under
/// (04 §4.10).
///
/// # Errors
///
/// If the store fails.
pub async fn bound<C: PgClient>(
    client: &C,
    tenant: &str,
    role: &str,
) -> Result<Vec<EntityId>, String> {
    let bound = crate::registry::entry(client, tenant, KIND, role)
        .await
        .map_err(|e| crate::common::describe(&e))?
        .map(|v| properties_of(&v))
        .unwrap_or_default();
    crate::identity::standing_for(client, tenant, bound).await
}

/// Every role a tenant binds, by name, with the properties of each in the order its
/// record names them (06 §1.4). A record that binds nothing is left out.
///
/// # Errors
///
/// If the store fails.
pub async fn all<C: PgClient>(
    client: &C,
    tenant: &str,
) -> Result<std::collections::BTreeMap<String, Vec<EntityId>>, String> {
    let rows = client
        .query(
            "SELECT code, config FROM view.registry WHERE tenant = $1 AND kind = $2",
            &[&tenant, &KIND],
        )
        .await
        .map_err(|e| crate::common::describe(&e))?;
    let mut out = std::collections::BTreeMap::new();
    for r in rows {
        let config: serde_json::Value = r.get(1);
        let bound = properties_of(&config);
        if !bound.is_empty() {
            let bound = crate::identity::standing_for(client, tenant, bound).await?;
            out.insert(r.get::<_, String>(0), bound);
        }
    }
    Ok(out)
}

/// The key schemes a property's own statements give it (04 §3.9): the string values of
/// its statements with a property bound to `key-scheme`, as written, each once. A
/// deprecated statement gives none: it records a scheme the property no longer takes.
#[must_use]
pub fn key_schemes_of(property: &Entity, scheme_properties: &[EntityId]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for p in scheme_properties {
        for statement in property.statements.get(p).into_iter().flatten() {
            if statement.rank == Rank::Deprecated {
                continue;
            }
            if let SnakKind::Value(DataValue::String(s)) = &statement.mainsnak.kind
                && !out.contains(s)
            {
                out.push(s.clone());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // 06 §1.3: a role's name, and the properties its record binds.
    #[test]
    fn names_and_records() {
        for good in ["key-scheme", "time-point", "doi", "x1"] {
            assert!(is_role_name(good), "{good}");
        }
        for bad in ["", "Key-scheme", "-x", "x-", "a--b", "a b", "1x"] {
            assert!(!is_role_name(bad), "{bad}");
        }
        let record = json!({"kind": "role", "name": "key-scheme", "properties": ["P17", "p17", "P3", 5, null]});
        let ids: Vec<String> = properties_of(&record)
            .iter()
            .map(|p| p.as_str().to_string())
            .collect();
        assert_eq!(ids, ["P17", "P3"]);
        assert!(properties_of(&json!({"kind": "role"})).is_empty());
    }

    // 04 §3.9: a property's schemes are its statements with a `key-scheme` property;
    // a deprecated one and a value that is not a string give none.
    #[test]
    fn a_property_s_key_schemes() {
        let statement_of = |property: &str, rank: &str, value: serde_json::Value| {
            json!({"mainsnak": {"snaktype": "value", "property": property, "datatype": "string",
                "datavalue": value}, "type": "statement", "rank": rank})
        };
        let statement = |rank: &str, value: serde_json::Value| statement_of("P17", rank, value);
        let string = |s: &str| json!({"value": s, "type": "string"});
        let property = Entity::from_value(json!({
            "type": "property", "id": "P20", "datatype": "wikibase-remote",
            "claims": {
                "P17": [
                    statement("normal", string("wikimedia:enwiki-p")),
                    statement("preferred", string("wikimedia:dewiki")),
                    statement("deprecated", string("wikimedia:frwiki")),
                    statement("normal", string("wikimedia:enwiki-p")),
                ],
                "P18": [statement_of("P18", "normal", string("unrelated"))],
            }
        }))
        .unwrap()
        .entity;
        let p17 = [EntityId::parse("P17").unwrap()];
        assert_eq!(
            key_schemes_of(&property, &p17),
            ["wikimedia:enwiki-p", "wikimedia:dewiki"]
        );
        assert!(key_schemes_of(&property, &[]).is_empty());
        assert!(key_schemes_of(&property, &[EntityId::parse("P99").unwrap()]).is_empty());
    }
}
