//! A credential registry's user page (0122 §6; 25 §2.2): `User:{name}` drawn from the
//! account's public profile (`GET /actor/{key}`) each time it is read, never stored.
//! It shows the account's name and its public links, each with its provider, the
//! account's page where the provider has one, and whether it is the link an award
//! requires. On any other wiki this module declines, and the title is a document page's.

use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use triplespace_client::{ActorProfile, CacheInfo, Incoming};
use triplespace_ui_kit::Site;
use triplespace_ui_kit::frame::Page;
use triplespace_ui_kit::i18n::Messages;
use triplespace_ui_kit::pages::{self, Context};
use triplespace_ui_kit::titles::namespace_of;

/// The profile page as data: `special/profile.html` draws it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ProfilePage {
    /// What the page is, under the title.
    pub intro: String,
    /// The Linked accounts heading.
    pub heading: String,
    /// The links.
    pub links: Vec<ProfileLink>,
    /// Where there are none: saying so.
    pub empty: Option<String>,
}

/// One linked account on a profile.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ProfileLink {
    /// The provider.
    pub label: String,
    /// The account: its display name and username.
    pub text: String,
    /// The account's own page, where the provider has one.
    pub href: Option<String>,
    /// For the link an award requires: saying so.
    pub required: Option<String>,
}

/// The model of a registry profile.
#[must_use]
pub fn model(m: &Messages, profile: &ActorProfile) -> ProfilePage {
    let required = profile
        .registry
        .as_ref()
        .and_then(|r| r.required_link.as_deref());
    ProfilePage {
        intro: m.get("ts-profile-intro"),
        heading: m.get("ts-profile-links-heading"),
        links: profile
            .links
            .iter()
            .map(|l| ProfileLink {
                label: l.label.clone(),
                text: match (&l.name, &l.username) {
                    (Some(n), Some(u)) if n != u => {
                        m.with("ts-account-link-name-username", &[n, u])
                    }
                    (Some(n), _) => n.clone(),
                    (None, Some(u)) => u.clone(),
                    (None, None) => l.label.clone(),
                },
                href: l.url.clone(),
                required: (required == Some(l.issuer.as_str()))
                    .then(|| m.get("ts-profile-link-required")),
            })
            .collect(),
        empty: profile
            .links
            .is_empty()
            .then(|| m.get("ts-profile-links-none")),
    }
}

/// Serves `title` where it is a user's root page on a credential registry; hands the
/// context back for any other title, wiki or account.
///
/// # Errors
///
/// The context, where the title is not a registry profile.
pub async fn serve(
    site: &Site,
    headers: &HeaderMap,
    incoming: &Incoming,
    mut cx: Context,
    title: &str,
) -> Result<Response, Context> {
    let (ns, _) = namespace_of(title, &cx.site.own_namespaces);
    let rest = title.split_once(':').map_or("", |(_, r)| r.trim());
    if ns != 2 || rest.is_empty() || rest.contains('/') {
        return Err(cx);
    }
    let profile = match site.client().actor(incoming, &rest.replace('_', " ")).await {
        Ok(Some(p)) if p.registry.is_some() => p,
        // No profile, or an API that does not serve the route: the title is a page's.
        Ok(_) | Err(_) => return Err(cx),
    };
    // What it shows changes with no edit to the page: it is not cached as one.
    cx.inputs.push(CacheInfo::default());
    let body = cx.draw("special/profile.html", model(&cx.m, &profile));
    let shown = title.replace('_', " ");
    Ok(pages::respond(&cx, headers, StatusCode::OK, |_| Page {
        title: profile.name.clone().unwrap_or_else(|| shown.clone()),
        returnto: Some(shown.clone()),
        body,
        ..Page::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use triplespace_client::{AccountLink, RegistryProfile};

    // 0122 §6; 25 §2.2: the page is the account's public links, the required one marked.
    #[test]
    fn a_profile_is_its_links() {
        let m = Messages::for_language("en");
        let mut p = ActorProfile {
            key: "registry:7".into(),
            name: Some("Account-ABCD2345".into()),
            kind: "registered".into(),
            status: "active".into(),
            links: vec![
                AccountLink {
                    target: "wikimedia-central:Dana".into(),
                    issuer: "wikimedia-central".into(),
                    label: "Wikimedia".into(),
                    username: Some("Dana".into()),
                    name: None,
                    url: Some("https://meta.wikimedia.org/wiki/Special:CentralAuth/Dana".into()),
                },
                AccountLink {
                    target: "linkedin:x".into(),
                    issuer: "linkedin".into(),
                    label: "LinkedIn".into(),
                    username: None,
                    name: Some("Dana Dev".into()),
                    url: None,
                },
            ],
            registry: Some(RegistryProfile {
                required_link: Some("wikimedia-central".into()),
            }),
        };
        let page = model(&m, &p);
        assert_eq!(page.empty, None);
        assert_eq!(page.links[0].text, "Dana");
        assert!(page.links[0].required.is_some() && page.links[0].href.is_some());
        assert_eq!(page.links[1].text, "Dana Dev");
        assert!(page.links[1].required.is_none() && page.links[1].href.is_none());
        p.links.clear();
        assert!(model(&m, &p).empty.is_some());
    }
}
