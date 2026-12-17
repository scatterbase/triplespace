//! Account links (0007 §7; 0028 §2; 0122 §4): the `scatter:v0/link-account` payload and
//! its rules.
//!
//! A link says that one person holds two accounts, so that attribution carries across
//! sources. Nothing links accounts except the holder's own request, proved through an
//! identity provider; the one exception is a tenant account's link to the farm account it
//! was created from, by the consent given once at farm signup. A link is removed by
//! erasure, never by a strike, since the history would disclose the same thing.
//!
//! A link names the foreign account by its actor key, or, under an issuer whose subjects
//! are never published, by the issuer and the account's username (0122 §4, A5). Either
//! carries the username and the display name the provider's profile last gave.
//!
//! The proof of control (the OAuth round trip and the `centralids` query) is
//! `triplespace-accounts`'s; this module holds what is true of the link itself.

use serde::{Deserialize, Serialize};

use crate::issuer::{ActorModel, IssuerRegistry, LOCAL};
use crate::key::ActorKey;

/// The most bytes a link's `username` or `name` may have: 255 characters of four bytes.
pub const LINK_TEXT_MAX_BYTES: usize = 1020;

/// The content part of a `scatter:v0/link-account` record, keyed by the local actor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountLink {
    /// The foreign account, under its own issuer. Absent where the link names the
    /// account by `issuer` and `username`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub foreign: Option<ActorKey>,
    /// The issuer, for a link that names its account by username: one whose subjects
    /// are never published (0122 §4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issuer: Option<String>,
    /// The account's username as the provider's profile last gave it. A link without
    /// `foreign` is named by it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    /// The display name the profile last gave (0122 §3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// What a link points at: how two links are told apart, and how a request names one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkTarget {
    /// A foreign account by its actor key.
    Key(ActorKey),
    /// An account by its username, under an issuer whose subjects are never published.
    Name {
        /// The issuer.
        issuer: String,
        /// The username.
        username: String,
    },
}

impl LinkTarget {
    /// The issuer's code.
    #[must_use]
    pub fn issuer(&self) -> &str {
        match self {
            Self::Key(k) => k.issuer(),
            Self::Name { issuer, .. } => issuer,
        }
    }

    /// Reads `{issuer}:{rest}` as a request writes a target: the rest is the username
    /// under an issuer linked by name, and the subject under any other.
    #[must_use]
    pub fn parse(s: &str, registry: &IssuerRegistry) -> Option<Self> {
        let (issuer, rest) = s.split_once(':')?;
        if rest.is_empty() {
            return None;
        }
        let by_name = registry
            .by_code(issuer)
            .and_then(|i| i.oauth.as_ref())
            .is_some_and(crate::issuer::OAuthEndpoints::linked_by_name);
        if by_name {
            Some(Self::Name {
                issuer: issuer.to_string(),
                username: rest.to_string(),
            })
        } else {
            ActorKey::parse(s).ok().map(Self::Key)
        }
    }
}

impl std::fmt::Display for LinkTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Key(k) => write!(f, "{k}"),
            Self::Name { issuer, username } => write!(f, "{issuer}:{username}"),
        }
    }
}

fn text_ok(s: &str) -> bool {
    !s.trim().is_empty() && s.len() <= LINK_TEXT_MAX_BYTES && !s.chars().any(char::is_control)
}

impl AccountLink {
    /// A link to a foreign account by its actor key.
    #[must_use]
    pub fn keyed(foreign: ActorKey, username: Option<String>, name: Option<String>) -> Self {
        Self {
            foreign: Some(foreign),
            issuer: None,
            username,
            name,
        }
    }

    /// A link that names its account by username.
    #[must_use]
    pub fn named(issuer: &str, username: &str, name: Option<String>) -> Self {
        Self {
            foreign: None,
            issuer: Some(issuer.to_string()),
            username: Some(username.to_string()),
            name,
        }
    }

    /// What the link points at, checking its shape: `foreign`, or `issuer` with
    /// `username`, never both; texts non-empty, bounded and without control characters.
    ///
    /// # Errors
    ///
    /// [`LinkError::Shape`].
    pub fn target(&self) -> Result<LinkTarget, LinkError> {
        if self.username.as_deref().is_some_and(|s| !text_ok(s))
            || self.name.as_deref().is_some_and(|s| !text_ok(s))
        {
            return Err(LinkError::Shape);
        }
        match (&self.foreign, &self.issuer, &self.username) {
            (Some(k), None, _) => Ok(LinkTarget::Key(k.clone())),
            (None, Some(i), Some(u)) if !u.contains(':') => Ok(LinkTarget::Name {
                issuer: i.clone(),
                username: u.clone(),
            }),
            _ => Err(LinkError::Shape),
        }
    }
}

/// Who asked for the link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkRequest {
    /// The holder of the local account, having proved control of the foreign one.
    Holder,
    /// Account creation from a farm account, under the consent of farm signup (0028 §2).
    FarmSignup,
    /// Anyone else: an administrator, an adapter, an inference from data.
    Other,
}

/// Why a link may not be made.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum LinkError {
    /// Only the holder, or farm signup, creates a link.
    #[error("only the account holder can link an account")]
    NotHolder,
    /// The foreign account is local, or is the account itself.
    #[error("`{0}` is not a foreign account")]
    NotForeign(ActorKey),
    /// The foreign issuer is not registered, has no individual actors, or is linked the
    /// other way: by username where the target is a key, or by key where it is a name.
    #[error("`{0}`: no accounts can be linked this way under this issuer")]
    Issuer(String),
    /// The foreign account is already linked to another local account.
    #[error("`{foreign}` is already linked to `{holder}`")]
    AlreadyLinked {
        /// The foreign account.
        foreign: String,
        /// The local account it is linked to.
        holder: ActorKey,
    },
    /// A farm-signup link whose foreign side is not the farm.
    #[error("a farm-signup link must name a farm account, not `{0}`")]
    NotFarm(String),
    /// The record names its account both ways or neither, or a text is empty, too long
    /// or holds a control character.
    #[error("a link names `foreign`, or `issuer` with `username`, and its texts are bounded")]
    Shape,
}

/// Checks whether `local` may be linked to `target` (0007 §7, 0028 §2, 0122 §4).
/// `linked_to` is the local account the target is already linked to, if any, from
/// `view.account_link`; `farm_slug` is the farm's issuer code where the policy gives the
/// farm identity.
///
/// # Errors
///
/// A [`LinkError`].
pub fn check_link(
    local: &ActorKey,
    target: &LinkTarget,
    request: LinkRequest,
    registry: &IssuerRegistry,
    farm_slug: Option<&str>,
    linked_to: Option<&ActorKey>,
) -> Result<(), LinkError> {
    if let LinkTarget::Key(foreign) = target
        && (foreign.issuer() == LOCAL || foreign == local)
    {
        return Err(LinkError::NotForeign(foreign.clone()));
    }
    let is_farm =
        matches!(target, LinkTarget::Key(_)) && farm_slug.is_some_and(|f| f == target.issuer());
    match request {
        LinkRequest::Holder => {}
        LinkRequest::FarmSignup => {
            if !is_farm {
                return Err(LinkError::NotFarm(target.to_string()));
            }
        }
        LinkRequest::Other => return Err(LinkError::NotHolder),
    }
    if !is_farm {
        let issuer = registry
            .by_code(target.issuer())
            .ok_or_else(|| LinkError::Issuer(target.to_string()))?;
        if issuer.actor_model != ActorModel::Numeric {
            return Err(LinkError::Issuer(target.to_string()));
        }
        // A central ID is never published (0007 §1): such an issuer's accounts are
        // linked by username, and no other issuer's are.
        let by_name = issuer
            .oauth
            .as_ref()
            .is_some_and(crate::issuer::OAuthEndpoints::linked_by_name);
        if by_name != matches!(target, LinkTarget::Name { .. }) {
            return Err(LinkError::Issuer(target.to_string()));
        }
    }
    if let Some(holder) = linked_to
        && holder != local
    {
        return Err(LinkError::AlreadyLinked {
            foreign: target.to_string(),
            holder: holder.clone(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(s: &str) -> LinkTarget {
        LinkTarget::Key(ActorKey::parse(s).unwrap())
    }

    #[test]
    fn link_rules() {
        let r = IssuerRegistry::default_registry();
        let me = ActorKey::local(42);
        let wd = key("wikidatawiki:12345");
        assert!(check_link(&me, &wd, LinkRequest::Holder, r, None, None).is_ok());
        // Re-asserting one's own link is fine; someone else's is not.
        assert!(check_link(&me, &wd, LinkRequest::Holder, r, None, Some(&me)).is_ok());
        assert!(matches!(
            check_link(
                &me,
                &wd,
                LinkRequest::Holder,
                r,
                None,
                Some(&ActorKey::local(1))
            ),
            Err(LinkError::AlreadyLinked { .. })
        ));
        assert!(matches!(
            check_link(&me, &wd, LinkRequest::Other, r, None, None),
            Err(LinkError::NotHolder)
        ));
        assert!(matches!(
            check_link(
                &me,
                &LinkTarget::Key(ActorKey::local(7)),
                LinkRequest::Holder,
                r,
                None,
                None
            ),
            Err(LinkError::NotForeign(_))
        ));
        for unlinkable in ["openalex:x", "nobody:1"] {
            assert!(
                matches!(
                    check_link(&me, &key(unlinkable), LinkRequest::Holder, r, None, None),
                    Err(LinkError::Issuer(_))
                ),
                "{unlinkable}"
            );
        }
        // Farm signup links to the farm account and nothing else.
        let farm = key("scatter:9");
        assert!(
            check_link(
                &me,
                &farm,
                LinkRequest::FarmSignup,
                r,
                Some("scatter"),
                None
            )
            .is_ok()
        );
        assert!(matches!(
            check_link(&me, &wd, LinkRequest::FarmSignup, r, Some("scatter"), None),
            Err(LinkError::NotFarm(_))
        ));
        assert!(matches!(
            check_link(&me, &farm, LinkRequest::FarmSignup, r, None, None),
            Err(LinkError::NotFarm(_))
        ));
        // A record of before 0122 reads as it was written, and writes the same bytes.
        let old: AccountLink = serde_json::from_str(r#"{"foreign":"wikidatawiki:12345"}"#).unwrap();
        assert_eq!(old.target().unwrap(), wd);
        assert_eq!(
            serde_json::to_string(&old).unwrap(),
            r#"{"foreign":"wikidatawiki:12345"}"#
        );
    }

    // 0122 §4: GitHub and LinkedIn accounts are linked by their keys, the global Wikimedia
    // account by its username, since a central ID is never published.
    #[test]
    fn provider_accounts_are_linked_by_key_and_the_global_account_by_name() {
        let r = IssuerRegistry::default_registry();
        let me = ActorKey::local(42);
        let github = AccountLink::keyed(
            ActorKey::parse("github:583231").unwrap(),
            Some("octocat".into()),
            Some("The Octocat".into()),
        );
        assert_eq!(
            serde_json::to_string(&github).unwrap(),
            r#"{"foreign":"github:583231","username":"octocat","name":"The Octocat"}"#
        );
        let target = github.target().unwrap();
        assert_eq!(target.to_string(), "github:583231");
        assert!(check_link(&me, &target, LinkRequest::Holder, r, None, None).is_ok());
        let linkedin =
            AccountLink::keyed(ActorKey::parse("linkedin:782bbtaQ").unwrap(), None, None);
        assert!(
            check_link(
                &me,
                &linkedin.target().unwrap(),
                LinkRequest::Holder,
                r,
                None,
                None
            )
            .is_ok()
        );

        let global = AccountLink::named("wikimedia-central", "Example User", None);
        assert_eq!(
            serde_json::to_string(&global).unwrap(),
            r#"{"issuer":"wikimedia-central","username":"Example User"}"#
        );
        let target = global.target().unwrap();
        assert_eq!(target.to_string(), "wikimedia-central:Example User");
        assert!(check_link(&me, &target, LinkRequest::Holder, r, None, None).is_ok());
        // Never by its central ID, and no other issuer by a name.
        assert!(matches!(
            check_link(
                &me,
                &key("wikimedia-central:7654321"),
                LinkRequest::Holder,
                r,
                None,
                None
            ),
            Err(LinkError::Issuer(_))
        ));
        let by_name = LinkTarget::Name {
            issuer: "github".into(),
            username: "octocat".into(),
        };
        assert!(matches!(
            check_link(&me, &by_name, LinkRequest::Holder, r, None, None),
            Err(LinkError::Issuer(_))
        ));
        // A request names a target the way it is listed.
        assert_eq!(
            LinkTarget::parse("wikimedia-central:Example User", r),
            Some(global.target().unwrap())
        );
        assert_eq!(
            LinkTarget::parse("github:583231", r),
            Some(key("github:583231"))
        );
        assert_eq!(LinkTarget::parse("github:", r), None);
        assert_eq!(LinkTarget::parse("github", r), None);

        // A record names its account one way.
        for bad in [
            "{}",
            r#"{"issuer":"wikimedia-central"}"#,
            r#"{"username":"Example"}"#,
            r#"{"foreign":"github:1","issuer":"github","username":"x"}"#,
            r#"{"foreign":"github:1","name":" "}"#,
            r#"{"issuer":"wikimedia-central","username":"a:b"}"#,
        ] {
            let l: AccountLink = serde_json::from_str(bad).unwrap();
            assert_eq!(l.target(), Err(LinkError::Shape), "{bad}");
        }
        assert!(serde_json::from_str::<AccountLink>(r#"{"foreign":"github:1","x":1}"#).is_err());

        // The pages a link points a reader to.
        let page = |code: &str, name: &str| {
            r.by_code(code)
                .and_then(|i| i.oauth.as_ref())
                .and_then(|o| o.page_for(name))
        };
        assert_eq!(
            page("github", "octocat").as_deref(),
            Some("https://github.com/octocat")
        );
        assert_eq!(
            page("wikimedia-central", "Example User").as_deref(),
            Some("https://meta.wikimedia.org/wiki/Special:CentralAuth/Example%20User")
        );
        assert_eq!(page("linkedin", "x"), None);
    }
}
