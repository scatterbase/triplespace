//! The language codes a term may be written in, as `action=paraminfo` enumerates them
//! (18 §2.3; 0012 A105): `docs/registry/languages.toml`, embedded at build time.

use std::sync::LazyLock;

/// The registry file.
const REGISTRY: &str = include_str!("../../../docs/registry/languages.toml");

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Languages {
    /// Wikibase's own, in its order.
    wikibase: Vec<String>,
    /// What Triplespace adds.
    added: Vec<String>,
}

fn parsed() -> Languages {
    toml::from_str(REGISTRY).expect("docs/registry/languages.toml parses")
}

/// Every code, Wikibase's first. It says what a client may ask for; a term in a code that
/// is not here is kept and served all the same.
pub static TERM_LANGUAGES: LazyLock<Vec<String>> = LazyLock::new(|| {
    let Languages { wikibase, added } = parsed();
    wikibase.into_iter().chain(added).collect()
});

#[cfg(test)]
mod tests {
    use super::*;

    // 0012 A105: the list is Wikibase's, as the reference install enumerates it, with what
    // Triplespace adds, and no code twice.
    #[test]
    fn the_list_is_wikibases_and_what_is_added() {
        let capture: serde_json::Value = serde_json::from_str(include_str!(
            "../../../docs/samples/wikibase-1.43/mw-1.43.9-wb-REL1_43.paraminfo.json"
        ))
        .unwrap();
        let theirs: Vec<String> = capture["wbgetentities"]["parameters"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == "languages")
            .and_then(|p| serde_json::from_value(p["type"].clone()).ok())
            .unwrap();
        assert_eq!(parsed().wikibase, theirs);
        let mut codes = TERM_LANGUAGES.clone();
        assert!(codes.iter().any(|c| c == "mul"));
        codes.sort();
        codes.dedup();
        assert_eq!(codes.len(), TERM_LANGUAGES.len(), "a code is listed twice");
    }
}
