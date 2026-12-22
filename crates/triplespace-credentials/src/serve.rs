//! A stored document, bound to the route that serves it (0128 §2; 25 §5.4, §6).
//!
//! A registry serves two documents it did not build: an award's credential and a status
//! list, each the bytes an issuer signed and uploaded. [`ServedCredential`] and
//! [`ServedStatusList`] are those bytes once checked, and nothing else makes one, so a
//! route that holds one holds a document that is the kind its route serves, is named by
//! the route's own IRI, carries a proof by an issuer's key, and, for a credential, names
//! the status entry its award's ID gives, and, for a list, is not older than a version
//! already stored.
//!
//! The crate is pure, so what the check needs from a store is passed in: the standing of
//! a proof's key ([`Check::key_of`]), which the caller reads for the key IDs
//! [`proof_key_ids`] lists, and the reading of a time ([`Check::time_of`]).

use ed25519_dalek::VerifyingKey;
use serde_json::{Map, Value};

use crate::badge::Registry;
use crate::contexts::Contexts;
use crate::status::Position;

/// The kind of credential `GET /credential/{id}` serves.
pub const AWARD: &str = "OpenBadgeCredential";
/// The kind `GET /credential/status/{n}` serves.
pub const STATUS_LIST: &str = "BitstringStatusListCredential";

/// What a document is checked against.
#[derive(Clone, Copy)]
pub struct Check<'a> {
    /// The registry under each base its routes answer at (18 §3): a document's IRIs name
    /// any one of them.
    pub registries: &'a [Registry<'a>],
    /// The contexts a document may name.
    pub contexts: &'a Contexts,
    /// The public key of the signing key with this ID, where the key is this registry's,
    /// was in force at the time the proof gives as `created` (the second argument, as
    /// written) and its account is an issuer now (25 §6). `Err` says why not.
    pub key_of: &'a dyn Fn(&str, &str) -> Result<VerifyingKey, String>,
    /// An `xsd:dateTime` in µs since the epoch, or `None` where it is not a time.
    pub time_of: &'a dyn Fn(&str) -> Option<u64>,
}

impl std::fmt::Debug for Check<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Check")
            .field("registries", &self.registries)
            .finish_non_exhaustive()
    }
}

/// Why a stored document is not served.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refused {
    /// The bytes are not a JSON object.
    #[error("it is not a JSON object")]
    NotAnObject,
    /// It is not the kind of credential the route serves.
    #[error("it is not a {0}")]
    Kind(&'static str),
    /// Its `id` is not the route's own IRI.
    #[error("its id is not {0}")]
    Id(String),
    /// A credential's `credentialStatus` is not the entry its award's ID gives.
    #[error("its credentialStatus is not entry {index} of list {list}")]
    Status {
        /// The list the award's ID gives.
        list: u64,
        /// The position in it.
        index: u32,
    },
    /// The award's ID is not a local item's, so it has no status entry.
    #[error("{0} is not a local item's ID")]
    NotAnItem(String),
    /// No proof of it verifies under an issuer's key; the reason is the last proof's.
    #[error("{0}")]
    Proof(String),
    /// A status list's `validFrom` is not a time.
    #[error("its validFrom is not a time")]
    ValidFrom,
    /// Another stored version of the list was signed later.
    #[error("another stored version of it was signed later")]
    RolledBack,
}

fn object(bytes: &[u8]) -> Result<Map<String, Value>, Refused> {
    match serde_json::from_slice::<Value>(bytes) {
        Ok(Value::Object(doc)) => Ok(doc),
        _ => Err(Refused::NotAnObject),
    }
}

fn proofs(doc: &Map<String, Value>) -> Vec<Value> {
    match doc.get("proof") {
        Some(Value::Array(list)) => list.clone(),
        Some(one) => vec![one.clone()],
        None => Vec::new(),
    }
}

/// The ID of the key a proof names, where its `verificationMethod` is the IRI
/// [`Registry::key`] builds for it under one of the registry's bases, and nothing that
/// merely ends like one.
fn key_id<'p>(proof: &'p Value, registries: &[Registry<'_>]) -> Option<&'p str> {
    let method = proof.get("verificationMethod")?.as_str()?;
    registries.iter().find_map(|registry| {
        let id = method.strip_prefix(registry.key("").as_str())?;
        let plain = !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric());
        plain.then_some(id)
    })
}

/// The IDs of the keys a stored document's proofs name, for the caller to read their
/// standing before the check ([`Check::key_of`]). Empty for bytes that are no document.
#[must_use]
pub fn proof_key_ids(stored: &[u8], registries: &[Registry<'_>]) -> Vec<String> {
    let Ok(doc) = object(stored) else {
        return Vec::new();
    };
    let mut ids: Vec<String> = proofs(&doc)
        .iter()
        .filter_map(|proof| key_id(proof, registries))
        .map(str::to_owned)
        .collect();
    ids.sort();
    ids.dedup();
    ids
}

/// Check 2 (25 §5.4): the document is a credential of `kind` whose `id` is the route's
/// IRI under one of the registry's bases.
fn bound(doc: &Map<String, Value>, kind: &'static str, routes: &[String]) -> Result<(), Refused> {
    let is_kind = match doc.get("type") {
        Some(Value::String(one)) => one == kind,
        Some(Value::Array(list)) => list.iter().any(|t| t.as_str() == Some(kind)),
        _ => false,
    };
    if !is_kind {
        return Err(Refused::Kind(kind));
    }
    let id = doc.get("id").and_then(Value::as_str);
    if !routes.iter().any(|route| Some(route.as_str()) == id) {
        return Err(Refused::Id(routes.join(" or ")));
    }
    Ok(())
}

/// Check 1 (25 §5.4, §6): one of the document's proofs verifies under the key it names,
/// an issuer's key in force when the proof says it was made. Each proof is tried alone,
/// so that the key that verifies is the one whose standing was checked.
fn proved(doc: &Map<String, Value>, check: &Check<'_>) -> Result<(), Refused> {
    let mut why = "it has no proof".to_owned();
    for proof in proofs(doc) {
        let Some(id) = key_id(&proof, check.registries) else {
            why = "its proof names no key of this registry".into();
            continue;
        };
        let Some(created) = proof.get("created").and_then(Value::as_str) else {
            why = "its proof's created is not a time".into();
            continue;
        };
        let key = match (check.key_of)(id, created) {
            Ok(key) => key,
            Err(e) => {
                why = e;
                continue;
            }
        };
        let mut one = doc.clone();
        one.insert("proof".into(), proof);
        match crate::proof::verify(&Value::Object(one), check.contexts, |_| Some(key)) {
            Ok(_) => return Ok(()),
            Err(e) => why = e.to_string(),
        }
    }
    Err(Refused::Proof(why))
}

/// Checks 1 and 2 for one document of `kind` at `routes`.
fn checked(
    stored: &[u8],
    kind: &'static str,
    routes: &[String],
    check: &Check<'_>,
) -> Result<Map<String, Value>, Refused> {
    let doc = object(stored)?;
    bound(&doc, kind, routes)?;
    proved(&doc, check)?;
    Ok(doc)
}

/// Whether `status` is the entry `position` gives under one of the registry's bases: the
/// list, the index in it, and revocation as its purpose (25 §5.1).
fn names_entry(status: &Value, position: Position, registries: &[Registry<'_>]) -> bool {
    registries.iter().any(|registry| {
        let want = position.entry(registry);
        [
            "id",
            "type",
            "statusPurpose",
            "statusListIndex",
            "statusListCredential",
        ]
        .iter()
        .all(|field| status.get(field).is_some() && status.get(field) == want.get(field))
    })
}

/// An award's credential, checked as the document of `GET /credential/{award}`
/// (0128 §2; 25 §5.4). Its fields are private and [`ServedCredential::check`] is its only
/// maker, so a route that holds one serves the document of that route.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServedCredential {
    bytes: Vec<u8>,
    document: Value,
}

impl ServedCredential {
    /// The stored bytes as the credential of `award`, where they pass every check of
    /// 25 §5.4: an `OpenBadgeCredential` with a proof by an issuer's key, whose `id` is
    /// the award's route and whose `credentialStatus` names the list and the position the
    /// award's ID gives.
    ///
    /// # Errors
    ///
    /// The first check that fails.
    pub fn check(award: &str, stored: Vec<u8>, check: &Check<'_>) -> Result<Self, Refused> {
        let position =
            Position::of_award(award).ok_or_else(|| Refused::NotAnItem(award.to_owned()))?;
        let routes: Vec<String> = check
            .registries
            .iter()
            .map(|registry| registry.credential(award))
            .collect();
        let doc = checked(&stored, AWARD, &routes, check)?;
        // One entry, or a list with the award's among them: a credential may carry other
        // status entries, and must carry this one.
        let named = match doc.get("credentialStatus") {
            Some(Value::Array(list)) => list
                .iter()
                .any(|entry| names_entry(entry, position, check.registries)),
            Some(one) => names_entry(one, position, check.registries),
            None => false,
        };
        if !named {
            return Err(Refused::Status {
                list: position.list,
                index: position.index,
            });
        }
        Ok(Self {
            bytes: stored,
            document: Value::Object(doc),
        })
    }

    /// The bytes the issuer signed.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// The same, owned.
    #[must_use]
    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }

    /// The document, parsed from those bytes.
    #[must_use]
    pub fn document(&self) -> &Value {
        &self.document
    }
}

/// A status list, checked as the document of `GET /credential/status/{n}` (0128 §2;
/// 25 §5.4). Its fields are private and [`ServedStatusList::check`] is its only maker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServedStatusList {
    bytes: Vec<u8>,
    valid_from: u64,
}

impl ServedStatusList {
    /// The stored bytes as status list `list`, where they pass every check of 25 §5.4: a
    /// `BitstringStatusListCredential` with a proof by an issuer's key, whose `id` is the
    /// list's route, and than which no other stored version of the list's file, `others`,
    /// that passes the same checks has a later `validFrom`. Only a version that claims a
    /// later time is verified, so a list signed again in order costs no proof check.
    ///
    /// # Errors
    ///
    /// The first check that fails.
    pub fn check<'b>(
        list: u64,
        stored: Vec<u8>,
        others: impl IntoIterator<Item = &'b [u8]>,
        check: &Check<'_>,
    ) -> Result<Self, Refused> {
        let routes: Vec<String> = check
            .registries
            .iter()
            .map(|registry| registry.status_list(list))
            .collect();
        let doc = checked(&stored, STATUS_LIST, &routes, check)?;
        let valid_from = |doc: &Map<String, Value>| {
            doc.get("validFrom")
                .and_then(Value::as_str)
                .and_then(check.time_of)
        };
        let newest = valid_from(&doc).ok_or(Refused::ValidFrom)?;
        for other in others {
            let later = object(other)
                .ok()
                .and_then(|doc| valid_from(&doc))
                .is_some_and(|t| t > newest);
            if later && checked(other, STATUS_LIST, &routes, check).is_ok() {
                return Err(Refused::RolledBack);
            }
        }
        Ok(Self {
            bytes: stored,
            valid_from: newest,
        })
    }

    /// The bytes the issuer signed.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// The same, owned.
    #[must_use]
    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }

    /// When the list says it was signed, in µs since the epoch.
    #[must_use]
    pub fn valid_from(&self) -> u64 {
        self.valid_from
    }
}
