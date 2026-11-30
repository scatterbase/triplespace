//! Remote keys on the site (04 §3.11): the label built for a page or revision that has
//! none stored, and the link to it on its own site.
//!
//! A stored label always wins. Without one the reader sees the site and the number,
//! "en.wikipedia.org: page 148809" (0110 A1, A6), naming the site by the domain its host's
//! site list gives it and by its name where the list gives none. The link is the host's URL
//! template over the site's base URL (0110 §4). Where the labels route has the page's title,
//! fetched from its site (0110 A11), the label is "en.wikipedia.org: Judith Butler".

use scatter_keyed::remote::{HostRegistry, Kind, RemoteKey, SiteList};
use scatter_wikibase_model::SiteRegistry;
use triplespace_ui_kit::i18n::Messages;

/// The remote key an entity ID holds, parsed against the embedded hosts; `None` for any
/// other ID.
fn key_of(id: &str) -> Option<RemoteKey<'static>> {
    let (prefix, key) = id.split_once(':')?;
    prefix
        .eq_ignore_ascii_case("remote")
        .then(|| HostRegistry::default_registry().parse_key(key).ok())?
}

/// The domain the host's site list gives a key's site (`en.wikipedia.org`).
fn domain_of(key: &RemoteKey<'_>) -> Option<&'static str> {
    match key.host.sites? {
        SiteList::SiteAliases => SiteRegistry::default_registry()
            .by_id(&key.site)
            .map(|s| s.host.as_str()),
    }
}

/// The label built for a remote entity with no stored label in the reader's languages
/// (0110 A6): the site, then "page" or "revision" and the number.
#[must_use]
pub fn built_label(m: &Messages, id: &str) -> Option<String> {
    let key = key_of(id)?;
    let site = domain_of(&key).unwrap_or(&key.site);
    let message = match key.kind {
        Kind::Page => "ts-remote-page",
        Kind::Revision => "ts-remote-revision",
    };
    Some(m.with(message, &[site, &key.number.to_string()]))
}

/// The label of a remote entity whose page's title is known (0110 A11): the site, then
/// the title, and for a revision its number too.
#[must_use]
pub fn titled_label(m: &Messages, id: &str, title: &str) -> Option<String> {
    let key = key_of(id)?;
    let site = domain_of(&key).unwrap_or(&key.site);
    Some(match key.kind {
        Kind::Page => m.with("ts-remote-title", &[site, title]),
        Kind::Revision => m.with(
            "ts-remote-title-revision",
            &[site, title, &key.number.to_string()],
        ),
    })
}

/// The page or revision on its own site (0110 §4), where the host's site list
/// knows the site and the host has a template for the kind.
#[must_use]
pub fn url(id: &str) -> Option<String> {
    let key = key_of(id)?;
    key.url(&format!("https://{}", domain_of(&key)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m() -> Messages {
        Messages::for_language("en")
    }

    /// 0110 A6: the site by its domain, then the kind and the number.
    #[test]
    fn a_label_is_the_site_and_the_number() {
        assert_eq!(
            built_label(&m(), "remote:wikimedia:enwiki-p148809").as_deref(),
            Some("en.wikipedia.org: page 148809")
        );
        assert_eq!(
            built_label(&m(), "remote:wikimedia:dewiki-r1234567").as_deref(),
            Some("de.wikipedia.org: revision 1234567")
        );
    }

    /// 0110 A6: a site the list does not know is named by its name, and has no link (0110 §4).
    #[test]
    fn an_unlisted_site_is_named_by_its_name() {
        let id = "remote:wikimedia:nosuchwiki-p7";
        assert_eq!(built_label(&m(), id).as_deref(), Some("nosuchwiki: page 7"));
        assert_eq!(url(id), None);
    }

    /// 0110 §4: the host's template over the site's base URL.
    #[test]
    fn links_go_to_the_site() {
        assert_eq!(
            url("remote:wikimedia:enwiki-p12").as_deref(),
            Some("https://en.wikipedia.org/?curid=12")
        );
        assert_eq!(
            url("remote:wikimedia:enwiki-r345").as_deref(),
            Some("https://en.wikipedia.org/?oldid=345")
        );
    }

    /// 0110 A11: with its page's title, the site goes before it, and a revision keeps its
    /// number.
    #[test]
    fn a_title_follows_the_site() {
        assert_eq!(
            titled_label(&m(), "remote:wikimedia:enwiki-p148809", "Judith Butler").as_deref(),
            Some("en.wikipedia.org: Judith Butler")
        );
        assert_eq!(
            titled_label(&m(), "remote:wikimedia:enwiki-r1234567", "Judith Butler").as_deref(),
            Some("en.wikipedia.org: Judith Butler (revision 1234567)")
        );
        assert_eq!(titled_label(&m(), "Q5", "Human"), None);
    }

    #[test]
    fn other_ids_have_neither() {
        for id in [
            "Q5",
            "domain:example.org",
            "remote:nope:enwiki-p1",
            "remote:wikimedia:enwiki-p0",
        ] {
            assert_eq!(built_label(&m(), id), None, "{id}");
            assert_eq!(url(id), None, "{id}");
        }
    }
}
