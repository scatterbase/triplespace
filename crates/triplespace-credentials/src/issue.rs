//! Carrying out a credential request (25 §4.1, §4.3; 0122 §8, §9): the request as its log
//! event holds it, the checks an issuer makes, and what it does next.
//!
//! The checks are here so that an issuer and the server make the same ones (25 §6). This
//! module decides and does nothing: the caller reads the request, the holder, the
//! achievement and what already names the request, and carries out the [`Step`] it is
//! given.

use std::fmt;

use serde_json::Value;

use crate::badge::{Achievement, Award};

/// A request's place in the registry's `log`, which an award's `request` statement
/// holds as `{partition}/{offset}` (25 §3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestRef {
    /// The partition, as the record route names it: its number, in decimal.
    pub partition: String,
    /// The request's offset in it.
    pub offset: u64,
}

impl fmt::Display for RequestRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.partition, self.offset)
    }
}

/// Where the name an award shows came from (25 §3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NameSource {
    /// A linked account's display name, as this login issuer gave it.
    Issuer(String),
    /// The name the holder provided, which the request writes as `self`.
    Holder,
}

/// What a request asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Act {
    /// Award an achievement to a holder.
    Award {
        /// The achievement's item ID.
        achievement: String,
        /// The ID the award is to have, minted when the request was filed (25 §4.1).
        award: String,
        /// The holder, by their name under the registry's required link.
        holder: String,
        /// The name the credential is to show.
        name: String,
        /// Where that name came from.
        name_source: NameSource,
        /// When the award lapses, as an `xsd:dateTime` in UTC, if it does.
        expires: Option<String>,
    },
    /// Revoke an award.
    Revoke {
        /// The award's item ID.
        award: String,
        /// Why, for the `revoked` statement's qualifier.
        reason: String,
    },
}

/// A `credential/request` log event (25 §4.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// Where it is in the log.
    pub id: RequestRef,
    /// When it was appended, as an `xsd:dateTime` in UTC: an award's `awarded`.
    pub at: String,
    /// What it asks for.
    pub act: Act,
}

/// A request whose event does not have the members 25 §4.1 gives it. The API refuses to
/// file one, so an issuer that meets one reports it and carries nothing out.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the request has no usable `{0}`")]
pub struct Malformed(pub &'static str);

impl Request {
    /// Reads a request from its event: `params`, which hold `act`, `achievement` and the
    /// `award` ID minted for it,
    /// and `request`, which holds the rest and which nothing projects.
    pub fn read(
        id: RequestRef,
        at: &str,
        params: &Value,
        request: &Value,
    ) -> Result<Self, Malformed> {
        let text = |from: &Value, field: &'static str| {
            from[field]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .ok_or(Malformed(field))
        };
        let act = match params["act"].as_str() {
            Some("award") => Act::Award {
                achievement: text(params, "achievement")?,
                award: text(params, "award")?,
                holder: text(request, "holder")?,
                name: text(request, "name")?,
                name_source: match text(request, "name_source")?.as_str() {
                    "self" => NameSource::Holder,
                    issuer => NameSource::Issuer(issuer.to_owned()),
                },
                expires: match &request["expires"] {
                    Value::Null => None,
                    _ => Some(text(request, "expires")?),
                },
            },
            Some("revoke") => Act::Revoke {
                award: text(request, "award")?,
                reason: text(request, "reason")?,
            },
            _ => return Err(Malformed("act")),
        };
        Ok(Self {
            id,
            at: at.to_owned(),
            act,
        })
    }
}

/// Why a request is refused: a `credential/refuse` event's `params.reason` (25 §4.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// The request's actor did not hold `ts-requestcredential` at its offset.
    NotEntitled,
    /// The holder's account does not exist or has vanished.
    Recipient,
    /// The holder does not hold the link the registry requires.
    LinkRequired,
    /// The achievement is not an item, or is itself an award.
    Achievement,
    /// The name is neither one the holder's links carry nor the one the holder provided.
    Name,
    /// The award to revoke does not exist or is not an award.
    Award,
}

impl Reason {
    /// The refusal's code.
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            Self::NotEntitled => "ts-not-entitled",
            Self::Recipient => "ts-credential-recipient",
            Self::LinkRequired => "ts-credential-link-required",
            Self::Achievement => "ts-credential-achievement",
            Self::Name => "ts-credential-name",
            Self::Award => "ts-credential-award",
        }
    }

    /// The reason a code names.
    #[must_use]
    pub fn from_code(code: &str) -> Option<Self> {
        [
            Self::NotEntitled,
            Self::Recipient,
            Self::LinkRequired,
            Self::Achievement,
            Self::Name,
            Self::Award,
        ]
        .into_iter()
        .find(|r| r.code() == code)
    }
}

/// One of a holder's public links (25 §2.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    /// The login issuer.
    pub issuer: String,
    /// The display name the issuer gave, where it gave one.
    pub display_name: Option<String>,
}

/// The holder a request names, as the registry has them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Holder {
    /// The account IRI, `{base}/user/{id}`.
    pub account: String,
    /// Whether the account has vanished.
    pub vanished: bool,
    /// The account's links.
    pub links: Vec<Link>,
    /// The name the holder provided, `credentials.name`, if any.
    pub own_name: Option<String>,
}

/// What already names a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// An award carries it out.
    Awarded {
        /// The award's item ID.
        award: String,
    },
    /// A refusal answers it.
    Refused,
}

/// What an issuer found for an `award` request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AwardFacts {
    /// Whether the request's actor held `ts-requestcredential` at its offset.
    pub entitled: bool,
    /// `credentials.require_link`: the issuer a holder must have linked, if any.
    pub required_link: Option<String>,
    /// The holder, or `None` where no account answers to the name.
    pub holder: Option<Holder>,
    /// The achievement, or `None` where the ID is no item's or the item has a
    /// `recipient` statement, which makes it an award.
    pub achievement: Option<Achievement>,
    /// What already names the request.
    pub outcome: Option<Outcome>,
}

/// Whether an award stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Standing {
    /// It has no `revoked` statement.
    Stands,
    /// It has one.
    Revoked,
}

/// What an issuer found for a `revoke` request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RevokeFacts {
    /// Whether the request's actor held `ts-requestcredential` at its offset.
    pub entitled: bool,
    /// The item named, or `None` where it does not exist or has no `recipient`
    /// statement, which is what makes an item an award.
    pub award: Option<Standing>,
    /// Whether a refusal already answers the request.
    pub refused: bool,
}

/// An award to write: every value from the request, none from the issuer's clock, so
/// that two issuers' awards for one request differ only in who signed them (25 §4.3).
/// The ID is the request's too, so both write the same item and the same file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    /// The award's item ID, as the request gives it.
    pub item: String,
    /// `request`.
    pub request: RequestRef,
    /// `achievement`.
    pub achievement: Achievement,
    /// `recipient`: the holder's account IRI.
    pub recipient: String,
    /// `recipient-name`.
    pub name: String,
    /// Its qualifier: where the name came from.
    pub name_source: NameSource,
    /// `awarded`: the request's time.
    pub awarded: String,
    /// `expires`.
    pub expires: Option<String>,
}

impl Grant {
    /// The award as its credential is built from it (§5.1), with the sentence that says
    /// where the name came from.
    #[must_use]
    pub fn award(&self, name_source: Option<String>) -> Award {
        Award {
            item: self.item.clone(),
            achievement: self.achievement.clone(),
            recipient: self.recipient.clone(),
            name: self.name.clone(),
            name_source,
            awarded: self.awarded.clone(),
            expires: self.expires.clone(),
        }
    }
}

/// What an issuer does next with a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Nothing: it is carried out or refused already.
    Done,
    /// Append a `credential/refuse` event with this reason.
    Refuse(Reason),
    /// Sign and upload the credential under the request's award ID, then write the
    /// award whole. Either may find another issuer's already there, which is done.
    Award(Box<Grant>),
    /// Add the `revoked` statement, with the request's time and reason.
    Revoke {
        /// The award's item ID.
        award: String,
        /// `revoked`: the request's time.
        at: String,
        /// Its qualifier.
        reason: String,
    },
}

/// The next step for an `award` request (25 §4.3). What already names the request is
/// looked at first, so a request once carried out stays so whatever has changed since.
/// A request that is not an award's is answered [`Step::Done`].
#[must_use]
pub fn award(request: &Request, facts: &AwardFacts) -> Step {
    let Act::Award {
        award: item,
        name,
        name_source,
        expires,
        ..
    } = &request.act
    else {
        return Step::Done;
    };
    if facts.outcome.is_some() {
        return Step::Done;
    }
    if !facts.entitled {
        return Step::Refuse(Reason::NotEntitled);
    }
    let Some(holder) = facts.holder.as_ref().filter(|h| !h.vanished) else {
        return Step::Refuse(Reason::Recipient);
    };
    if let Some(required) = &facts.required_link
        && !holder.links.iter().any(|l| &l.issuer == required)
    {
        return Step::Refuse(Reason::LinkRequired);
    }
    let Some(achievement) = &facts.achievement else {
        return Step::Refuse(Reason::Achievement);
    };
    let known = match name_source {
        NameSource::Issuer(issuer) => holder
            .links
            .iter()
            .any(|l| &l.issuer == issuer && l.display_name.as_ref() == Some(name)),
        NameSource::Holder => holder.own_name.as_ref() == Some(name),
    };
    if !known {
        return Step::Refuse(Reason::Name);
    }
    Step::Award(Box::new(Grant {
        item: item.clone(),
        request: request.id.clone(),
        achievement: achievement.clone(),
        recipient: holder.account.clone(),
        name: name.clone(),
        name_source: name_source.clone(),
        awarded: request.at.clone(),
        expires: expires.clone(),
    }))
}

/// The next step for a `revoke` request (25 §4.3). An award already revoked is done,
/// since a `revoked` statement is added only where none exists.
#[must_use]
pub fn revoke(request: &Request, facts: &RevokeFacts) -> Step {
    let Act::Revoke { award, reason } = &request.act else {
        return Step::Done;
    };
    if facts.refused {
        return Step::Done;
    }
    if !facts.entitled {
        return Step::Refuse(Reason::NotEntitled);
    }
    match facts.award {
        None => Step::Refuse(Reason::Award),
        Some(Standing::Revoked) => Step::Done,
        Some(Standing::Stands) => Step::Revoke {
            award: award.clone(),
            at: request.at.clone(),
            reason: reason.clone(),
        },
    }
}
