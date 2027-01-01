//! Where an external identifier links to (06 §1.2; 0003 A28): a property that plays
//! the role `formatter-url` gives another property a formatter URL, `https://viaf.org/viaf/$1`, and an
//! identifier is linked by putting it in the place of `$1`.

use scatter_wikibase_model::entity::Entity;
use scatter_wikibase_model::id::EntityId;
use scatter_wikibase_model::statement::{Rank, SnakKind};
use scatter_wikibase_model::value::DataValue;

/// Wikidata's property that holds a formatter URL.
pub const WIKIDATA: &str = "P1630";

/// Whether a formatter URL is one to link by: `http` or `https`, with a host, and nothing in
/// it that would end a link early. The identifier's place may be the host.
fn linkable(formatter: &str) -> bool {
    let rest = formatter.split_once("://").and_then(|(scheme, rest)| {
        (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
            .then_some(rest)
    });
    rest.is_some_and(|r| {
        !r.is_empty()
            && !r.starts_with(['/', '?', '#'])
            && !r.contains(|c: char| c.is_whitespace() || c.is_control() || "<>\"[]".contains(c))
    })
}

/// A property's formatter URL: the first value of best rank that is one, of its statements
/// with the first of `playing`, the properties that play `formatter-url`, that gives any.
#[must_use]
pub fn of<'e>(property: &'e Entity, playing: &[EntityId]) -> Option<&'e str> {
    playing.iter().find_map(|p| {
        let statements = property.statements.get(p)?;
        let best = if statements.iter().any(|s| s.rank == Rank::Preferred) {
            Rank::Preferred
        } else {
            Rank::Normal
        };
        statements
            .iter()
            .filter(|s| s.rank == best)
            .find_map(|s| match &s.mainsnak.kind {
                SnakKind::Value(DataValue::String(f)) if linkable(f) => Some(f.as_str()),
                _ => None,
            })
    })
}

/// Where an identifier links to by a formatter URL: percent-encoded as MediaWiki encodes
/// (`wfUrlencode`), which leaves `/` and `:` as they are, since an identifier may be a path.
#[must_use]
pub fn link(formatter: &str, identifier: &str) -> String {
    use std::fmt::Write as _;
    let mut encoded = String::with_capacity(identifier.len());
    for byte in identifier.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~;:@$!*(),/".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    formatter.replace("$1", &encoded)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn property(claims: &serde_json::Value) -> Entity {
        Entity::from_value(
            json!({"type": "property", "id": "P7", "datatype": "external-id",
            "claims": claims}),
        )
        .unwrap()
        .entity
    }

    fn says(p: &str, url: &str, rank: &str) -> serde_json::Value {
        json!({"type": "statement", "rank": rank, "mainsnak": {"snaktype": "value",
            "property": p, "datavalue": {"type": "string", "value": url}}})
    }

    // 0003 §7 (A28); 06 §1.2: the first value of best rank that is an http or https URL.
    #[test]
    fn the_best_url_is_the_formatter() {
        let roles = [
            EntityId::parse("P1").unwrap(),
            EntityId::parse("WDP1630").unwrap(),
        ];
        let p = property(&json!({"WDP1630": [
            says("WDP1630", "https://old.example/$1", "deprecated"),
            says("WDP1630", "https://a.example/$1", "normal"),
            says("WDP1630", "https://b.example/$1", "normal")]}));
        assert_eq!(of(&p, &roles), Some("https://a.example/$1"));
        assert_eq!(of(&p, &roles[..1]), None);
        let p = property(&json!({"WDP1630": [
            says("WDP1630", "https://a.example/$1", "normal"),
            says("WDP1630", "javascript:alert($1)", "preferred"),
            says("WDP1630", "https://b.example/$1", "preferred")],
            "P1": [says("P1", "not a URL", "normal")]}));
        assert_eq!(of(&p, &roles), Some("https://b.example/$1"));
        // The wiki's own property comes before the mirrored one.
        let p = property(
            &json!({"WDP1630": [says("WDP1630", "https://a.example/$1", "normal")],
            "P1": [says("P1", "http://$1.example", "normal")]}),
        );
        assert_eq!(of(&p, &roles), Some("http://$1.example"));
        for bad in [
            "",
            "$1",
            "https://",
            "https:///$1",
            "ftp://x/$1",
            "https://x/\"$1",
            "https://x/$1 y",
        ] {
            let p = property(&json!({"P1": [says("P1", bad, "normal")]}));
            assert_eq!(of(&p, &roles), None, "{bad}");
        }
    }

    // As Wikidata links `a b/c` (docs/samples/wikidata/values.json).
    #[test]
    fn an_identifier_is_encoded_as_mediawiki_does() {
        assert_eq!(
            link("https://v.example/$1", "a b/c"),
            "https://v.example/a%20b/c"
        );
        assert_eq!(
            link("https://v.example/?q=$1&r=$1", "é\"<&#?'+"),
            "https://v.example/?q=%C3%A9%22%3C%26%23%3F%27%2B&r=%C3%A9%22%3C%26%23%3F%27%2B"
        );
        assert_eq!(link("https://v.example/$1", "$1"), "https://v.example/$1");
    }
}
