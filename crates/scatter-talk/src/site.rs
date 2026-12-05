//! What a wiki contributes to the conversion: its content language, its zone, and the names
//! a signature's user link may use. All of it comes from `meta=siteinfo` or a dump's
//! `<siteinfo>`; a wiki configures nothing else (0090 §5).

use crate::time::Zone;

/// The wiki-specific inputs of the splitter.
#[derive(Debug, Clone)]
pub struct Site {
    /// The content language, which selects the registry's month names.
    pub lang: String,
    /// How the wiki's signature timestamps map to UTC.
    pub zone: Zone,
    /// The names and aliases of the User namespace (2), as siteinfo reports them.
    pub user: Vec<String>,
    /// The names and aliases of the User talk namespace (3).
    pub user_talk: Vec<String>,
    /// The names and aliases of the Special namespace (-1).
    pub special: Vec<String>,
    /// The names and aliases of `Special:Contributions`.
    pub contributions: Vec<String>,
}

impl Site {
    /// English Wikipedia's names, signing in UTC: the default for tests and English wikis.
    pub fn english() -> Site {
        Site {
            lang: "en".into(),
            zone: Zone::utc(),
            user: vec!["User".into()],
            user_talk: vec!["User talk".into()],
            special: vec!["Special".into()],
            contributions: vec!["Contributions".into(), "Contribs".into()],
        }
    }
}

impl Site {
    /// The site a dump's `<siteinfo>` describes (0090 §5): its content language (the root
    /// element's `xml:lang`) and its names for the User (2), User talk (3) and Special
    /// (-1) namespaces, beside the canonical English ones, which every wiki resolves.
    ///
    /// A dump's `<siteinfo>` carries neither namespace aliases, special-page aliases nor
    /// the timezone, so those stay English's and UTC here.
    // not built yet (0090 §5): the timezone and the zone abbreviations, and the namespace
    // and special-page aliases, come only from `meta=siteinfo`, which no caller reads; the
    // tz database it needs is not a dependency.
    pub fn of_dump<'a>(
        lang: Option<&str>,
        namespaces: impl IntoIterator<Item = (i64, &'a str)>,
    ) -> Site {
        let mut site = Site::english();
        if let Some(lang) = lang.filter(|l| !l.is_empty()) {
            site.lang = lang.to_string();
        }
        for (key, name) in namespaces {
            let names = match key {
                2 => &mut site.user,
                3 => &mut site.user_talk,
                -1 => &mut site.special,
                _ => continue,
            };
            if !name.is_empty() && !names.iter().any(|n| same_name(n, name)) {
                names.push(name.to_string());
            }
        }
        site
    }
}

/// Namespace and page names compare case-insensitively, with underscores as spaces.
pub(crate) fn same_name(a: &str, b: &str) -> bool {
    let norm = |s: &str| -> String {
        s.split(|c: char| c == '_' || c.is_whitespace())
            .filter(|w| !w.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase()
    };
    norm(a) == norm(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 0090 §5: a dump's own namespace names join the canonical ones, and its language
    /// replaces English.
    #[test]
    fn a_dumps_siteinfo_names_the_site() {
        let site = Site::of_dump(
            Some("de"),
            [
                (2, "Benutzer"),
                (3, "Benutzer Diskussion"),
                (-1, "Spezial"),
                (0, ""),
                (2, "User"),
            ],
        );
        assert_eq!(site.lang, "de");
        assert_eq!(site.user, ["User", "Benutzer"]);
        assert_eq!(site.user_talk, ["User talk", "Benutzer Diskussion"]);
        assert_eq!(site.special, ["Special", "Spezial"]);
        let plain = Site::of_dump(None, []);
        assert_eq!(plain.lang, "en");
        assert_eq!(plain.user, ["User"]);
    }
}
