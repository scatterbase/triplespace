//! Which hosts a sitelink may be to (06 §4.4; 0026 §3): the farm's blocklist, which no wiki
//! can override, and a wiki's own list with its mode. The lists are data, passed in.

use std::collections::BTreeSet;

use scatter_normalize::domain;

/// What a wiki's own list says of the hosts on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HostMode {
    /// Every host is permitted but those on the list, which is a blocklist.
    #[default]
    Allow,
    /// No host is permitted but those on the list, which is an allowlist.
    Deny,
}

impl HostMode {
    /// The mode a setting names: `deny`, and `allow` for anything else.
    #[must_use]
    pub fn parse(s: &str) -> Self {
        if s == "deny" { Self::Deny } else { Self::Allow }
    }
}

/// The list that refuses a host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefusedBy {
    /// The farm's blocklist.
    Farm,
    /// The wiki's own list, by its mode.
    Wiki,
}

impl RefusedBy {
    /// The setting that holds the list.
    #[must_use]
    pub fn setting(self) -> &'static str {
        match self {
            Self::Farm => "sitelinks.denied_hosts",
            Self::Wiki => "sitelinks.hosts",
        }
    }
}

/// The lists that decide on one wiki which hosts a sitelink may be to.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HostLists {
    farm: BTreeSet<String>,
    mode: HostMode,
    own: BTreeSet<String>,
}

impl HostLists {
    /// The farm's blocklist, and the wiki's mode and list. An entry that is no Domain key
    /// matches no host, and is left out.
    #[must_use]
    pub fn new(
        farm: impl IntoIterator<Item = String>,
        mode: HostMode,
        own: impl IntoIterator<Item = String>,
    ) -> Self {
        let keys = |list: &mut dyn Iterator<Item = String>| {
            list.filter(|h| domain::is_key(h)).collect::<BTreeSet<_>>()
        };
        Self {
            farm: keys(&mut farm.into_iter()),
            mode,
            own: keys(&mut own.into_iter()),
        }
    }

    /// The list that refuses `host`, the farm's first; `None` where a link to it is
    /// permitted. An entry matches the host equal to it and every host beneath it; a port
    /// is no part of a host.
    ///
    /// ```
    /// use scatter_wikibase_resolve::hosts::{HostLists, HostMode, RefusedBy};
    /// let of = |s: &str| vec![s.to_string()];
    /// let lists = HostLists::new(of("spam.example"), HostMode::Deny, of("wikipedia.org"));
    /// assert_eq!(lists.refuses("en.wikipedia.org"), None);
    /// assert_eq!(lists.refuses("www.spam.example"), Some(RefusedBy::Farm));
    /// assert_eq!(lists.refuses("museum.example"), Some(RefusedBy::Wiki));
    /// ```
    #[must_use]
    pub fn refuses(&self, host: &str) -> Option<RefusedBy> {
        if self.is_empty() {
            return None;
        }
        let host = host.split_once(':').map_or(host, |(h, _)| h);
        let on = |list: &BTreeSet<String>| {
            list.contains(host) || domain::parents(host).any(|p| list.contains(p))
        };
        if on(&self.farm) {
            return Some(RefusedBy::Farm);
        }
        (on(&self.own) == (self.mode == HostMode::Allow)).then_some(RefusedBy::Wiki)
    }

    /// Whether the lists permit every host.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.farm.is_empty() && !self.has_own()
    }

    /// Whether the wiki's own list refuses any host.
    #[must_use]
    pub fn has_own(&self) -> bool {
        self.mode == HostMode::Deny || !self.own.is_empty()
    }

    /// The farm's blocklist alone: what every wiki's reading has in common.
    #[must_use]
    pub fn of_farm(&self) -> Self {
        Self {
            farm: self.farm.clone(),
            ..Self::default()
        }
    }

    /// The farm's blocklist.
    #[must_use]
    pub fn farm(&self) -> Vec<String> {
        self.farm.iter().cloned().collect()
    }

    /// What the wiki's own list says of the hosts on it.
    #[must_use]
    pub fn mode(&self) -> HostMode {
        self.mode
    }

    /// The wiki's own list.
    #[must_use]
    pub fn own(&self) -> Vec<String> {
        self.own.iter().cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lists(farm: &[&str], mode: HostMode, own: &[&str]) -> HostLists {
        let of = |l: &[&str]| l.iter().map(ToString::to_string).collect::<Vec<_>>();
        HostLists::new(of(farm), mode, of(own))
    }

    // 0026 §3: matching is by Domain hierarchy, never by the end of the text.
    #[test]
    fn an_entry_covers_what_is_beneath_it() {
        let l = lists(&[], HostMode::Allow, &["example.org"]);
        for host in ["example.org", "www.example.org", "a.b.example.org:8080"] {
            assert_eq!(l.refuses(host), Some(RefusedBy::Wiki), "{host}");
        }
        for host in ["badexample.org", "org", "example.org.evil.example"] {
            assert_eq!(l.refuses(host), None, "{host}");
        }
    }

    // 0026 §3: the farm's blocklist cannot be overridden, in either mode.
    #[test]
    fn the_farm_decides_first() {
        for mode in [HostMode::Allow, HostMode::Deny] {
            let l = lists(&["spam.example"], mode, &["spam.example"]);
            assert_eq!(l.refuses("spam.example"), Some(RefusedBy::Farm));
            assert_eq!(l.of_farm().refuses("spam.example"), Some(RefusedBy::Farm));
            assert!(!l.of_farm().has_own());
        }
    }

    // 0026 §3: the default permits every host; `deny` with an empty list permits none.
    #[test]
    fn the_modes() {
        assert!(HostLists::default().is_empty());
        assert_eq!(HostLists::default().refuses("museum.example"), None);
        let none = lists(&[], HostMode::Deny, &[]);
        assert!(!none.is_empty());
        assert_eq!(none.refuses("museum.example"), Some(RefusedBy::Wiki));
        assert_eq!(none.refuses("192.0.2.1"), Some(RefusedBy::Wiki));
        assert_eq!(HostMode::parse("deny"), HostMode::Deny);
        assert_eq!(HostMode::parse("allow"), HostMode::Allow);
    }

    #[test]
    fn what_is_no_domain_is_left_out() {
        assert!(lists(&["*.example", ""], HostMode::Allow, &["Example.ORG"]).is_empty());
    }
}
