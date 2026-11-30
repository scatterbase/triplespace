//! Remote keys (ADR 0110): a page or a revision on a site that a host runs, named by the
//! host, the site and the number the host gave it, and the host registry embedded from
//! `docs/registry/hosts.toml`.
//!
//! A remote key is `{host}:{site}-{p|r}{number}`: `wikimedia:enwiki-p12` is English
//! Wikipedia's page 12. A host's name never contains a colon, so the first colon ends it,
//! and a site name never contains a hyphen, so the first hyphen after it ends the site. The
//! key is checked by its form alone (0110 §1): no list of sites is read, so it is the same
//! on every instance. A host naming a site grammar or a site list this crate does not
//! implement is rejected at parse time, so a new host is a registry change and a new site
//! grammar is code, never a silent no-op.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::LazyLock;

use serde::Deserialize;

use crate::HOSTS_TOML;
use crate::notation::is_scheme_name;

/// The most characters a site name under the `dbname` grammar may have.
pub const MAX_DBNAME_CHARS: usize = 64;

/// The largest page or revision number: 2^63 − 1 (0110 §1).
pub const MAX_NUMBER: u64 = i64::MAX as u64;

/// Which site names a host admits, and how they are normalized (0110 §2). None admits `-`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SiteGrammar {
    /// 1 to [`MAX_DBNAME_CHARS`] ASCII letters, digits and underscores, starting with a
    /// letter; lowercased (`enwiki`, `zh_min_nanwiki`).
    Dbname,
}

impl SiteGrammar {
    fn parse(s: &str) -> Option<Self> {
        (s == "dbname").then_some(Self::Dbname)
    }

    /// The name used in the registry.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Dbname => "dbname",
        }
    }

    /// Normalizes a site name, or says why it is not one.
    pub fn normalize(self, site: &str) -> Result<String, String> {
        match self {
            Self::Dbname => {
                if site.is_empty() {
                    Err("the site name is empty".to_string())
                } else if site.len() > MAX_DBNAME_CHARS {
                    Err(format!(
                        "the site name is longer than {MAX_DBNAME_CHARS} characters"
                    ))
                } else if !site.starts_with(|c: char| c.is_ascii_alphabetic()) {
                    Err("the site name must start with a letter".to_string())
                } else if !site.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                    Err(
                        "the site name may hold only ASCII letters, digits and underscores"
                            .to_string(),
                    )
                } else {
                    Ok(site.to_ascii_lowercase())
                }
            }
        }
    }
}

/// Where a site's base URL comes from (0110 §4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SiteList {
    /// The default site aliases, by site ID (`docs/registry/sites.toml`; 0026 §2).
    SiteAliases,
}

impl SiteList {
    fn parse(s: &str) -> Option<Self> {
        (s == "site-aliases").then_some(Self::SiteAliases)
    }

    /// The name used in the registry.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::SiteAliases => "site-aliases",
        }
    }
}

/// What a remote key names: a page or a revision (0110 §1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    /// `p`: a page, which keeps its number when it is renamed.
    Page,
    /// `r`: a revision.
    Revision,
}

impl Kind {
    /// The letter in the key.
    #[must_use]
    pub fn letter(self) -> char {
        match self {
            Self::Page => 'p',
            Self::Revision => 'r',
        }
    }

    fn of(letter: char) -> Option<Self> {
        match letter.to_ascii_lowercase() {
            'p' => Some(Self::Page),
            'r' => Some(Self::Revision),
            _ => None,
        }
    }
}

/// One host (0110 §2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Host {
    /// The host's name (`wikimedia`); one table with keyed-type, resolver and scheme names.
    pub name: String,
    /// The host's name for people ("Wikimedia").
    pub label: String,
    /// Which site names are valid.
    pub site_grammar: SiteGrammar,
    /// Where a site's base URL comes from; without it the host's keys have no links.
    pub sites: Option<SiteList>,
    /// Template for a page's link, over `{base}` and `{n}`.
    pub page_url: Option<String>,
    /// Template for a revision's link, over `{base}` and `{n}`.
    pub revision_url: Option<String>,
    /// Template for a site's MediaWiki Action API, over `{base}` (0110 A11): where a
    /// page's title is read for display.
    pub api_url: Option<String>,
    /// A title alias for the host's keys (0110 A2): `Wikimedia:enwiki-p12`.
    pub alias: Option<String>,
    /// Retired hosts stay in the file so that the name is never reused.
    pub retired: bool,
}

impl Host {
    /// The Action API of a site whose base URL is `base`, where the host has a template
    /// (0110 A11).
    #[must_use]
    pub fn api(&self, base: &str) -> Option<String> {
        self.api_url
            .as_ref()
            .map(|t| t.replace("{base}", base.trim_end_matches('/')))
    }

    /// The link to a page or revision on a site whose base URL is `base`
    /// (`https://en.wikipedia.org`), where the host has a template for the kind (0110 §4).
    #[must_use]
    pub fn url(&self, kind: Kind, base: &str, number: u64) -> Option<String> {
        let template = match kind {
            Kind::Page => self.page_url.as_ref(),
            Kind::Revision => self.revision_url.as_ref(),
        }?;
        Some(
            template
                .replace("{base}", base.trim_end_matches('/'))
                .replace("{n}", &number.to_string()),
        )
    }
}

/// A parsed remote key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteKey<'r> {
    /// The host.
    pub host: &'r Host,
    /// The site's name, normalized (`enwiki`).
    pub site: String,
    /// A page or a revision.
    pub kind: Kind,
    /// The number the host gave it.
    pub number: u64,
}

impl RemoteKey<'_> {
    /// The link to the page or revision, given the site's base URL (0110 §4).
    #[must_use]
    pub fn url(&self, base: &str) -> Option<String> {
        self.host.url(self.kind, base, self.number)
    }
}

impl fmt::Display for RemoteKey<'_> {
    /// The canonical key, `wikimedia:enwiki-p12`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}:{}-{}{}",
            self.host.name,
            self.site,
            self.kind.letter(),
            self.number
        )
    }
}

/// A key scheme of the `remote` type (0110 A7): a host, optionally narrowed to one site,
/// and then to pages or to revisions. `wikimedia`, `wikimedia:enwiki`, `wikimedia:enwiki-p`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteScheme {
    /// The host's name.
    pub host: String,
    /// The site, where the scheme names one.
    pub site: Option<String>,
    /// The kind, where the scheme names one; only with a site.
    pub kind: Option<Kind>,
}

impl RemoteScheme {
    /// Whether a canonical key is in the scheme.
    #[must_use]
    pub fn admits(&self, key: &RemoteKey<'_>) -> bool {
        key.host.name == self.host
            && self.site.as_ref().is_none_or(|s| *s == key.site)
            && self.kind.is_none_or(|k| k == key.kind)
    }

    /// The text a key of the scheme begins with: what an editor that hides the scheme puts
    /// before the rest (`wikimedia:`, `wikimedia:enwiki-`, `wikimedia:enwiki-p`).
    #[must_use]
    pub fn prefix(&self) -> String {
        match (&self.site, self.kind) {
            (None, _) => format!("{}:", self.host),
            (Some(s), None) => format!("{}:{s}-", self.host),
            (Some(s), Some(k)) => format!("{}:{s}-{}", self.host, k.letter()),
        }
    }
}

impl fmt::Display for RemoteScheme {
    /// The canonical scheme, as a `key-scheme` statement holds it.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.host)?;
        if let Some(s) = &self.site {
            write!(f, ":{s}")?;
            if let Some(k) = self.kind {
                write!(f, "-{}", k.letter())?;
            }
        }
        Ok(())
    }
}

/// Why a string is not a remote key or a remote key scheme.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum RemoteError {
    /// No colon: a key needs a host.
    #[error("`{0}` names no host: a remote key is `host:site-p123` or `host:site-r123`")]
    NoHost(String),
    /// The host is not registered.
    #[error("`{0}` is not a registered host")]
    UnknownHost(String),
    /// No hyphen after the host: nothing ends the site's name.
    #[error("`{0}` has no `-` between the site and the number")]
    NoNumber(String),
    /// The site name breaks the host's site grammar.
    #[error("`{input}` is not a site of {host}: {reason}")]
    BadSite {
        /// The host.
        host: String,
        /// The site as given.
        input: String,
        /// The grammar's reason.
        reason: String,
    },
    /// The letter is neither `p` nor `r`.
    #[error("`{0}` must be `p` and a page number or `r` and a revision number")]
    BadKind(String),
    /// The number is not a decimal from 1 to 2^63 − 1 without leading zeros.
    #[error("`{0}` is not a number from 1 to 9223372036854775807 without leading zeros")]
    BadNumber(String),
    /// A scheme that narrows to a kind but carries a number, or is otherwise malformed.
    #[error(
        "`{0}` is not a remote key scheme: a host, `host:site`, `host:site-p` or `host:site-r`"
    )]
    BadScheme(String),
}

/// Why a host registry file was rejected.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum HostRegistryError {
    /// The TOML did not parse or had the wrong shape.
    #[error("hosts.toml: {0}")]
    Toml(String),
    /// The file's `version` is one this crate does not read.
    #[error("hosts.toml version {0} is not supported (this crate reads version 1)")]
    Version(u32),
    /// The name breaks the host-name grammar, which is the scheme-name grammar.
    #[error(
        "host name `{0}` must be lowercase ASCII letters, digits and single hyphens, start with a letter, and have at most 32 characters"
    )]
    BadName(String),
    /// Two hosts share a name, or an alias.
    #[error("two hosts share the {what} `{value}`")]
    Duplicate {
        /// `name` or `alias`.
        what: &'static str,
        /// The shared value.
        value: String,
    },
    /// The site grammar is not implemented in this crate.
    #[error("host `{name}`: site grammar `{grammar}` is not implemented in scatter-keyed")]
    UnknownGrammar {
        /// The host.
        name: String,
        /// The value.
        grammar: String,
    },
    /// The site list is not one this crate knows.
    #[error("host `{name}`: site list `{sites}` is not implemented in scatter-keyed")]
    UnknownSiteList {
        /// The host.
        name: String,
        /// The value.
        sites: String,
    },
    /// A URL template lacks `{base}`, or a page or revision template `{n}`.
    #[error(
        "host `{name}`: URL template `{template}` needs `{{base}}`, and `{{n}}` for a page or revision"
    )]
    BadTemplate {
        /// The host.
        name: String,
        /// The template.
        template: String,
    },
    /// The alias is empty, or holds a colon or surrounding whitespace.
    #[error("host `{name}`: alias `{alias}` must be a non-empty title prefix without a colon")]
    BadAlias {
        /// The host.
        name: String,
        /// The alias.
        alias: String,
    },
}

/// The parsed and validated host registry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostRegistry {
    version: u32,
    hosts: Vec<Host>,
    by_name: BTreeMap<String, usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRegistry {
    version: u32,
    #[serde(default, rename = "host")]
    hosts: Vec<RawHost>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawHost {
    name: String,
    label: Option<String>,
    site_grammar: String,
    sites: Option<String>,
    page_url: Option<String>,
    revision_url: Option<String>,
    api_url: Option<String>,
    alias: Option<String>,
    #[serde(default)]
    retired: bool,
    #[allow(dead_code)]
    defined_in: Option<String>,
}

impl HostRegistry {
    /// Parses and validates a registry in the format of `docs/registry/hosts.toml`.
    pub fn parse(text: &str) -> Result<Self, HostRegistryError> {
        let raw: RawRegistry =
            toml::from_str(text).map_err(|e| HostRegistryError::Toml(e.to_string()))?;
        if raw.version != 1 {
            return Err(HostRegistryError::Version(raw.version));
        }
        let mut hosts: Vec<Host> = Vec::with_capacity(raw.hosts.len());
        let mut by_name = BTreeMap::new();
        for h in raw.hosts {
            let name = h.name;
            if !is_scheme_name(&name) {
                return Err(HostRegistryError::BadName(name));
            }
            let Some(site_grammar) = SiteGrammar::parse(&h.site_grammar) else {
                return Err(HostRegistryError::UnknownGrammar {
                    name,
                    grammar: h.site_grammar,
                });
            };
            let sites = match h.sites {
                None => None,
                Some(s) => match SiteList::parse(&s) {
                    Some(l) => Some(l),
                    None => return Err(HostRegistryError::UnknownSiteList { name, sites: s }),
                },
            };
            for t in [&h.page_url, &h.revision_url].into_iter().flatten() {
                if !t.contains("{base}") || !t.contains("{n}") {
                    return Err(HostRegistryError::BadTemplate {
                        name,
                        template: t.clone(),
                    });
                }
            }
            if let Some(t) = &h.api_url
                && !t.contains("{base}")
            {
                return Err(HostRegistryError::BadTemplate {
                    name,
                    template: t.clone(),
                });
            }
            if let Some(a) = &h.alias {
                if a.is_empty() || a.contains(':') || a.trim() != a {
                    return Err(HostRegistryError::BadAlias {
                        name,
                        alias: a.clone(),
                    });
                }
                if hosts.iter().any(|o| {
                    o.alias
                        .as_deref()
                        .is_some_and(|b| b.eq_ignore_ascii_case(a))
                }) {
                    return Err(HostRegistryError::Duplicate {
                        what: "alias",
                        value: a.clone(),
                    });
                }
            }
            if by_name.insert(name.clone(), hosts.len()).is_some() {
                return Err(HostRegistryError::Duplicate {
                    what: "name",
                    value: name,
                });
            }
            hosts.push(Host {
                label: h.label.unwrap_or_else(|| name.clone()),
                name,
                site_grammar,
                sites,
                page_url: h.page_url,
                revision_url: h.revision_url,
                api_url: h.api_url,
                alias: h.alias,
                retired: h.retired,
            });
        }
        Ok(Self {
            version: raw.version,
            hosts,
            by_name,
        })
    }

    /// The embedded default registry, parsed once.
    ///
    /// # Panics
    ///
    /// Never in a build that passed its tests: the default file is validated by a test.
    #[must_use]
    pub fn default_registry() -> &'static Self {
        static DEFAULT: LazyLock<HostRegistry> = LazyLock::new(|| {
            HostRegistry::parse(HOSTS_TOML).expect("docs/registry/hosts.toml is valid")
        });
        &DEFAULT
    }

    /// The file format version.
    #[must_use]
    pub fn version(&self) -> u32 {
        self.version
    }

    /// Every host, in registry order.
    #[must_use]
    pub fn hosts(&self) -> &[Host] {
        &self.hosts
    }

    /// The host with this name, matched case-insensitively.
    #[must_use]
    pub fn by_name(&self, name: &str) -> Option<&Host> {
        self.by_name
            .get(&name.to_ascii_lowercase())
            .map(|&i| &self.hosts[i])
    }

    /// The host whose title alias this is, matched as a namespace name is: ASCII case and
    /// underscores for spaces ignored (0110 A2).
    #[must_use]
    pub fn by_alias(&self, alias: &str) -> Option<&Host> {
        let want = alias.trim().replace('_', " ");
        self.hosts.iter().find(|h| {
            h.alias
                .as_deref()
                .is_some_and(|a| a.eq_ignore_ascii_case(&want))
        })
    }

    /// Parses a key, `Wikimedia:ENWIKI-P12`, into its parts (0110 §1).
    ///
    /// ```
    /// use scatter_keyed::remote::{HostRegistry, Kind};
    /// let r = HostRegistry::default_registry();
    /// let k = r.parse_key("WIKIMEDIA:ENWIKI-P12").unwrap();
    /// assert_eq!(k.to_string(), "wikimedia:enwiki-p12");
    /// assert_eq!((k.site.as_str(), k.kind, k.number), ("enwiki", Kind::Page, 12));
    /// assert_eq!(k.url("https://en.wikipedia.org").unwrap(), "https://en.wikipedia.org/?curid=12");
    /// assert!(r.parse_key("wikimedia:enwiki-p012").is_err(), "no leading zeros");
    /// assert!(r.parse_key("wikimedia:en.wikipedia.org-p12").is_err(), "a site is named, not its domain");
    /// assert!(r.parse_key("nope:enwiki-p12").is_err(), "the host must be registered");
    /// ```
    pub fn parse_key(&self, key: &str) -> Result<RemoteKey<'_>, RemoteError> {
        let (host, rest) = key
            .split_once(':')
            .ok_or_else(|| RemoteError::NoHost(key.to_string()))?;
        let host = self
            .by_name(host)
            .ok_or_else(|| RemoteError::UnknownHost(host.to_string()))?;
        let (site, tail) = rest
            .split_once('-')
            .ok_or_else(|| RemoteError::NoNumber(key.to_string()))?;
        let site = site_of(host, site)?;
        let mut chars = tail.chars();
        let kind = chars
            .next()
            .and_then(Kind::of)
            .ok_or_else(|| RemoteError::BadKind(tail.to_string()))?;
        let digits = chars.as_str();
        let number = number_of(digits).ok_or_else(|| RemoteError::BadNumber(digits.to_string()))?;
        Ok(RemoteKey {
            host,
            site,
            kind,
            number,
        })
    }

    /// Normalizes a key to its canonical form: the host and the letter lowercased, the site
    /// by its grammar, and nothing else (0110 §1).
    pub fn normalize_key(&self, key: &str) -> Result<String, RemoteError> {
        self.parse_key(key).map(|k| k.to_string())
    }

    /// Parses a key scheme (0110 A7): `wikimedia`, `wikimedia:enwiki` or
    /// `wikimedia:enwiki-p`.
    ///
    /// ```
    /// use scatter_keyed::remote::HostRegistry;
    /// let r = HostRegistry::default_registry();
    /// let pages = r.parse_scheme("Wikimedia:ENWIKI-P").unwrap();
    /// assert_eq!(pages.to_string(), "wikimedia:enwiki-p");
    /// assert!(pages.admits(&r.parse_key("wikimedia:enwiki-p12").unwrap()));
    /// assert!(!pages.admits(&r.parse_key("wikimedia:enwiki-r12").unwrap()));
    /// assert!(!pages.admits(&r.parse_key("wikimedia:dewiki-p12").unwrap()));
    /// assert!(r.parse_scheme("wikimedia:enwiki-p12").is_err(), "a key is not a scheme");
    /// ```
    pub fn parse_scheme(&self, scheme: &str) -> Result<RemoteScheme, RemoteError> {
        let (host, rest) = match scheme.split_once(':') {
            Some((h, r)) => (h, Some(r)),
            None => (scheme, None),
        };
        let host = self
            .by_name(host)
            .ok_or_else(|| RemoteError::UnknownHost(host.to_string()))?;
        let Some(rest) = rest else {
            return Ok(RemoteScheme {
                host: host.name.clone(),
                site: None,
                kind: None,
            });
        };
        let (site, kind) = match rest.split_once('-') {
            None => (rest, None),
            Some((site, tail)) => {
                let mut chars = tail.chars();
                let kind = chars
                    .next()
                    .and_then(Kind::of)
                    .filter(|_| chars.as_str().is_empty())
                    .ok_or_else(|| RemoteError::BadScheme(scheme.to_string()))?;
                (site, Some(kind))
            }
        };
        Ok(RemoteScheme {
            host: host.name.clone(),
            site: Some(site_of(host, site)?),
            kind,
        })
    }
}

fn site_of(host: &Host, site: &str) -> Result<String, RemoteError> {
    host.site_grammar
        .normalize(site)
        .map_err(|reason| RemoteError::BadSite {
            host: host.name.clone(),
            input: site.to_string(),
            reason,
        })
}

/// A decimal number from 1 to [`MAX_NUMBER`] with no leading zeros, sign or space.
fn number_of(digits: &str) -> Option<u64> {
    if digits.is_empty() || digits.starts_with('0') || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u64>().ok().filter(|n| *n <= MAX_NUMBER)
}

/// Normalizes a key against the default host registry ([`HostRegistry::normalize_key`]).
pub fn normalize(key: &str) -> Result<String, RemoteError> {
    HostRegistry::default_registry().normalize_key(key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{KeyedRegistry, SchemeRegistry};
    use scatter_normalize::ResolverRegistry;

    fn reg() -> &'static HostRegistry {
        HostRegistry::default_registry()
    }

    /// 0110 §2: Wikimedia is the first host, with its grammar, site list, templates and alias.
    #[test]
    fn default_registry() {
        let r = reg();
        assert_eq!(r.version(), 1);
        let w = r.by_name("Wikimedia").unwrap();
        assert_eq!(w.name, "wikimedia");
        assert_eq!(w.label, "Wikimedia");
        assert_eq!(w.site_grammar, SiteGrammar::Dbname);
        assert_eq!(w.sites, Some(SiteList::SiteAliases));
        assert_eq!(w.alias.as_deref(), Some("Wikimedia"));
        // 0110 A11: where a site's titles are read.
        assert_eq!(
            w.api("https://en.wikipedia.org/").as_deref(),
            Some("https://en.wikipedia.org/w/api.php")
        );
        assert!(
            r.by_name("miraheze").is_none(),
            "a candidate, not registered"
        );
    }

    /// 0110 §1: the grammar and the normalizer, by the chapter's own examples.
    #[test]
    fn keys() {
        let r = reg();
        for (input, key) in [
            ("wikimedia:enwiki-p12", "wikimedia:enwiki-p12"),
            ("WIKIMEDIA:ENWIKI-P12", "wikimedia:enwiki-p12"),
            ("wikimedia:zh_min_nanwiki-r7", "wikimedia:zh_min_nanwiki-r7"),
            (
                "wikimedia:enwiki-r9223372036854775807",
                "wikimedia:enwiki-r9223372036854775807",
            ),
        ] {
            assert_eq!(r.normalize_key(input).as_deref(), Ok(key), "{input}");
            assert_eq!(
                r.normalize_key(key).as_deref(),
                Ok(key),
                "idempotent: {key}"
            );
        }
        for bad in [
            "enwiki-p12",
            "wikimedia",
            "wikimedia:",
            "wikimedia:enwiki",
            "wikimedia:enwiki-",
            "wikimedia:enwiki-p",
            "wikimedia:enwiki-p0",
            "wikimedia:enwiki-p012",
            "wikimedia:enwiki-p+1",
            "wikimedia:enwiki-p1 ",
            "wikimedia:enwiki-p9223372036854775808",
            "wikimedia:enwiki-q12",
            "wikimedia:enwiki-12",
            "wikimedia:en.wikipedia.org-p12",
            "wikimedia:1wiki-p12",
            "wikimedia:-p12",
            "wikimedia:en wiki-p12",
            "miraheze:metawiki-p12",
            " wikimedia:enwiki-p12",
        ] {
            assert!(r.normalize_key(bad).is_err(), "{bad}");
        }
    }

    /// 0110 §1: a site name never admits a hyphen, so the first hyphen ends it.
    #[test]
    fn the_first_hyphen_ends_the_site() {
        assert_eq!(
            reg().parse_key("wikimedia:be_x_oldwiki-p3").unwrap().site,
            "be_x_oldwiki"
        );
        assert!(reg().parse_key("wikimedia:be-taraskwiki-p3").is_err());
        assert!(SiteGrammar::Dbname.normalize("a-b").is_err());
        assert!(SiteGrammar::Dbname.normalize(&"a".repeat(64)).is_ok());
        assert!(SiteGrammar::Dbname.normalize(&"a".repeat(65)).is_err());
    }

    /// 0110 §4: a link is the host's template filled with the site's base and the number.
    #[test]
    fn links() {
        let r = reg();
        let page = r.parse_key("wikimedia:enwiki-p12").unwrap();
        let rev = r.parse_key("wikimedia:enwiki-r345").unwrap();
        assert_eq!(
            page.url("https://en.wikipedia.org/").as_deref(),
            Some("https://en.wikipedia.org/?curid=12")
        );
        assert_eq!(
            rev.url("https://en.wikipedia.org").as_deref(),
            Some("https://en.wikipedia.org/?oldid=345")
        );
        let bare =
            HostRegistry::parse("version = 1\n[[host]]\nname = \"x\"\nsite_grammar = \"dbname\"\n")
                .unwrap();
        assert_eq!(
            bare.parse_key("x:a-p1").unwrap().url("https://a.example"),
            None
        );
    }

    /// 0110 A7: a scheme is a host, optionally narrowed by site and then by kind.
    #[test]
    fn schemes() {
        let r = reg();
        let key = |k: &str| r.parse_key(k).unwrap();
        let host = r.parse_scheme("WIKIMEDIA").unwrap();
        let site = r.parse_scheme("wikimedia:EnWiki").unwrap();
        let revs = r.parse_scheme("wikimedia:enwiki-R").unwrap();
        assert_eq!(host.to_string(), "wikimedia");
        assert_eq!(site.to_string(), "wikimedia:enwiki");
        assert_eq!(revs.to_string(), "wikimedia:enwiki-r");
        assert_eq!(host.prefix(), "wikimedia:");
        assert_eq!(site.prefix(), "wikimedia:enwiki-");
        assert_eq!(revs.prefix(), "wikimedia:enwiki-r");
        assert!(host.admits(&key("wikimedia:dewiki-r1")));
        assert!(site.admits(&key("wikimedia:enwiki-r1")));
        assert!(site.admits(&key("wikimedia:enwiki-p1")));
        assert!(!site.admits(&key("wikimedia:enwikibooks-p1")));
        assert!(revs.admits(&key("wikimedia:enwiki-r1")));
        assert!(!revs.admits(&key("wikimedia:enwiki-p1")));
        for bad in [
            "",
            "nope",
            "wikimedia:",
            "wikimedia:enwiki-",
            "wikimedia:enwiki-q",
            "wikimedia:enwiki-p1",
            "wikimedia:-p",
            "wikimedia:en.wiki",
        ] {
            assert!(r.parse_scheme(bad).is_err(), "{bad}");
        }
    }

    /// 0110 A2: an alias is found as a namespace name is.
    #[test]
    fn aliases() {
        let r = reg();
        assert_eq!(r.by_alias("wikimedia").unwrap().name, "wikimedia");
        assert_eq!(r.by_alias("WIKIMEDIA").unwrap().name, "wikimedia");
        assert!(r.by_alias("Remote").is_none());
    }

    /// 0110 §2: host names join the one table of keyed-type, resolver and scheme names.
    #[test]
    fn host_names_share_one_table() {
        for h in reg().hosts() {
            assert!(KeyedRegistry::default_registry().by_name(&h.name).is_none());
            assert!(
                SchemeRegistry::default_registry()
                    .by_name(&h.name)
                    .is_none()
            );
            assert!(
                ResolverRegistry::default_registry()
                    .by_name(&h.name)
                    .is_none()
            );
        }
    }

    #[test]
    fn rejects_bad_registries() {
        let one = |body: &str| HostRegistry::parse(&format!("version = 1\n[[host]]\n{body}"));
        assert!(matches!(
            HostRegistry::parse("version = 2\n"),
            Err(HostRegistryError::Version(2))
        ));
        assert!(matches!(
            one("name = \"Bad\"\nsite_grammar = \"dbname\"\n"),
            Err(HostRegistryError::BadName(_))
        ));
        assert!(matches!(
            one("name = \"x\"\nsite_grammar = \"domain\"\n"),
            Err(HostRegistryError::UnknownGrammar { .. })
        ));
        assert!(matches!(
            one("name = \"x\"\nsite_grammar = \"dbname\"\nsites = \"matrix\"\n"),
            Err(HostRegistryError::UnknownSiteList { .. })
        ));
        assert!(matches!(
            one("name = \"x\"\nsite_grammar = \"dbname\"\npage_url = \"{base}/p\"\n"),
            Err(HostRegistryError::BadTemplate { .. })
        ));
        assert!(matches!(
            one("name = \"x\"\nsite_grammar = \"dbname\"\napi_url = \"https://x.example/api\"\n"),
            Err(HostRegistryError::BadTemplate { .. })
        ));
        assert!(matches!(
            one("name = \"x\"\nsite_grammar = \"dbname\"\nalias = \"A:b\"\n"),
            Err(HostRegistryError::BadAlias { .. })
        ));
        assert!(matches!(
            one(
                "name = \"x\"\nsite_grammar = \"dbname\"\n[[host]]\nname = \"x\"\nsite_grammar = \"dbname\"\n"
            ),
            Err(HostRegistryError::Duplicate { what: "name", .. })
        ));
        assert!(matches!(
            one("name = \"x\"\nsite_grammar = \"dbname\"\nunknown = 1\n"),
            Err(HostRegistryError::Toml(_))
        ));
    }
}
