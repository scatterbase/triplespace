//! The language codes a term or a monolingual text may be written in, as `action=paraminfo`
//! enumerates them (18 §2.3; 0012 A105), and the languages' English names, which
//! `wbformatvalue` shows (0012 A114): `docs/registry/languages.toml`, embedded at build time.

use std::collections::BTreeMap;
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
    /// Those only a monolingual text may have.
    text: Vec<String>,
    /// English names, by code.
    names: BTreeMap<String, String>,
}

static LANGUAGES: LazyLock<Languages> =
    LazyLock::new(|| toml::from_str(REGISTRY).expect("docs/registry/languages.toml parses"));

/// Every code, Wikibase's first. It says what a client may ask for; a term in a code that
/// is not here is kept and served all the same.
pub static TERM_LANGUAGES: LazyLock<Vec<String>> = LazyLock::new(|| {
    let Languages {
        wikibase, added, ..
    } = &*LANGUAGES;
    wikibase.iter().chain(added).cloned().collect()
});

/// The codes a monolingual text may have beside a term's.
pub static TEXT_LANGUAGES: LazyLock<&[String]> = LazyLock::new(|| &LANGUAGES.text);

/// A language's English name, where its code has one.
#[must_use]
pub fn language_name(code: &str) -> Option<&'static str> {
    LANGUAGES.names.get(code).map(String::as_str)
}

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
        assert_eq!(LANGUAGES.wikibase, theirs);
        let mut codes = TERM_LANGUAGES.clone();
        assert!(codes.iter().any(|c| c == "mul"));
        codes.sort();
        codes.dedup();
        assert_eq!(codes.len(), TERM_LANGUAGES.len(), "a code is listed twice");
    }

    // 0012 A114: every code listed has a name, and no other has.
    #[test]
    fn the_languages_have_names() {
        let listed = || TERM_LANGUAGES.iter().chain(TEXT_LANGUAGES.iter());
        let unnamed: Vec<&String> = listed().filter(|c| language_name(c).is_none()).collect();
        assert!(
            unnamed.is_empty(),
            "{unnamed:?}: run tools/language_names.py"
        );
        assert_eq!(LANGUAGES.names.len(), listed().count());
        assert_eq!(language_name("de"), Some("German"));
        assert_eq!(language_name("xx-nope"), None);
    }
}
