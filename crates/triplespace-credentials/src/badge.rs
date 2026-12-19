//! The Open Badges 3.0 mapping (25 §5.1, §5.2; 0122 §10): a registry's award as an
//! `OpenBadgeCredential`, its achievement as an `Achievement`, and the IRIs of the
//! documents a registry serves.
//!
//! The values come from the statements that fill a registry's roles (25 §3), read by
//! the caller: this crate knows the documents' shape and nothing of entities. What it
//! builds is unsigned; [`crate::sign`] adds the proof.

use serde_json::{Value, json};

use crate::contexts::{CREDENTIALS_V2, OPEN_BADGES_V3};
use crate::status::Position;

/// The registry whose documents are built: its base IRI, without a closing slash, and
/// the name its issuer profile shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Registry<'a> {
    /// The base IRI, such as `https://registry.example`.
    pub base: &'a str,
    /// The registry's name.
    pub name: &'a str,
}

impl Registry<'_> {
    fn base(&self) -> &str {
        self.base.trim_end_matches('/')
    }

    /// `GET /credential/issuer` (25 §5.2): the issuer profile every credential names.
    #[must_use]
    pub fn issuer(&self) -> String {
        format!("{}/credential/issuer", self.base())
    }

    /// `GET /credential/{id}`: an award's credential.
    #[must_use]
    pub fn credential(&self, award: &str) -> String {
        format!("{}/credential/{award}", self.base())
    }

    /// `GET /credential/achievement/{id}`.
    #[must_use]
    pub fn achievement(&self, item: &str) -> String {
        format!("{}/credential/achievement/{item}", self.base())
    }

    /// `GET /credential/status/{n}`: status list `n`.
    #[must_use]
    pub fn status_list(&self, list: u64) -> String {
        format!("{}/credential/status/{list}", self.base())
    }

    /// `GET /credential/key/{key id}`: a verification method.
    #[must_use]
    pub fn key(&self, key_id: &str) -> String {
        format!("{}/credential/key/{key_id}", self.base())
    }

    /// The issuer as a credential embeds it: an Open Badges `Profile` with the
    /// registry's name and address.
    #[must_use]
    pub fn profile(&self) -> Value {
        json!({
            "id": self.issuer(),
            "type": ["Profile"],
            "name": self.name,
            "url": format!("{}/", self.base()),
        })
    }
}

/// `profile`, an issuer [`Registry::profile`] built, with `site` as its `url`: the
/// registry's own address, where its base is that of its API (25 §5.1).
#[must_use]
pub fn at_site(mut profile: Value, site: &str) -> Value {
    profile["url"] = format!("{}/", site.trim_end_matches('/')).into();
    profile
}

/// What `GET /credential/issuer` serves (25 §5.2): the registry's profile with each
/// issuer's current verification method, a `Multikey` document
/// ([`crate::multibase::multikey`]).
#[must_use]
pub fn issuer_profile(registry: &Registry<'_>, methods: Vec<Value>) -> Value {
    let mut out = serde_json::Map::new();
    out.insert("@context".into(), contexts());
    if let Value::Object(mut fields) = registry.profile() {
        out.append(&mut fields);
    }
    out.insert("verificationMethod".into(), Value::Array(methods));
    Value::Object(out)
}

/// An achievement item (25 §3), in the language the registry issues in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Achievement {
    /// The item's ID, such as `Q12`.
    pub item: String,
    /// Its label.
    pub name: String,
    /// Its description.
    pub description: String,
    /// The `criteria` statement's address, where the item has one.
    pub criteria: Option<String>,
}

/// An award item (25 §3), with the achievement it names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Award {
    /// The item's ID, such as `Q1234`.
    pub item: String,
    /// `achievement`: the achievement earned.
    pub achievement: Achievement,
    /// `recipient`: the holder's account IRI.
    pub recipient: String,
    /// `recipient-name`: the name the credential shows.
    pub name: String,
    /// Where that name came from, in words, such as "The name is as LinkedIn gives it."
    /// or "The name was provided by the holder." (25 §3). It is the credential's
    /// description, which a wallet shows.
    pub name_source: Option<String>,
    /// `awarded`, as an `xsd:dateTime` in UTC.
    pub awarded: String,
    /// `expires`, likewise.
    pub expires: Option<String>,
}

/// The award's ID is not a local item's, so it has no place in a status list.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0} is not a local item's ID, so its credential has no status entry")]
pub struct NotAnItem(pub String);

fn contexts() -> Value {
    json!([CREDENTIALS_V2, OPEN_BADGES_V3])
}

fn achievement_node(registry: &Registry<'_>, achievement: &Achievement) -> Value {
    // Open Badges requires `criteria`; one with neither an address nor a narrative
    // says nothing, which is what an item without the statement says.
    let criteria = match &achievement.criteria {
        Some(url) => json!({ "id": url }),
        None => json!({}),
    };
    json!({
        "id": registry.achievement(&achievement.item),
        "type": ["Achievement"],
        "name": achievement.name,
        "description": achievement.description,
        "criteria": criteria,
    })
}

/// What `GET /credential/achievement/{id}` serves (25 §5.2): the achievement as an Open
/// Badges `Achievement`, unsigned.
#[must_use]
pub fn achievement(registry: &Registry<'_>, achievement: &Achievement) -> Value {
    let mut doc = achievement_node(registry, achievement);
    let mut out = serde_json::Map::new();
    out.insert("@context".into(), contexts());
    if let Value::Object(fields) = &mut doc {
        out.append(fields);
    }
    Value::Object(out)
}

/// An award's `OpenBadgeCredential`, before its proof (25 §5.1): the issuer profile, the
/// holder by account IRI with the name the award shows, the achievement, the award's
/// dates, and the status entry its ID gives.
pub fn credential(registry: &Registry<'_>, award: &Award) -> Result<Value, NotAnItem> {
    let position = Position::of_award(&award.item).ok_or_else(|| NotAnItem(award.item.clone()))?;
    let mut doc = json!({
        "@context": contexts(),
        "id": registry.credential(&award.item),
        "type": ["VerifiableCredential", "OpenBadgeCredential"],
        "issuer": registry.profile(),
        "validFrom": award.awarded,
        "name": award.achievement.name,
        "credentialSubject": {
            "id": award.recipient,
            "type": ["AchievementSubject"],
            "identifier": [{
                "type": "IdentityObject",
                "identityHash": award.name,
                "identityType": "name",
                "hashed": false,
            }],
            "achievement": achievement_node(registry, &award.achievement),
        },
        "credentialStatus": position.entry(registry),
    });
    if let Some(expires) = &award.expires {
        doc["validUntil"] = expires.as_str().into();
    }
    if let Some(source) = &award.name_source {
        doc["description"] = source.as_str().into();
    }
    Ok(doc)
}
