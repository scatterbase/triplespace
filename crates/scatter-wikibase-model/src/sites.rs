//! Site aliases (0026 §2): the registry embedded from `docs/registry/sites.toml`, and the
//! mapping between `(site ID, title)` and a page URL.
//!
//! The site ID of a sitelink is its host. A site alias gives a host the MediaWiki site ID,
//! article path and language that Wikidata tooling expects, so that `enwiki` + `Douglas
//! Adams` and `https://en.wikipedia.org/wiki/Douglas_Adams` are one sitelink. There is no
//! site table: an alias exists only for compatibility, and a host without one is linked
//! by URL with the host as its site ID.
//!
//! A wiki adds aliases of its own ([`SiteRegistry::with_own`]). What is stored is never
//! under one: a link is stored under the embedded alias or the host
//! ([`SiteRegistry::stored`]) and put under the wiki's alias as it is read
//! ([`SiteRegistry::aliased`]), so a wiki's aliases can change and no link is lost.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use percent_encoding_shim::{decode_title, encode_title};
use scatter_normalize::{UrlError, ValueKey, normalize_url};
use serde::Deserialize;

use crate::SITES_TOML;
use crate::entity::Sitelink;

/// The host of a normalized URL, without its user or port, and its path, query and
/// fragment.
///
/// ```
/// use scatter_wikibase_model::sites::host_and_path;
/// assert_eq!(host_and_path("https://example.org:8443/a?b#c"), ("example.org", "/a?b#c"));
/// ```
#[must_use]
pub fn host_and_path(url: &str) -> (&str, &str) {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    (host.split(':').next().unwrap_or(host), path)
}

/// One site alias.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Site {
    /// The MediaWiki site ID (`enwiki`).
    pub id: String,
    /// The host, as a Domain key.
    pub host: String,
    /// The article path, with `$1` for the title (`/wiki/$1`).
    pub path: String,
    /// The content language.
    pub language: Option<String>,
    /// The MediaWiki site group, informational.
    pub group: Option<String>,
}

/// The longest site ID, as MediaWiki's `sites` table has it.
const MAX_ID: usize = 32;

/// Whether `s` has the form of a language tag: parts of letters and digits with hyphens
/// between them, the first of letters.
fn is_language(s: &str) -> bool {
    let part = |p: &str| (1..=8).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_alphanumeric());
    s.split('-').all(part)
        && s.split('-')
            .next()
            .is_some_and(|p| p.len() > 1 && p.bytes().all(|b| b.is_ascii_alphabetic()))
}

impl RawSite {
    /// The alias, where its host, its path and its case can be read, and whether its titles
    /// are case-sensitive.
    fn read(self) -> Result<(Site, bool), SiteRegistryError> {
        if !scatter_normalize::domain::is_key(&self.host) {
            let reason = scatter_normalize::domain::normalize(&self.host)
                .map_or_else(|e| e.to_string(), |k| format!("not canonical; `{k}` is"));
            return Err(SiteRegistryError::Host {
                id: self.id,
                host: self.host,
                reason,
            });
        }
        if !self.path.contains("$1") {
            return Err(SiteRegistryError::Path {
                id: self.id,
                path: self.path,
            });
        }
        // The Wiktionaries and the Lojban Wikipedia have case-sensitive titles; the site
        // matrix the file is made from does not say so.
        let case_sensitive = match self.case.as_deref() {
            None => self.group.as_deref() == Some("wiktionary") || self.id == "jbowiki",
            Some("first-letter") => false,
            Some("case-sensitive") => true,
            Some(case) => {
                return Err(SiteRegistryError::Entry(format!(
                    "site `{}`: case `{case}` is neither `first-letter` nor `case-sensitive`",
                    self.id
                )));
            }
        };
        let site = Site {
            id: self.id,
            host: self.host,
            path: self.path,
            language: self.language,
            group: self.group,
        };
        Ok((site, case_sensitive))
    }

    /// The alias as one of a wiki's own, which is asked more: an ID that is no host, a path
    /// that gives each title back from its URL, a language tag.
    fn read_own(self) -> Result<(Site, bool), SiteRegistryError> {
        let id = &self.id;
        let in_id = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
        if id.is_empty() || id.len() > MAX_ID || !id.bytes().all(in_id) {
            return Err(SiteRegistryError::Entry(format!(
                "`{id}` is not a site ID: letters, digits, `_` and `-`, at most {MAX_ID}"
            )));
        }
        if let Some(l) = self.language.as_deref().filter(|l| !is_language(l)) {
            return Err(SiteRegistryError::Entry(format!(
                "site `{id}`: `{l}` is not a language code"
            )));
        }
        let (site, case_sensitive) = self.read()?;
        // A title with what a path or a query has a use for.
        let title = "Aa b/C:d & é?";
        let gives_back = site.path.starts_with('/')
            && !site.path.contains('#')
            && site.path.matches("$1").count() == 1
            && normalize_url(&site.url_for_title(title), &["https"])
                .is_ok_and(|u| site.title_for_url(&u).as_deref() == Some(title));
        if !gives_back {
            return Err(SiteRegistryError::Entry(format!(
                "site `{}`: `{}` is not an article path, such as `/wiki/$1`",
                site.id, site.path
            )));
        }
        Ok((site, case_sensitive))
    }
}

impl Site {
    /// The URL of a title on this site: spaces to underscores, then MediaWiki's
    /// URL-encoding of titles, into the article path, under `https`.
    ///
    /// ```
    /// use scatter_wikibase_model::SiteRegistry;
    /// let en = SiteRegistry::default_registry().by_id("enwiki").unwrap();
    /// assert_eq!(en.url_for_title("Douglas Adams"), "https://en.wikipedia.org/wiki/Douglas_Adams");
    /// assert_eq!(en.url_for_title("Café (bar)"), "https://en.wikipedia.org/wiki/Caf%C3%A9_(bar)");
    /// ```
    #[must_use]
    pub fn url_for_title(&self, title: &str) -> String {
        format!(
            "https://{}{}",
            self.host,
            self.path.replace("$1", &encode_title(title))
        )
    }

    /// The title a URL on this site names, if the URL is under the article path.
    #[must_use]
    pub fn title_for_url(&self, url: &str) -> Option<String> {
        let (prefix, suffix) = self.path.split_once("$1")?;
        let rest = url
            .strip_prefix("https://")
            .or_else(|| url.strip_prefix("http://"))?
            .strip_prefix(self.host.as_str())?
            .strip_prefix(prefix)?;
        let rest = rest.strip_suffix(suffix).unwrap_or(rest);
        let rest = rest.split(['?', '#']).next()?;
        if rest.is_empty() {
            return None;
        }
        Some(decode_title(rest))
    }
}

/// The parsed site-alias registry, or a wiki's own aliases over one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiteRegistry {
    /// What a wiki's own aliases are over.
    base: Option<&'static SiteRegistry>,
    version: u32,
    sites: Vec<Site>,
    by_id: BTreeMap<String, usize>,
    by_host: BTreeMap<String, usize>,
    /// The IDs of the sites with case-sensitive titles.
    case_sensitive: BTreeSet<String>,
}

/// Why a registry file was rejected.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum SiteRegistryError {
    /// The TOML did not parse or had the wrong shape.
    #[error("sites.toml: {0}")]
    Toml(String),
    /// The file's `version` is one this crate does not read.
    #[error("sites.toml version {0} is not supported (this crate reads version 1)")]
    Version(u32),
    /// Two aliases share a site ID or a host.
    #[error("sites `{a}` and `{b}` share the {what} `{value}`")]
    Duplicate {
        /// The first site ID.
        a: String,
        /// The second site ID.
        b: String,
        /// `id` or `host`.
        what: &'static str,
        /// The shared value.
        value: String,
    },
    /// The host is not a Domain key.
    #[error("site `{id}`: host `{host}` is not a domain key: {reason}")]
    Host {
        /// The site ID.
        id: String,
        /// The host.
        host: String,
        /// Why.
        reason: String,
    },
    /// The article path has no `$1`.
    #[error("site `{id}`: path `{path}` has no `$1`")]
    Path {
        /// The site ID.
        id: String,
        /// The path.
        path: String,
    },
    /// Something else is wrong with an alias, or with a wiki's list of them.
    #[error("{0}")]
    Entry(String),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRegistry {
    version: u32,
    #[allow(dead_code)]
    generated_from: Option<String>,
    #[allow(dead_code)]
    generated_at: Option<String>,
    #[serde(default, rename = "site")]
    sites: Vec<RawSite>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSite {
    id: String,
    host: String,
    path: String,
    language: Option<String>,
    group: Option<String>,
    case: Option<String>,
}

/// A wiki's own alias, as its setting has it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawOwn {
    id: String,
    host: String,
    #[serde(default = "default_path")]
    path: String,
    language: Option<String>,
    case: Option<String>,
}

fn default_path() -> String {
    "/wiki/$1".to_string()
}

impl SiteRegistry {
    /// Parses and validates a registry in the format of `docs/registry/sites.toml`.
    pub fn parse(text: &str) -> Result<Self, SiteRegistryError> {
        let raw: RawRegistry =
            toml::from_str(text).map_err(|e| SiteRegistryError::Toml(e.to_string()))?;
        if raw.version != 1 {
            return Err(SiteRegistryError::Version(raw.version));
        }
        let mut registry = Self {
            base: None,
            version: raw.version,
            sites: Vec::with_capacity(raw.sites.len()),
            by_id: BTreeMap::new(),
            by_host: BTreeMap::new(),
            case_sensitive: BTreeSet::new(),
        };
        for s in raw.sites {
            registry.add(s.read()?)?;
        }
        Ok(registry)
    }

    /// Adds an alias, whose ID and host no other may have.
    fn add(&mut self, (site, case_sensitive): (Site, bool)) -> Result<(), SiteRegistryError> {
        for (what, value, held) in [
            ("id", &site.id, self.by_id(&site.id)),
            ("host", &site.host, self.by_host(&site.host)),
        ] {
            if let Some(held) = held {
                return Err(SiteRegistryError::Duplicate {
                    a: held.id.clone(),
                    b: site.id.clone(),
                    what,
                    value: value.clone(),
                });
            }
        }
        if case_sensitive {
            self.case_sensitive.insert(site.id.clone());
        }
        let i = self.sites.len();
        self.by_id.insert(site.id.clone(), i);
        self.by_host.insert(site.host.clone(), i);
        self.sites.push(site);
        Ok(())
    }

    /// A wiki's own aliases over this registry, from its `sitelinks.aliases` (0026 §2): a
    /// JSON list of `{id, host, path, language, case}`, where `path` is `/wiki/$1` unless it
    /// says otherwise. An entry that does not read, or that takes an ID or a host another
    /// alias has, is left out, and given back as what is wrong with it: a setting is
    /// refused for it, and a reader goes on without it.
    ///
    /// ```
    /// use scatter_wikibase_model::SiteRegistry;
    /// let own = serde_json::json!([{"id": "foowiki", "host": "foo.example", "language": "fr"}]);
    /// let (sites, wrong) = SiteRegistry::default_registry().with_own(&own);
    /// assert!(wrong.is_empty());
    /// assert_eq!(sites.by_id("foowiki").unwrap().url_for_title("A b"), "https://foo.example/wiki/A_b");
    /// assert!(sites.by_id("enwiki").is_some());
    /// ```
    #[must_use]
    pub fn with_own(&'static self, aliases: &serde_json::Value) -> (Self, Vec<SiteRegistryError>) {
        let mut registry = Self {
            base: Some(self),
            version: self.version,
            sites: Vec::new(),
            by_id: BTreeMap::new(),
            by_host: BTreeMap::new(),
            case_sensitive: BTreeSet::new(),
        };
        let mut wrong = Vec::new();
        let entries = match aliases {
            serde_json::Value::Null => &[][..],
            serde_json::Value::Array(a) => a,
            _ => {
                wrong.push(SiteRegistryError::Entry("it is not a list of sites".into()));
                &[]
            }
        };
        for entry in entries {
            let added = serde_json::from_value::<RawOwn>(entry.clone())
                .map_err(|e| SiteRegistryError::Entry(format!("{entry}: {e}")))
                .and_then(|raw| {
                    RawSite {
                        id: raw.id,
                        host: raw.host,
                        path: raw.path,
                        language: raw.language,
                        group: None,
                        case: raw.case,
                    }
                    .read_own()
                })
                .and_then(|site| registry.add(site));
            wrong.extend(added.err());
        }
        (registry, wrong)
    }

    /// The embedded default registry, parsed once.
    ///
    /// # Panics
    ///
    /// Never in a build that passed its tests: the default file is validated by a test.
    #[must_use]
    pub fn default_registry() -> &'static Self {
        static DEFAULT: LazyLock<SiteRegistry> = LazyLock::new(|| {
            SiteRegistry::parse(SITES_TOML).expect("docs/registry/sites.toml is valid")
        });
        &DEFAULT
    }

    /// The file format version.
    #[must_use]
    pub fn version(&self) -> u32 {
        self.version
    }

    /// Every alias, in registry order; of a wiki's own ([`Self::with_own`]), those alone.
    #[must_use]
    pub fn sites(&self) -> &[Site] {
        &self.sites
    }

    /// The alias with this MediaWiki site ID.
    #[must_use]
    pub fn by_id(&self, id: &str) -> Option<&Site> {
        self.by_id
            .get(id)
            .map(|&i| &self.sites[i])
            .or_else(|| self.base?.by_id(id))
    }

    /// The alias for this host.
    #[must_use]
    pub fn by_host(&self, host: &str) -> Option<&Site> {
        self.by_host
            .get(host)
            .map(|&i| &self.sites[i])
            .or_else(|| self.base?.by_host(host))
    }

    /// Whether the titles of the site with this ID keep the case of their first letter.
    #[must_use]
    pub fn case_sensitive(&self, id: &str) -> bool {
        self.case_sensitive.contains(id) || self.base.is_some_and(|b| b.case_sensitive(id))
    }

    /// The URL a sitelink names, before normalization: the URL the source wrote, or, for
    /// an aliased site ID, the title on that site. `None` when the source gave no URL and
    /// the site ID has no alias, which is the case 0026 §4 leaves to the provider's own
    /// site table.
    #[must_use]
    pub fn sitelink_url(&self, link: &Sitelink) -> Option<String> {
        if let Some(url) = &link.url {
            return Some(url.clone());
        }
        if let Some(site) = self.by_id(&link.site) {
            return Some(site.url_for_title(&link.title));
        }
        // Keyed by host with the title as path, query and fragment (0026 §2).
        if scatter_normalize::domain::is_key(&link.site) && link.title.starts_with('/') {
            return Some(format!("https://{}{}", link.site, link.title));
        }
        None
    }

    /// The normalized URL that is a sitelink's identity (0026 §1, §2), as the key of the
    /// `url` data type, whatever its scheme: which schemes a tenant allows is asked where
    /// a link is written. `None` where the link names no URL ([`Self::sitelink_url`]), or
    /// one that does not normalize.
    #[must_use]
    pub fn sitelink_key(&self, link: &Sitelink) -> Option<ValueKey> {
        let url = self.sitelink_url(link)?;
        let scheme = url.split(':').next()?.to_string();
        ValueKey::url(&url, &[&scheme]).ok()
    }

    /// The host of a site as a link or a request names it: an alias's host, or the host
    /// itself in A-label form. `None` for a site ID without an alias.
    #[must_use]
    pub fn site_host(&self, site: &str) -> Option<String> {
        if let Some(s) = self.by_id(site) {
            return Some(s.host.clone());
        }
        // A host here has a dot: `foowiki` is a site ID nobody registered, not a host.
        scatter_normalize::domain::normalize(site)
            .ok()
            .filter(|h| h.contains('.'))
    }

    /// A URL as the sitelink that names it, in the form 0026 §2 writes one: under the
    /// host's alias with the title in MediaWiki form where the host has one, else under
    /// the host with the URL's path, query and fragment as the title. The `url` is given
    /// only where the two do not give it back (another scheme than `https`, a port, a
    /// page of an aliased site outside its article path). No badges.
    ///
    /// ```
    /// use scatter_wikibase_model::SiteRegistry;
    /// let r = SiteRegistry::default_registry();
    /// let l = r.sitelink_at("https://en.wikipedia.org/wiki/Douglas_Adams", &["https"]).unwrap();
    /// assert_eq!((l.site.as_str(), l.title.as_str(), l.url), ("enwiki", "Douglas Adams", None));
    /// let l = r.sitelink_at("https://museum.example/object/7?v=2", &["https"]).unwrap();
    /// assert_eq!((l.site.as_str(), l.title.as_str(), l.url), ("museum.example", "/object/7?v=2", None));
    /// ```
    ///
    /// # Errors
    ///
    /// What [`normalize_url`] refuses: a URL that does not parse, a scheme not among
    /// `schemes`, a host that is no domain name.
    pub fn sitelink_at(&self, url: &str, schemes: &[&str]) -> Result<Sitelink, UrlError> {
        let url = normalize_url(url, schemes)?;
        let (host, path) = host_and_path(&url);
        let alias = self.by_host(host);
        let link = |site: &str, title: String| Sitelink {
            site: site.to_string(),
            title,
            badges: Vec::new(),
            url: None,
        };
        let names = |l: &Sitelink| {
            self.sitelink_url(l)
                .and_then(|u| normalize_url(&u, schemes).ok())
                .is_some_and(|u| u == url)
        };
        if let Some(site) = alias
            && let Some(title) = site.title_for_url(&url)
        {
            let l = link(&site.id, title);
            if names(&l) {
                return Ok(l);
            }
        }
        let mut l = link(alias.map_or(host, |s| s.id.as_str()), path.to_string());
        if !names(&l) {
            l.url = Some(url);
        }
        Ok(l)
    }

    /// A link as it is stored: one under a wiki's own alias under its host, and any other
    /// as it is.
    ///
    /// ```
    /// use scatter_wikibase_model::{SiteRegistry, entity::Sitelink};
    /// let own = serde_json::json!([{"id": "foowiki", "host": "foo.example"}]);
    /// let (sites, _) = SiteRegistry::default_registry().with_own(&own);
    /// let link = sites.sitelink_at("https://foo.example/wiki/A_b", &["https"]).unwrap();
    /// assert_eq!((link.site.as_str(), link.title.as_str()), ("foowiki", "A b"));
    /// let stored = sites.stored(link.clone());
    /// assert_eq!((stored.site.as_str(), stored.title.as_str()), ("foo.example", "/wiki/A_b"));
    /// assert_eq!(sites.aliased(&stored).unwrap().title, link.title);
    /// ```
    #[must_use]
    pub fn stored(&self, link: Sitelink) -> Sitelink {
        let Some(base) = self.base.filter(|_| self.by_id.contains_key(&link.site)) else {
            return link;
        };
        let Some(url) = self.sitelink_url(&link) else {
            return link;
        };
        let scheme = url.split(':').next().unwrap_or_default();
        match base.sitelink_at(&url, &[scheme]) {
            Ok(under) => Sitelink {
                badges: link.badges,
                ..under
            },
            Err(_) => link,
        }
    }

    /// A stored link as a reader is given it, where that is another form: one whose host has
    /// an alias under the alias, with the title as the site has it. Its `url` is the link's
    /// own, always there, so that who knows none of the aliases has the page. `None` for a
    /// link that stays as it is.
    #[must_use]
    pub fn aliased(&self, link: &Sitelink) -> Option<Sitelink> {
        let url = self.sitelink_url(link)?;
        if self.by_id(&link.site).is_some() {
            let bare = self.by_id.contains_key(&link.site) && link.url.is_none();
            return bare.then(|| Sitelink {
                url: Some(url),
                ..link.clone()
            });
        }
        let scheme = url.split(':').next()?;
        let under = self.sitelink_at(&url, &[scheme]).ok()?;
        self.by_id(&under.site)?;
        Some(Sitelink {
            badges: link.badges.clone(),
            url: Some(url),
            ..under
        })
    }
}

/// MediaWiki's title ↔ URL encoding, kept local to this module.
mod percent_encoding_shim {
    use std::fmt::Write as _;

    /// Spaces become underscores, then everything outside MediaWiki's unencoded set
    /// (`wfUrlencode`: unreserved characters plus `;:@$!*(),/`) is percent-encoded.
    pub fn encode_title(title: &str) -> String {
        let mut out = String::with_capacity(title.len());
        for b in title.replace(' ', "_").bytes() {
            if b.is_ascii_alphanumeric() || b";:@$!*(),/-_.~".contains(&b) {
                out.push(b as char);
            } else {
                let _ = write!(out, "%{b:02X}");
            }
        }
        out
    }

    /// The reverse: percent-decode, then underscores become spaces.
    pub fn decode_title(path: &str) -> String {
        let bytes: Vec<u8> = percent_decode(path.as_bytes());
        String::from_utf8_lossy(&bytes).replace('_', " ")
    }

    fn percent_decode(b: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(b.len());
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'%'
                && let (Some(h), Some(l)) = (
                    b.get(i + 1).copied().and_then(hex),
                    b.get(i + 2).copied().and_then(hex),
                )
            {
                out.push(h << 4 | l);
                i += 3;
            } else {
                out.push(b[i]);
                i += 1;
            }
        }
        out
    }

    fn hex(b: u8) -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_registry() {
        let r = SiteRegistry::default_registry();
        assert_eq!(r.version(), 1);
        let en = r.by_id("enwiki").unwrap();
        assert_eq!(en.host, "en.wikipedia.org");
        assert!(std::ptr::eq(r.by_host("en.wikipedia.org").unwrap(), en));
        assert!(r.by_id("nosuchwiki").is_none());
    }

    /// 0026 §2 (A21): a wiki's own alias is one beside the embedded ones, which it cannot
    /// take the ID or the host of; what does not read is left out and said.
    #[test]
    fn a_wikis_own_aliases() {
        let base = SiteRegistry::default_registry();
        let (r, wrong) = base.with_own(&serde_json::json!([
            {"id": "foowiki", "host": "foo.example", "path": "/w/index.php?title=$1", "case": "case-sensitive"},
            {"id": "enwiki", "host": "bar.example"},
            {"id": "my_en", "host": "en.wikipedia.org"},
            {"id": "foo2", "host": "foo.example"},
            {"id": "a.b", "host": "b.example"},
            {"id": "c", "host": "https://c.example"},
            {"id": "d", "host": "d.example", "path": "/wiki/"},
            {"id": "e", "host": "e.example", "path": "wiki/$1"},
            {"id": "f", "host": "f.example", "path": "/wiki#$1"},
            {"id": "g", "host": "g.example", "language": "not a code"},
            {"id": "h", "host": "h.example", "case": "upper"},
            {"id": "i"},
            {"id": "j", "host": "j.example", "group": "wikipedia"}
        ]));
        assert_eq!(wrong.len(), 12, "{wrong:?}");
        assert_eq!(r.sites().len(), 1);
        let foo = r.by_id("foowiki").unwrap();
        assert!(r.case_sensitive("foowiki") && !r.case_sensitive("enwiki"));
        assert!(r.case_sensitive("enwiktionary") && !base.case_sensitive("foowiki"));
        assert_eq!(r.by_id("enwiki"), base.by_id("enwiki"));
        assert_eq!(r.by_host("foo.example"), Some(foo));
        assert_eq!(base.with_own(&serde_json::json!({"id": "x"})).1.len(), 1);
        assert!(base.with_own(&serde_json::Value::Null).1.is_empty());
    }

    /// 0026 §2 (A21): a link is stored by its host and read by the alias, whichever of the
    /// two it was written by, and a page outside the article path keeps its URL.
    #[test]
    fn a_link_is_stored_by_host_and_read_by_alias() {
        let base = SiteRegistry::default_registry();
        let (r, _) = base.with_own(&serde_json::json!([
            {"id": "foowiki", "host": "foo.example", "language": "fr"}
        ]));
        for (url, title) in [
            ("https://foo.example/wiki/Caf%C3%A9_(bar)", "Café (bar)"),
            (
                "https://foo.example/index.php?curid=3",
                "/index.php?curid=3",
            ),
            ("http://foo.example/wiki/A", "/wiki/A"),
        ] {
            let schemes = &["https", "http"];
            let stored = base.sitelink_at(url, schemes).unwrap();
            assert_eq!(stored.site, "foo.example");
            let read = r.aliased(&stored).unwrap();
            assert_eq!(
                (read.site.as_str(), read.title.as_str()),
                ("foowiki", title)
            );
            assert_eq!(read.url.as_deref(), Some(url));
            assert_eq!(r.stored(read.clone()), stored);
            assert_eq!(r.sitelink_key(&read), base.sitelink_key(&stored));
            assert_eq!(r.aliased(&read), None);
        }
        // What an upstream calls the site gives way to the alias; a link to no aliased host,
        // or under an embedded alias, stays.
        let link = |site: &str, url: Option<&str>| Sitelink {
            site: site.into(),
            title: "X".into(),
            badges: Vec::new(),
            url: url.map(Into::into),
        };
        let theirs = link("foo_fr", Some("https://foo.example/wiki/X"));
        assert_eq!(r.aliased(&theirs).unwrap().site, "foowiki");
        for l in [
            link("foo_fr", None),
            link("other", Some("https://other.example/wiki/X")),
            link("enwiki", None),
        ] {
            assert_eq!(r.aliased(&l), None);
            assert_eq!(r.stored(l.clone()), l);
        }
    }

    /// 0026 §1, §2: one link however it is written, and a `url` only where the site and
    /// title do not give it back.
    #[test]
    fn a_url_is_the_link_that_names_it() {
        let r = SiteRegistry::default_registry();
        let at = |u: &str| r.sitelink_at(u, &["https", "http"]).unwrap();
        let key = |l: &Sitelink| r.sitelink_key(l).unwrap();
        let en = at("HTTPS://EN.Wikipedia.org:443/wiki/Caf%c3%a9");
        assert_eq!((en.site.as_str(), en.title.as_str()), ("enwiki", "Café"));
        assert_eq!(en.url, None);
        // An aliased host's page outside its article path keeps its URL.
        let old = at("https://en.wikipedia.org/w/index.php?oldid=3");
        assert_eq!(old.site, "enwiki");
        assert_eq!(
            old.url.as_deref(),
            Some("https://en.wikipedia.org/w/index.php?oldid=3")
        );
        assert_ne!(key(&old), key(&en));
        // So does a URL whose query the title would lose, and another scheme or port.
        for u in [
            "https://en.wikipedia.org/wiki/Caf%C3%A9?action=raw",
            "http://museum.example/7",
            "https://museum.example:8443/7",
        ] {
            let l = at(u);
            assert_eq!(l.url.as_deref(), Some(u));
            assert_eq!(key(&l), ValueKey::url(u, &["https", "http"]).unwrap());
        }
        let m = at("http://museum.example/7");
        assert_eq!(
            (m.site.as_str(), m.title.as_str()),
            ("museum.example", "/7")
        );
        assert!(matches!(
            r.sitelink_at("ftp://museum.example/7", &["https"]),
            Err(UrlError::Scheme(_))
        ));
        // A site is an alias or a host; an ID nobody registered is neither.
        assert_eq!(r.site_host("enwiki").as_deref(), Some("en.wikipedia.org"));
        assert_eq!(
            r.site_host("Museum.Example").as_deref(),
            Some("museum.example")
        );
        assert_eq!(r.site_host("nosuchwiki"), None);
    }

    #[test]
    fn titles_and_urls() {
        let en = SiteRegistry::default_registry().by_id("enwiki").unwrap();
        assert_eq!(
            en.url_for_title("Douglas Adams"),
            "https://en.wikipedia.org/wiki/Douglas_Adams"
        );
        assert_eq!(
            en.title_for_url("https://en.wikipedia.org/wiki/Douglas_Adams"),
            Some("Douglas Adams".into())
        );
        assert_eq!(
            en.title_for_url("https://en.wikipedia.org/wiki/Caf%C3%A9_(bar)#History"),
            Some("Café (bar)".into())
        );
        assert_eq!(en.title_for_url("https://de.wikipedia.org/wiki/X"), None);
        assert_eq!(
            en.title_for_url("https://en.wikipedia.org/w/index.php?title=X"),
            None
        );
        assert_eq!(
            en.url_for_title("100% sure?"),
            "https://en.wikipedia.org/wiki/100%25_sure%3F"
        );
    }

    #[test]
    fn sitelink_urls() {
        let r = SiteRegistry::default_registry();
        let mk = |site: &str, title: &str, url: Option<&str>| Sitelink {
            site: site.into(),
            title: title.into(),
            badges: vec![],
            url: url.map(String::from),
        };
        assert_eq!(
            r.sitelink_url(&mk("enwiki", "Douglas Adams", None))
                .as_deref(),
            Some("https://en.wikipedia.org/wiki/Douglas_Adams")
        );
        assert_eq!(
            r.sitelink_url(&mk(
                "testwiki",
                "Douglas Adams",
                Some("http://127.0.0.1:8080/index.php/Douglas_Adams")
            ))
            .as_deref(),
            Some("http://127.0.0.1:8080/index.php/Douglas_Adams"),
            "a given URL wins"
        );
        assert_eq!(
            r.sitelink_url(&mk("collections.example.museum", "/objects/1?v=2", None))
                .as_deref(),
            Some("https://collections.example.museum/objects/1?v=2")
        );
        assert_eq!(
            r.sitelink_url(&mk("nosuchwiki", "Douglas Adams", None)),
            None
        );
    }

    #[test]
    fn rejects_bad_registries() {
        let one = |host: &str, path: &str| {
            format!("version = 1\n[[site]]\nid = \"xwiki\"\nhost = \"{host}\"\npath = \"{path}\"\n")
        };
        assert!(SiteRegistry::parse(&one("x.example.org", "/wiki/$1")).is_ok());
        assert!(matches!(
            SiteRegistry::parse(&one("X.Example.org", "/wiki/$1")),
            Err(SiteRegistryError::Host { .. })
        ));
        assert!(matches!(
            SiteRegistry::parse(&one("x.example.org", "/wiki/")),
            Err(SiteRegistryError::Path { .. })
        ));
        let two = one("x.example.org", "/wiki/$1")
            + &one("y.example.org", "/wiki/$1").replace("version = 1\n", "");
        assert!(matches!(
            SiteRegistry::parse(&two),
            Err(SiteRegistryError::Duplicate { what: "id", .. })
        ));
    }
}
