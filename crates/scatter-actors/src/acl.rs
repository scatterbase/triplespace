//! ACLs, enclosure and read evaluation (0016 §4; 0023 §1–3; 0039 §10; 0056 §2–6).
//!
//! An ACL attaches a restriction to a **target**, named by identifier: for each
//! permission it restricts, the group whose members may still perform it, until an
//! expiry. Evaluation is conjunctive: to perform action *A* on target *T*, a principal
//! holds the permission for *A* after blocks ([`mod@crate::evaluate`]) **and** satisfies every
//! ACL that restricts *A* on *T* or on a target enclosing *T*. Nothing loosens.
//!
//! What encloses what is data the caller already has (the tenant, the graph, the
//! namespace, the sets a target is in, the page, the entity, the property of a snak, the
//! hash of a file version), so this module takes the ACLs **along the enclosure chain**
//! as a slice and evaluates them; it does not look anything up.
//!
//! A `read` restriction is of one of two kinds (0056 §2): **moderation**, the target was
//! removed and outsiders see a notice; **confidential**, the target exists for a group
//! and is absent for everyone else. [`read_decision`] tells the three outcomes apart, and
//! [`visibility`] computes the set of groups a reader must be in, which caches, search
//! documents and derived outputs key on (0056 §6–8).

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::evaluate::Effective;
use crate::key::ActorKey;
use crate::time::Timestamp;

/// The permission every read evaluation is about.
pub const READ: &str = "read";

/// What an ACL is attached to (0016 §4; 0023 §2; 0039 §10; 0056 §3).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Target {
    /// Writing records to a graph: `acl:graph:{name}`.
    Graph(String),
    /// Every page and entity in a namespace: `acl:namespace:{number}`.
    Namespace(i64),
    /// One document page (threads included) and its subpages: `acl:page:{page id}`.
    Page(u64),
    /// One entity: `acl:entity:{id}`.
    Entity(String),
    /// One statement, by GUID: `acl:statement:{guid}`.
    Statement(String),
    /// Every snak using a property: `acl:property:{id}`.
    Property(String),
    /// The parts of one record: `acl:record:{partition}:{offset}`.
    Record {
        /// The partition ID.
        partition: u64,
        /// The record's offset.
        offset: u64,
    },
    /// An actor's name: `acl:actor:{key}`.
    Actor(ActorKey),
    /// Every file version with a hash, at instance scope: `acl:blob:{takedown id}`.
    Blob(u64),
    /// Everything in a tenant: `acl:tenant:{slug}`.
    Tenant(String),
    /// The members of a set: `acl:set:{id}`.
    Set(u64),
}

impl Target {
    /// The record key, `acl:{kind}:{id}`.
    #[must_use]
    pub fn key(&self) -> String {
        match self {
            Self::Graph(g) => format!("acl:graph:{g}"),
            Self::Namespace(n) => format!("acl:namespace:{n}"),
            Self::Page(p) => format!("acl:page:{p}"),
            Self::Entity(e) => format!("acl:entity:{e}"),
            Self::Statement(s) => format!("acl:statement:{s}"),
            Self::Property(p) => format!("acl:property:{p}"),
            Self::Record { partition, offset } => format!("acl:record:{partition}:{offset}"),
            Self::Actor(a) => format!("acl:actor:{a}"),
            Self::Blob(t) => format!("acl:blob:{t}"),
            Self::Tenant(t) => format!("acl:tenant:{t}"),
            Self::Set(s) => format!("acl:set:{s}"),
        }
    }

    /// Parses a record key.
    pub fn parse(key: &str) -> Result<Self, TargetError> {
        let bad = || TargetError(key.to_string());
        let rest = key.strip_prefix("acl:").ok_or_else(bad)?;
        let (kind, id) = rest.split_once(':').ok_or_else(bad)?;
        if id.is_empty() {
            return Err(bad());
        }
        let num = |s: &str| s.parse::<u64>().map_err(|_| bad());
        Ok(match kind {
            "graph" => Self::Graph(id.to_string()),
            "namespace" => Self::Namespace(id.parse().map_err(|_| bad())?),
            "page" => Self::Page(num(id)?),
            "entity" => Self::Entity(id.to_string()),
            "statement" => Self::Statement(id.to_string()),
            "property" => Self::Property(id.to_string()),
            "record" => {
                let (p, o) = id.split_once(':').ok_or_else(bad)?;
                Self::Record {
                    partition: num(p)?,
                    offset: num(o)?,
                }
            }
            "actor" => Self::Actor(ActorKey::parse(id).map_err(|_| bad())?),
            "blob" => Self::Blob(num(id)?),
            "tenant" => Self::Tenant(id.to_string()),
            "set" => Self::Set(num(id)?),
            _ => return Err(bad()),
        })
    }

    /// The kind, as `view.acl.target_kind` spells it.
    #[must_use]
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::Graph(_) => "graph",
            Self::Namespace(_) => "namespace",
            Self::Page(_) => "page",
            Self::Entity(_) => "entity",
            Self::Statement(_) => "statement",
            Self::Property(_) => "property",
            Self::Record { .. } => "record",
            Self::Actor(_) => "actor",
            Self::Blob(_) => "blob",
            Self::Tenant(_) => "tenant",
            Self::Set(_) => "set",
        }
    }

    /// Which partition the ACL record goes to (0023 §3): a graph or tenant target's to
    /// the tenant `config`, a blob's to the instance `log`, everything else to the tenant
    /// `log`.
    #[must_use]
    pub const fn partition(&self) -> AclPartition {
        match self {
            Self::Graph(_) | Self::Tenant(_) => AclPartition::TenantConfig,
            Self::Blob(_) => AclPartition::InstanceLog,
            _ => AclPartition::TenantLog,
        }
    }

    /// The right that sets or changes a non-`read` restriction on this target (0016 §4).
    #[must_use]
    pub const fn protecting_right(&self) -> &'static str {
        match self {
            Self::Graph(_) | Self::Tenant(_) => "ts-config",
            Self::Blob(_) => "ts-takedown",
            _ => "protect",
        }
    }
}

/// Why a string is not a target key.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{0}` is not an ACL target key")]
pub struct TargetError(pub String);

impl std::fmt::Display for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.key())
    }
}

impl Serialize for Target {
    /// As its key, `acl:{kind}:{id}`.
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.key())
    }
}

impl<'de> Deserialize<'de> for Target {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = std::borrow::Cow::<str>::deserialize(d)?;
        Self::parse(&s).map_err(serde::de::Error::custom)
    }
}

/// Where an ACL record is appended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AclPartition {
    /// The tenant's `config`: configuration, exported publicly.
    TenantConfig,
    /// The tenant's `log`: moderation, internal.
    TenantLog,
    /// The instance's `log`: takedowns.
    InstanceLog,
}

/// The two kinds of `read` restriction (0056 §2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReadKind {
    /// The target was removed: deleted, hidden, suppressed; outsiders see a notice.
    Moderation,
    /// The target exists for its group and is absent for everyone else.
    Confidential,
}

/// Who may still perform a restricted permission, until when.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Restriction {
    /// The group; `None` restricts to nobody (a takedown, 0039 §10).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// When the restriction lapses; absent means until retired.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires: Option<Timestamp>,
}

impl Restriction {
    /// Restricted to a group.
    #[must_use]
    pub fn to_group(group: &str, expires: Option<Timestamp>) -> Self {
        Self {
            group: Some(group.to_string()),
            expires,
        }
    }

    /// Restricted to nobody.
    #[must_use]
    pub const fn to_nobody() -> Self {
        Self {
            group: None,
            expires: None,
        }
    }

    /// Whether the restriction is in force at `at`.
    #[must_use]
    pub fn active_at(&self, at: Timestamp) -> bool {
        self.expires.is_none_or(|e| at < e)
    }
}

/// A member of a set (0056 §3).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "lowercase")]
pub enum SetMember {
    /// A page, with its subpages (threads are pages).
    Page(u64),
    /// An entity.
    Entity(String),
}

/// The content part of a `scatter:v0/acl` record (0023 §3). A record whose content is
/// `null` retires the ACL; that is [`Option<Acl>`], not a field here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Acl {
    /// The target.
    pub target: Target,
    /// For each restricted permission, who may still perform it.
    pub restrictions: BTreeMap<String, Restriction>,
    /// For a `read` restriction, which kind it is. Set by the write path from the right
    /// that authorized the record (`delete`, `deleterevision`, `suppressrevision`,
    /// `hideuser` → moderation; `protect` → confidential), and required whenever `read`
    /// is restricted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_kind: Option<ReadKind>,
    /// For a `record` target: the parts hidden; empty means the whole record.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parts: Vec<String>,
    /// For create-protection: the namespace and title reserved under a page ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reserved: Option<ReservedTitle>,
    /// For a whole-page or whole-entity deletion: the paired talk page went with it; for a
    /// confidential restriction on a page: its talk page and the threads homed there are
    /// under it too (09 §4.4; 0056 A24).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub talk: bool,
    /// While a confidential page is deleted: whether its confidential restriction took the
    /// talk page (`talk` then says whether the deletion did), restored by undeleting.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub confidential_talk: bool,
    /// For a `set` target: its name, shown where the restriction is shown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// For a `set` target: its members.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub members: Vec<SetMember>,
    /// The confidential `read` restriction a deletion keeps (09 §5.2): when a confidential
    /// target is deleted, `restrictions.read` becomes the deletion group and the
    /// confidential group moves here, so that the deleted target is seen by members of
    /// both and stays absent for everyone else. Undeleting moves it back. Only with
    /// `read_kind` moderation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidential: Option<Restriction>,
}

/// A title reserved by create-protection (0023 §2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReservedTitle {
    /// The namespace number.
    pub namespace: i64,
    /// The title.
    pub title: String,
}

/// Why an ACL record is not well formed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum AclError {
    /// `read` is restricted without a kind, or a kind is given without `read`.
    #[error("a `read` restriction needs its kind, and only a `read` restriction has one")]
    ReadKind,
    /// A restriction to nobody on anything but a `blob` target.
    #[error("only a takedown restricts to no group")]
    Nobody,
    /// A blob target restricts something other than `read` and `upload`, or names a group.
    #[error("a takedown restricts `read` and `upload` to nobody and nothing else")]
    Blob,
    /// A confidential restriction on a target that cannot carry one.
    #[error("a {0} target cannot carry a confidential restriction")]
    ConfidentialTarget(&'static str),
    /// `parts`, `reserved`, `talk`, `name` or `members` on the wrong target kind.
    #[error("`{field}` is not a field of a {kind} ACL")]
    Field {
        /// The field.
        field: &'static str,
        /// The target kind.
        kind: &'static str,
    },
    /// An empty record.
    #[error("an ACL restricts at least one permission")]
    Empty,
    /// A set member repeated, or a set containing nothing it may.
    #[error("set members are pages and entities, each once")]
    Members,
    /// The actor is not in the group a confidential restriction names (`ts-locked-out`).
    #[error("ts-locked-out: the actor is not a member of `{0}`")]
    LockedOut(String),
}

impl Acl {
    /// A protection: `edit` and/or `move` restricted to a group.
    #[must_use]
    pub fn protect(
        target: Target,
        permissions: &[&str],
        group: &str,
        expires: Option<Timestamp>,
    ) -> Self {
        Self {
            restrictions: permissions
                .iter()
                .map(|p| ((*p).to_string(), Restriction::to_group(group, expires)))
                .collect(),
            ..Self::empty(target)
        }
    }

    /// A `read` restriction of the given kind.
    #[must_use]
    pub fn read(target: Target, kind: ReadKind, group: &str, expires: Option<Timestamp>) -> Self {
        Self {
            restrictions: [(READ.to_string(), Restriction::to_group(group, expires))].into(),
            read_kind: Some(kind),
            ..Self::empty(target)
        }
    }

    /// A takedown (0039 §10): `read` and `upload` to nobody.
    #[must_use]
    pub fn takedown(takedown_id: u64) -> Self {
        Self {
            restrictions: [
                (READ.to_string(), Restriction::to_nobody()),
                ("upload".to_string(), Restriction::to_nobody()),
            ]
            .into(),
            read_kind: Some(ReadKind::Moderation),
            ..Self::empty(Target::Blob(takedown_id))
        }
    }

    fn empty(target: Target) -> Self {
        Self {
            target,
            restrictions: BTreeMap::new(),
            read_kind: None,
            parts: Vec::new(),
            reserved: None,
            talk: false,
            confidential_talk: false,
            name: None,
            members: Vec::new(),
            confidential: None,
        }
    }

    /// Checks the record's shape (0023 §2–3; 0039 §10; 0056 §3).
    pub fn validate(&self) -> Result<(), AclError> {
        if self.restrictions.is_empty() {
            return Err(AclError::Empty);
        }
        let restricts_read = self.restrictions.contains_key(READ);
        if restricts_read != self.read_kind.is_some() {
            return Err(AclError::ReadKind);
        }
        let kind = self.target.kind();
        if let Target::Blob(_) = self.target {
            let ok = self.restrictions.len() == 2
                && self.restrictions.contains_key(READ)
                && self.restrictions.contains_key("upload")
                && self.restrictions.values().all(|r| r.group.is_none());
            if !ok {
                return Err(AclError::Blob);
            }
        } else if self.restrictions.values().any(|r| r.group.is_none()) {
            return Err(AclError::Nobody);
        }
        if self.confidential.is_some() && self.read_kind != Some(ReadKind::Moderation) {
            return Err(AclError::ReadKind);
        }
        if self.confidential_read().is_some()
            && matches!(
                self.target,
                Target::Graph(_) | Target::Record { .. } | Target::Actor(_) | Target::Blob(_)
            )
        {
            return Err(AclError::ConfidentialTarget(kind));
        }
        if self
            .confidential
            .as_ref()
            .is_some_and(|r| r.group.is_none())
        {
            return Err(AclError::Nobody);
        }
        let field = |field: &'static str| AclError::Field { field, kind };
        if !self.parts.is_empty() && !matches!(self.target, Target::Record { .. }) {
            return Err(field("parts"));
        }
        if self.reserved.is_some() && !matches!(self.target, Target::Page(_)) {
            return Err(field("reserved"));
        }
        if self.talk && !matches!(self.target, Target::Page(_) | Target::Entity(_)) {
            return Err(field("talk"));
        }
        if let Target::Set(_) = self.target {
            let distinct: BTreeSet<&SetMember> = self.members.iter().collect();
            if distinct.len() != self.members.len() {
                return Err(AclError::Members);
            }
        } else {
            if self.name.is_some() {
                return Err(field("name"));
            }
            if !self.members.is_empty() {
                return Err(field("members"));
            }
        }
        Ok(())
    }

    /// The restriction on `permission`, if it is in force at `at`.
    #[must_use]
    pub fn restriction_at(&self, permission: &str, at: Timestamp) -> Option<&Restriction> {
        self.restrictions
            .get(permission)
            .filter(|r| r.active_at(at))
    }

    /// The confidential `read` restriction, in force or not: `restrictions.read` when the
    /// kind is confidential, or the one a deletion keeps in [`Acl::confidential`].
    #[must_use]
    pub fn confidential_read(&self) -> Option<&Restriction> {
        match self.read_kind {
            Some(ReadKind::Confidential) => self.restrictions.get(READ),
            Some(ReadKind::Moderation) => self.confidential.as_ref(),
            None => None,
        }
    }

    /// Every `read` restriction in force at `at`, with its kind, the confidential one
    /// first: one, or two on a deleted confidential target, which a reader must both
    /// satisfy (09 §5.2).
    pub fn read_restrictions_at(
        &self,
        at: Timestamp,
    ) -> impl Iterator<Item = (ReadKind, &Restriction)> {
        let kept = self
            .confidential
            .as_ref()
            .filter(|_| self.read_kind == Some(ReadKind::Moderation));
        let main = self
            .restrictions
            .get(READ)
            .zip(self.read_kind)
            .map(|(r, k)| (k, r));
        kept.map(|r| (ReadKind::Confidential, r))
            .into_iter()
            .chain(main)
            .filter(move |(_, r)| r.active_at(at))
    }

    /// Whether one of this ACL's `read` restrictions leaves its target to `who`: the one
    /// test of a `read` restriction, for a chain ([`read_decision`]), an index, a record's
    /// parts and a name alike. A confidential one, which says who the target is for, asks
    /// the groups alone ([`Effective::reads_in`]). One that hides something, a moderation
    /// restriction or a hidden user's name wherever it is shown, asks also what a block or
    /// the request's credential takes away ([`Effective::reads_hidden`]). One that names no
    /// group leaves the target to nobody.
    // 0126 §2 (A72)
    #[must_use]
    pub fn left_to(&self, kind: ReadKind, restriction: &Restriction, who: &Effective) -> bool {
        // A hidden user's pages are absent, not removed, so their restriction comes here as
        // a confidential one (09 §6.3); an actor's name is restricted only to hide it.
        let hides = kind == ReadKind::Moderation || matches!(self.target, Target::Actor(_));
        restriction.group.as_deref().is_some_and(|g| {
            if hides {
                who.reads_hidden(g)
            } else {
                who.reads_in(g)
            }
        })
    }

    /// The right that sets this ACL (0016 §4; 0023 §1; 0056 §4): `protect` for a
    /// protection or a confidential restriction, the moderation rights for a moderation
    /// `read` restriction by target, `ts-config` for graphs and the tenant, `ts-takedown`
    /// for a blob. `suppress_group` is the site's suppression group.
    #[must_use]
    pub fn required_right(&self, suppress_group: &str) -> &'static str {
        match (self.read_kind, &self.target) {
            (Some(ReadKind::Moderation), Target::Blob(_)) => "ts-takedown",
            (Some(ReadKind::Moderation), Target::Actor(_)) => "hideuser",
            (Some(ReadKind::Moderation), t) => {
                let suppressed = self
                    .restrictions
                    .get(READ)
                    .is_some_and(|r| r.group.as_deref() == Some(suppress_group));
                match t {
                    Target::Record { .. } | Target::Statement(_) | Target::Property(_) => {
                        if suppressed {
                            "suppressrevision"
                        } else {
                            "deleterevision"
                        }
                    }
                    _ => {
                        if suppressed {
                            "suppressrevision"
                        } else {
                            "delete"
                        }
                    }
                }
            }
            _ => self.target.protecting_right(),
        }
    }

    /// The lock-out check of 0056 §4: a confidential `read` restriction may name only a
    /// group its setter belongs to.
    pub fn check_lock_out(&self, setter: &Effective) -> Result<(), AclError> {
        if let Some(r) = self.confidential_read()
            && let Some(g) = &r.group
            && !setter.in_group(g)
        {
            return Err(AclError::LockedOut(g.clone()));
        }
        Ok(())
    }
}

/// The lock-out check of 09 §4.5 for a write that replaces `old` with `new` (`None`
/// retires): the new ACL's confidential restriction must name a group the setter is in,
/// and a confidential restriction the write changes or removes must name one too, so
/// that nobody outside a group can lift or alter what hides a target from them, whatever
/// rights they hold (0056 A18). A write that keeps the old confidential restriction as it
/// was, such as protecting `edit` on a confidential page, needs nothing more.
pub fn check_lock_out_change(
    old: Option<&Acl>,
    new: Option<&Acl>,
    setter: &Effective,
) -> Result<(), AclError> {
    if let Some(new) = new {
        new.check_lock_out(setter)?;
    }
    let kept = new.and_then(Acl::confidential_read);
    if let Some(r) = old.and_then(Acl::confidential_read)
        && kept != Some(r)
        && let Some(g) = &r.group
        && !setter.in_group(g)
    {
        return Err(AclError::LockedOut(g.clone()));
    }
    Ok(())
}

/// The current ACL of a target from its records in log order: the latest wins, and a
/// `null` content retires it.
#[must_use]
pub fn current_acl(records: &[Option<Acl>]) -> Option<&Acl> {
    records.last().and_then(Option::as_ref)
}

/// Why an action is refused (`permissiondenied` names the permission; an ACL refusal
/// names the target and group).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Denied {
    /// The principal does not hold the permission.
    #[error("permissiondenied: `{0}`")]
    Permission(String),
    /// An ACL restricts the action to a group the principal is not in.
    #[error("`{permission}` on `{target}` is restricted to `{group}`")]
    Restricted {
        /// The permission.
        permission: String,
        /// The target whose ACL refused.
        target: String,
        /// The group it is restricted to.
        group: String,
    },
    /// An ACL restricts the action to nobody.
    #[error("`{permission}` on `{target}` is restricted to nobody")]
    Nobody {
        /// The permission.
        permission: String,
        /// The target.
        target: String,
    },
    /// The request's credential lacks `editprotected` and an ACL restricts the action.
    #[error("`{0}` is restricted and the credential has no `editprotected` grant")]
    EditProtected(String),
}

/// Evaluates action `permission` for a principal against the ACLs along the enclosure
/// chain of the target, at `at` (0016 §4). `chain` is every current ACL on the target and
/// on each target enclosing it, in any order.
pub fn check<'a>(
    permission: &str,
    effective: &Effective,
    chain: impl IntoIterator<Item = &'a Acl>,
    at: Timestamp,
) -> Result<(), Denied> {
    check_on(permission, effective, &[], chain, at)
}

/// [`check`] for a target that `enclosing` namespaces and sets enclose (the target
/// itself among them when it is one), so that a permission a scoped group grants counts
/// there (09 §3.4). A `read` restriction is passed by those [`Acl::left_to`] leaves its
/// target to, a member of the group or of a group that includes it; every other restriction
/// by members alone (09 §3.2).
pub fn check_on<'a>(
    permission: &str,
    effective: &Effective,
    enclosing: &[Target],
    chain: impl IntoIterator<Item = &'a Acl>,
    at: Timestamp,
) -> Result<(), Denied> {
    if !effective.holds_on(permission, enclosing) {
        return Err(Denied::Permission(permission.to_string()));
    }
    let mut restricted = false;
    for acl in chain {
        let kept = (permission == READ)
            .then(|| acl.confidential.as_ref().filter(|r| r.active_at(at)))
            .flatten();
        let kind = acl.read_kind.unwrap_or(ReadKind::Confidential);
        let main = acl.restriction_at(permission, at).map(|r| (kind, r));
        for (kind, r) in main
            .into_iter()
            .chain(kept.map(|r| (ReadKind::Confidential, r)))
        {
            restricted = true;
            let passes = |g: &str| {
                if permission == READ {
                    acl.left_to(kind, r, effective)
                } else {
                    effective.in_group(g)
                }
            };
            match &r.group {
                None => {
                    return Err(Denied::Nobody {
                        permission: permission.to_string(),
                        target: acl.target.key(),
                    });
                }
                Some(g) if !passes(g) => {
                    return Err(Denied::Restricted {
                        permission: permission.to_string(),
                        target: acl.target.key(),
                        group: g.clone(),
                    });
                }
                Some(_) => {}
            }
        }
    }
    if restricted && permission != READ && !effective.edit_protected {
        return Err(Denied::EditProtected(permission.to_string()));
    }
    Ok(())
}

/// The visibility of a target (0056 §2): the groups a reader must all be in, from every
/// `read` restriction along the enclosure chain; `nobody` when one restricts to no group.
/// Public is the empty set.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Visibility {
    /// The groups, sorted; empty means public.
    pub groups: BTreeSet<String>,
    /// Restricted to nobody: a taken-down file version.
    pub nobody: bool,
}

impl Visibility {
    /// Whether every principal may read.
    #[must_use]
    pub fn is_public(&self) -> bool {
        self.groups.is_empty() && !self.nobody
    }

    /// Whether a principal that holds `read` satisfies this visibility by its groups, which
    /// is all a set of groups can say: whether a target hidden for one of them is left to
    /// the principal is decided on its chain ([`read_decision`]).
    #[must_use]
    pub fn satisfied_by(&self, effective: &Effective) -> bool {
        !self.nobody && self.groups.iter().all(|g| effective.reads_in(g))
    }

    /// The `{vis}` cache-key segment of 0056 §7 before hashing: the sorted group names
    /// joined with `,`, `-` for public, `!` for nobody.
    #[must_use]
    pub fn key(&self) -> String {
        if self.nobody {
            "!".to_string()
        } else if self.groups.is_empty() {
            "-".to_string()
        } else {
            self.groups.iter().cloned().collect::<Vec<_>>().join(",")
        }
    }

    /// The union of two visibilities: what an output derived from both carries (0056 §6,
    /// Rule 1).
    #[must_use]
    pub fn union(&self, other: &Self) -> Self {
        Self {
            groups: self.groups.union(&other.groups).cloned().collect(),
            nobody: self.nobody || other.nobody,
        }
    }
}

/// The visibility of a target from the ACLs along its enclosure chain.
#[must_use]
pub fn visibility<'a>(chain: impl IntoIterator<Item = &'a Acl>, at: Timestamp) -> Visibility {
    let mut v = Visibility::default();
    for acl in chain {
        for (_, r) in acl.read_restrictions_at(at) {
            match &r.group {
                None => v.nobody = true,
                Some(g) => {
                    v.groups.insert(g.clone());
                }
            }
        }
    }
    v
}

/// The outcome of a read (0056 §5; 0023 §1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadDecision {
    /// Served.
    Readable,
    /// Withheld by a moderation restriction: the target is shown as deleted, hidden or
    /// suppressed, with MediaWiki's notice; the first refusing target is named.
    Removed {
        /// The target whose restriction refused.
        target: String,
    },
    /// Withheld by a confidential restriction: answered as a target that does not exist.
    Absent,
}

/// Decides a read against the ACLs along the enclosure chain: a confidential refusal
/// anywhere makes the target absent, which takes precedence over a moderation notice so
/// that a notice never reveals a confidential target; otherwise a moderation refusal
/// shows the notice; otherwise the target is readable. A principal without `read` reads
/// nothing: every target is absent for it, a removed one too, since a notice says that
/// the target exists.
#[must_use]
pub fn read_decision<'a>(
    effective: &Effective,
    chain: impl IntoIterator<Item = &'a Acl>,
    at: Timestamp,
) -> ReadDecision {
    if !effective.holds(READ) {
        return ReadDecision::Absent;
    }
    let mut removed: Option<String> = None;
    for acl in chain {
        for (kind, r) in acl.read_restrictions_at(at) {
            if acl.left_to(kind, r, effective) {
                continue;
            }
            match kind {
                ReadKind::Confidential => return ReadDecision::Absent,
                ReadKind::Moderation => removed.get_or_insert_with(|| acl.target.key()),
            };
        }
    }
    match removed {
        Some(target) => ReadDecision::Removed { target },
        None => ReadDecision::Readable,
    }
}

/// The include rule of 0056 §6 (Rule 2): a page *A* may include a target *B* only if
/// every reader of *A* could read *B* anyway, `groups(B) ⊆ groups(A)`, and *B* is not
/// restricted to nobody.
#[must_use]
pub fn may_include(container: &Visibility, included: &Visibility) -> bool {
    !included.nobody && included.groups.is_subset(&container.groups)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::evaluate::{Principal, evaluate};
    use crate::grant::GrantRegistry;
    use crate::group::GroupRegistry;

    fn eff(groups: &[&str]) -> Effective {
        evaluate(
            &Principal::registered(groups.iter().map(|s| (*s).to_string())),
            GroupRegistry::default_registry(),
            GrantRegistry::default_registry(),
        )
    }

    const NOW: Timestamp = Timestamp(1000);

    #[test]
    fn target_keys_round_trip() {
        let targets = [
            Target::Graph("mirror/wikidata".into()),
            Target::Namespace(120),
            Target::Page(7),
            Target::Entity("Q5".into()),
            Target::Statement("Q8$C13E7A23-11E7-4C91-A799-3D1806B65444".into()),
            Target::Property("P31".into()),
            Target::Record {
                partition: 3,
                offset: 99,
            },
            Target::Actor(ActorKey::local(42)),
            Target::Blob(123),
            Target::Tenant("librarybase".into()),
            Target::Set(8),
        ];
        for t in targets {
            assert_eq!(Target::parse(&t.key()).unwrap(), t, "{}", t.key());
        }
        assert_eq!(Target::Page(7).key(), "acl:page:7");
        assert_eq!(
            Target::Record {
                partition: 3,
                offset: 99
            }
            .key(),
            "acl:record:3:99"
        );
        for bad in [
            "acl:page:",
            "page:7",
            "acl:page:x",
            "acl:record:3",
            "acl:what:1",
            "acl:actor:nocolon",
        ] {
            assert!(Target::parse(bad).is_err(), "{bad}");
        }
        assert_eq!(Target::Blob(1).partition(), AclPartition::InstanceLog);
        assert_eq!(
            Target::Graph("x".into()).partition(),
            AclPartition::TenantConfig
        );
        assert_eq!(Target::Page(1).partition(), AclPartition::TenantLog);
    }

    #[test]
    fn conjunctive_evaluation_over_the_chain() {
        let ns = Acl::protect(Target::Namespace(0), &["edit"], "autoconfirmed", None);
        let page = Acl::protect(
            Target::Page(1),
            &["edit", "move"],
            "sysop",
            Some(Timestamp(2000)),
        );
        let chain = [&ns, &page];
        // Conjunction: sysop alone is not autoconfirmed by membership, so the namespace
        // ACL refuses; both groups are needed.
        assert!(matches!(
            check("edit", &eff(&["sysop"]), chain, NOW),
            Err(Denied::Restricted { ref group, .. }) if group == "autoconfirmed"
        ));
        let both = {
            let mut p = Principal::registered(["sysop".to_string()]);
            p.autoconfirmed = true;
            evaluate(
                &p,
                GroupRegistry::default_registry(),
                GrantRegistry::default_registry(),
            )
        };
        assert!(check("edit", &both, chain, NOW).is_ok());
        let confirmed = {
            let mut p = Principal::registered([]);
            p.autoconfirmed = true;
            evaluate(
                &p,
                GroupRegistry::default_registry(),
                GrantRegistry::default_registry(),
            )
        };
        assert!(matches!(
            check("edit", &confirmed, chain, NOW),
            Err(Denied::Restricted { ref group, .. }) if group == "sysop"
        ));
        // After the page protection expires, autoconfirmed suffices.
        assert!(check("edit", &confirmed, chain, Timestamp(2000)).is_ok());
        // Without the permission at all, the ACLs are not even consulted.
        assert!(matches!(
            check("delete", &confirmed, chain, NOW),
            Err(Denied::Permission(p)) if p == "delete"
        ));
        // A takedown restricts to nobody, whoever asks.
        let td = Acl::takedown(5);
        assert!(matches!(
            check("read", &eff(&["owner"]), [&td], NOW),
            Err(Denied::Nobody { .. })
        ));
        // A credential needs editprotected to make an edit an ACL admits (0024 §4).
        let bot = evaluate(
            &Principal {
                kind: Some(crate::actor::ActorKind::Bot),
                groups: ["sysop".to_string()].into(),
                autoconfirmed: true,
                credential: Some(crate::evaluate::Credential {
                    grants: ["editentity".to_string()].into(),
                }),
                ..Principal::default()
            },
            GroupRegistry::default_registry(),
            GrantRegistry::default_registry(),
        );
        assert!(matches!(
            check("edit", &bot, chain, NOW),
            Err(Denied::EditProtected(_))
        ));
        assert!(check("edit", &bot, [], NOW).is_ok(), "unrestricted: fine");
    }

    #[test]
    fn visibility_and_read_decisions() {
        let public = visibility([], NOW);
        assert!(public.is_public());
        assert_eq!(public.key(), "-");
        let tenant = Acl::read(
            Target::Tenant("t".into()),
            ReadKind::Confidential,
            "user",
            None,
        );
        let set = Acl::read(Target::Set(1), ReadKind::Confidential, "board", None);
        let deleted = Acl::read(Target::Page(9), ReadKind::Moderation, "sysop", None);
        let v = visibility([&tenant, &set], NOW);
        assert_eq!(v.key(), "board,user");
        assert!(v.satisfied_by(&eff(&["board"])), "user is implicit");
        assert!(!v.satisfied_by(&eff(&[])));
        assert!(
            v.satisfied_by(&eff(&["owner"])),
            "owner reads everything by definition (0016 A37)"
        );
        assert!(v.satisfied_by(&eff(&["read-all"])));
        let suppressed = Acl::read(Target::Page(8), ReadKind::Moderation, "suppress", None);
        for who in ["owner", "read-all"] {
            assert!(
                !visibility([&suppressed], NOW).satisfied_by(&eff(&[who])),
                "\"*\" leaves out the suppression group"
            );
        }
        // Inclusion is for reading only: no other restriction, no lock-out.
        let protected = Acl::protect(Target::Page(7), &["edit"], "board", None);
        assert!(matches!(
            check(
                "edit",
                &eff(&["read-all", "autoconfirmed"]),
                [&protected],
                NOW
            ),
            Err(Denied::Permission(_) | Denied::Restricted { .. })
        ));
        assert!(matches!(
            check("edit", &eff(&["owner"]), [&protected], NOW),
            Err(Denied::Restricted { .. })
        ));
        assert!(set.check_lock_out(&eff(&["owner"])).is_err());
        // Decisions.
        assert_eq!(read_decision(&eff(&[]), [], NOW), ReadDecision::Readable);
        assert_eq!(
            read_decision(&eff(&[]), [&deleted], NOW),
            ReadDecision::Removed {
                target: "acl:page:9".into()
            }
        );
        assert_eq!(
            read_decision(&eff(&["sysop"]), [&deleted], NOW),
            ReadDecision::Readable
        );
        // 09 §9.2 (0118 §3): a principal that holds no `read` reads nothing, and is
        // shown no notice either, which would say that the target exists.
        let nothing = Effective::default();
        assert!(!nothing.holds(READ) && eff(&[]).holds(READ));
        for chain in [vec![], vec![&deleted], vec![&set], vec![&deleted, &set]] {
            assert_eq!(read_decision(&nothing, chain, NOW), ReadDecision::Absent);
        }
        assert_eq!(
            read_decision(&eff(&[]), [&deleted, &set], NOW),
            ReadDecision::Absent,
            "absence wins over the notice"
        );
        assert_eq!(
            read_decision(&eff(&["board", "sysop"]), [&deleted, &set], NOW),
            ReadDecision::Readable
        );
        assert_eq!(
            read_decision(&eff(&["board"]), [&deleted, &set], NOW),
            ReadDecision::Removed {
                target: "acl:page:9".into()
            }
        );
        let td = Acl::takedown(1);
        assert_eq!(
            read_decision(&eff(&["owner"]), [&td], NOW),
            ReadDecision::Removed {
                target: "acl:blob:1".into()
            }
        );
        assert!(visibility([&td], NOW).nobody);
        assert_eq!(visibility([&td], NOW).key(), "!");
        // Expired restrictions do not count.
        let temp = Acl::read(
            Target::Page(2),
            ReadKind::Confidential,
            "board",
            Some(Timestamp(500)),
        );
        assert!(visibility([&temp], NOW).is_public());
        // Union, for derived outputs.
        let u = visibility([&tenant], NOW).union(&visibility([&set], NOW));
        assert_eq!(u, v);
    }

    #[test]
    fn include_rule() {
        let a = Visibility {
            groups: ["board".to_string(), "user".to_string()].into(),
            nobody: false,
        };
        let b = Visibility {
            groups: ["user".to_string()].into(),
            nobody: false,
        };
        assert!(
            may_include(&a, &b),
            "a more restricted page includes a less restricted one"
        );
        assert!(
            !may_include(&b, &a),
            "a public-ish page may not include a secret"
        );
        assert!(may_include(&b, &Visibility::default()));
        assert!(!may_include(
            &a,
            &Visibility {
                groups: BTreeSet::new(),
                nobody: true
            }
        ));
    }

    #[test]
    fn required_rights() {
        let r = |a: &Acl| a.required_right("suppress");
        assert_eq!(
            r(&Acl::protect(Target::Page(1), &["edit"], "sysop", None)),
            "protect"
        );
        assert_eq!(
            r(&Acl::read(
                Target::Page(1),
                ReadKind::Confidential,
                "staff",
                None
            )),
            "protect"
        );
        assert_eq!(
            r(&Acl::read(
                Target::Page(1),
                ReadKind::Moderation,
                "sysop",
                None
            )),
            "delete"
        );
        assert_eq!(
            r(&Acl::read(
                Target::Page(1),
                ReadKind::Moderation,
                "suppress",
                None
            )),
            "suppressrevision"
        );
        assert_eq!(
            r(&Acl::read(
                Target::Record {
                    partition: 1,
                    offset: 2
                },
                ReadKind::Moderation,
                "sysop",
                None
            )),
            "deleterevision"
        );
        assert_eq!(
            r(&Acl::read(
                Target::Actor(ActorKey::local(1)),
                ReadKind::Moderation,
                "suppress",
                None
            )),
            "hideuser"
        );
        assert_eq!(
            r(&Acl::read(
                Target::Tenant("t".into()),
                ReadKind::Confidential,
                "user",
                None
            )),
            "ts-config"
        );
        assert_eq!(r(&Acl::takedown(1)), "ts-takedown");
        assert_eq!(
            r(&Acl::protect(
                Target::Graph("local".into()),
                &["edit"],
                "bot",
                None
            )),
            "ts-config"
        );
    }

    #[test]
    fn shapes_are_checked() {
        assert!(Acl::takedown(1).validate().is_ok());
        let mut no_kind = Acl::read(Target::Page(1), ReadKind::Moderation, "sysop", None);
        no_kind.read_kind = None;
        assert!(matches!(no_kind.validate(), Err(AclError::ReadKind)));
        let mut nobody = Acl::protect(Target::Page(1), &["edit"], "sysop", None);
        nobody.restrictions.get_mut("edit").unwrap().group = None;
        assert!(matches!(nobody.validate(), Err(AclError::Nobody)));
        assert!(matches!(
            Acl::read(
                Target::Actor(ActorKey::local(1)),
                ReadKind::Confidential,
                "x",
                None
            )
            .validate(),
            Err(AclError::ConfidentialTarget("actor"))
        ));
        let mut parts_on_page = Acl::read(Target::Page(1), ReadKind::Moderation, "sysop", None);
        parts_on_page.parts = vec!["comment".into()];
        assert!(matches!(
            parts_on_page.validate(),
            Err(AclError::Field { field: "parts", .. })
        ));
        let mut set = Acl::read(Target::Set(1), ReadKind::Confidential, "board", None);
        set.name = Some("Board minutes".into());
        set.members = vec![
            SetMember::Page(1),
            SetMember::Entity("Q5".into()),
            SetMember::Page(1),
        ];
        assert!(matches!(set.validate(), Err(AclError::Members)));
        set.members.pop();
        assert!(set.validate().is_ok());
    }

    #[test]
    fn set_serde_lock_out_and_retirement() {
        let mut set = Acl::read(Target::Set(1), ReadKind::Confidential, "board", None);
        set.name = Some("Board minutes".into());
        set.members = vec![SetMember::Page(1), SetMember::Entity("Q5".into())];
        assert_eq!(
            serde_json::to_string(&set).unwrap(),
            r#"{"target":"acl:set:1","restrictions":{"read":{"group":"board"}},"read_kind":"confidential","name":"Board minutes","members":[{"kind":"page","id":1},{"kind":"entity","id":"Q5"}]}"#
        );
        // Lock-out.
        assert!(set.check_lock_out(&eff(&["board"])).is_ok());
        assert!(
            matches!(set.check_lock_out(&eff(&["sysop", "owner"])), Err(AclError::LockedOut(g)) if g == "board")
        );
        assert!(
            Acl::read(Target::Page(1), ReadKind::Moderation, "sysop", None)
                .check_lock_out(&eff(&[]))
                .is_ok(),
            "moderation has no lock-out"
        );
        // Retirement.
        let records = vec![Some(set.clone()), None];
        assert!(current_acl(&records).is_none());
        let records = vec![None, Some(set.clone())];
        assert_eq!(current_acl(&records), Some(&set));
    }

    /// A confidential page that has been deleted: board's restriction kept beside sysop's.
    fn deleted_confidential() -> Acl {
        let mut a = Acl::read(Target::Page(7), ReadKind::Moderation, "sysop", None);
        a.confidential = Some(Restriction::to_group("board", None));
        a
    }

    #[test]
    fn a_deleted_confidential_page_needs_both_groups_and_stays_absent() {
        let a = deleted_confidential();
        a.validate().unwrap();
        let chain = [a];
        assert_eq!(
            read_decision(&eff(&["board", "sysop"]), &chain, NOW),
            ReadDecision::Readable
        );
        // A board member outside sysop sees the deletion, as for any deleted page.
        assert!(matches!(
            read_decision(&eff(&["board"]), &chain, NOW),
            ReadDecision::Removed { .. }
        ));
        // A sysop outside board, and everyone else, sees nothing at all.
        assert_eq!(
            read_decision(&eff(&["sysop"]), &chain, NOW),
            ReadDecision::Absent
        );
        assert_eq!(read_decision(&eff(&[]), &chain, NOW), ReadDecision::Absent);
        assert_eq!(
            visibility(&chain, NOW).groups,
            ["board", "sysop"].map(String::from).into()
        );
        assert!(check(READ, &eff(&["sysop"]), &chain, NOW).is_err());
        assert_eq!(
            chain[0]
                .confidential_read()
                .and_then(|r| r.group.as_deref()),
            Some("board")
        );
    }

    #[test]
    fn only_a_deletion_keeps_a_confidential_restriction() {
        let mut a = Acl::read(Target::Page(7), ReadKind::Confidential, "board", None);
        a.confidential = Some(Restriction::to_group("staff", None));
        assert_eq!(a.validate(), Err(AclError::ReadKind));
        let mut r = Acl::read(
            Target::Record {
                partition: 3,
                offset: 9,
            },
            ReadKind::Moderation,
            "sysop",
            None,
        );
        r.confidential = Some(Restriction::to_group("board", None));
        assert_eq!(r.validate(), Err(AclError::ConfidentialTarget("record")));
    }

    #[test]
    fn changing_or_lifting_a_confidential_restriction_needs_its_group() {
        let old = Acl::read(Target::Page(7), ReadKind::Confidential, "board", None);
        let outsider = eff(&["sysop"]);
        let member = eff(&["board", "sysop"]);
        // Lifting it.
        assert_eq!(
            check_lock_out_change(Some(&old), None, &outsider),
            Err(AclError::LockedOut("board".into()))
        );
        check_lock_out_change(Some(&old), None, &member).unwrap();
        // Replacing it with a deletion that drops it.
        let dropped = Acl::read(Target::Page(7), ReadKind::Moderation, "sysop", None);
        assert!(check_lock_out_change(Some(&old), Some(&dropped), &outsider).is_err());
        // A deletion that keeps it changes nothing about who may read; an outsider is
        // still refused, by the new ACL's own check.
        let kept = deleted_confidential();
        assert!(check_lock_out_change(Some(&old), Some(&kept), &outsider).is_err());
        check_lock_out_change(Some(&old), Some(&kept), &member).unwrap();
        // Adding `edit` beside it, keeping it as it was.
        let mut edit = old.clone();
        edit.restrictions
            .insert("edit".into(), Restriction::to_group("sysop", None));
        check_lock_out_change(Some(&old), Some(&edit), &member).unwrap();
        // An ordinary protection is nobody's to lock out of.
        let p = Acl::protect(Target::Page(7), &["edit"], "sysop", None);
        check_lock_out_change(Some(&p), None, &outsider).unwrap();
    }

    /// "The restriction names no group. Nobody reads a taken-down version through any
    /// tenant, including the tenant's administrators and its suppressors." — 0039 §10.
    #[test]
    fn a_takedown_names_no_group_and_nothing_else() {
        let td = Acl::takedown(5);
        // Serde shape: no `group` field is serialized for either permission.
        let json = serde_json::to_string(&td).unwrap();
        assert!(json.contains(r#""read":{}"#), "{json}");
        assert!(json.contains(r#""upload":{}"#), "{json}");
        assert!(!json.contains("\"group\""), "{json}");
        // The shape validator accepts exactly this and refuses a blob ACL that names a
        // group or restricts any other permission.
        assert!(td.validate().is_ok());
        let mut grouped = Acl::takedown(5);
        grouped.restrictions.get_mut("read").unwrap().group = Some("suppress".into());
        assert_eq!(grouped.validate(), Err(AclError::Blob));
        let mut extra = Acl::takedown(5);
        extra
            .restrictions
            .insert("delete".into(), Restriction::to_nobody());
        assert_eq!(extra.validate(), Err(AclError::Blob));
        let mut one = Acl::takedown(5);
        one.restrictions.remove("upload");
        assert_eq!(one.validate(), Err(AclError::Blob));
    }

    /// "A search document, feed row, diff, notification or rendered page carries the union
    /// of its inputs' visibility sets" (0056 §6): an output derived from a taken-down input
    /// is for nobody, whatever else it is derived from.
    #[test]
    fn union_carries_nobody_through() {
        let td = Acl::takedown(9);
        let taken = visibility([&td], NOW);
        assert!(taken.nobody);
        let secret = Acl::read(Target::Set(2), ReadKind::Confidential, "board", None);
        let board = visibility([&secret], NOW);
        assert_eq!(board.groups, ["board"].map(String::from).into());
        assert!(!board.nobody);

        let u = board.union(&taken);
        assert!(
            u.nobody,
            "an output derived from a taken-down input is for nobody"
        );
        assert_eq!(u.groups, ["board"].map(String::from).into());

        // Union with the public form changes nothing about a taken-down input.
        let with_public = taken.union(&Visibility::default());
        assert!(with_public.nobody);
        assert!(with_public.groups.is_empty());
        assert_eq!(with_public.key(), "!");
    }

    /// 09 §6.3 (0126 A72): a confidential restriction asks who is in its group, whatever
    /// credential the request has; one that hides, on a target, a record or a name, and on
    /// the pages of a hidden user, which are absent, asks what the credential gives too.
    #[test]
    fn what_hides_asks_the_credential_and_what_is_confidential_does_not() {
        let key = |grants: &[&str]| {
            evaluate(
                &Principal {
                    credential: Some(crate::evaluate::Credential {
                        grants: grants.iter().map(|s| (*s).to_string()).collect(),
                    }),
                    ..Principal::registered(["board", "sysop", "suppress"].map(String::from))
                },
                GroupRegistry::default_registry(),
                GrantRegistry::default_registry(),
            )
        };
        let (basic, viewing) = (key(&[]), key(&["viewdeleted"]));
        let session = eff(&["board", "sysop", "suppress"]);
        let read = |t: Target, kind, group| Acl::read(t, kind, group, None);
        let decide = |a: &Acl, who: &Effective| read_decision(who, [a], NOW);
        let board = read(Target::Page(1), ReadKind::Confidential, "board");
        for who in [&session, &basic, &viewing] {
            assert_eq!(decide(&board, who), ReadDecision::Readable);
            assert!(check("read", who, [&board], NOW).is_ok());
        }
        let deleted = read(Target::Page(2), ReadKind::Moderation, "sysop");
        let suppressed = read(Target::Page(3), ReadKind::Moderation, "suppress");
        let name = Target::Actor(ActorKey::local(9));
        let hidden = read(name.clone(), ReadKind::Moderation, "suppress");
        let their_page = read(name, ReadKind::Confidential, "suppress");
        for (acl, readers) in [
            (&deleted, [true, true, false]),
            (&suppressed, [true, false, false]),
            (&hidden, [true, false, false]),
            (&their_page, [true, false, false]),
        ] {
            for (who, reads) in [&session, &viewing, &basic].into_iter().zip(readers) {
                assert_eq!(decide(acl, who) == ReadDecision::Readable, reads, "{acl:?}");
                assert_eq!(check("read", who, [acl], NOW).is_ok(), reads, "{acl:?}");
            }
        }
    }
}
