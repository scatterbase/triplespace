//! The operations (0002 §8.2 as amended; payloads.md §3): one per record in a `local`,
//! `mirror/{provider}` or `pages` partition. Serialized, an operation is the content
//! part of a `scatter:v0/changeset` record; on the wire it is one NDJSON line after the
//! job line.
//!
//! Two shapes exist only on the wire and never as records: `create-or-add`, which the
//! server resolves into a `create` or an `add` carrying `match` and `via`, and a `create`
//! with a temporary `ref` and no `id`, which the server mints an ID for. `retain` with
//! `ids` fans out to one record per entity. [`Operation::is_record_shape`] says whether a
//! value may be appended as it stands.

use std::collections::BTreeMap;

use indexmap::IndexMap;
use scatter_wikibase_model::entity::{Entity, EntityType};
use scatter_wikibase_model::id::{EntityId, StatementId, Subject};
use scatter_wikibase_model::statement::{Rank, Reference, SnakGroups, Statement};
use serde::{Deserialize, Serialize};

use crate::changes::Changes;
use crate::rank::ProviderOrder;

/// The upstream version a mirror operation refers to (payloads.md §3.1): `revid` and
/// `time` for a provider with revisions, `version` for one without, and `pageid` where
/// the provider publishes one, from which the writer derives header field 9 (0015 A64).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Upstream {
    /// The upstream revision ID; also header field 7's `n`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revid: Option<u64>,
    /// The upstream timestamp, as the provider's own string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time: Option<String>,
    /// The provider's own version string, for a provider without revisions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// The upstream page ID; also header field 9's `n` for a mirrored entity (0015 A64).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pageid: Option<u64>,
}

impl Upstream {
    /// A revision.
    #[must_use]
    pub fn revision(revid: u64, time: Option<&str>) -> Self {
        Self {
            revid: Some(revid),
            time: time.map(str::to_owned),
            version: None,
            pageid: None,
        }
    }

    /// A version string.
    #[must_use]
    pub fn version(v: &str) -> Self {
        Self {
            revid: None,
            time: None,
            version: Some(v.to_string()),
            pageid: None,
        }
    }

    /// The same version, with the upstream page ID (0015 A64).
    #[must_use]
    pub fn with_pageid(mut self, pageid: Option<u64>) -> Self {
        self.pageid = pageid;
        self
    }

    /// Whether anything names the version.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.revid.is_none() && self.version.is_none()
    }
}

/// How a `create-or-add` was resolved (0002 A19).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Via {
    /// The record came from a `create-or-add`.
    CreateOrAdd,
}

/// What a `create-or-add` resolved to ([`Operation::resolve_create_or_add`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolution {
    /// The match key found this entity.
    Matched(EntityId),
    /// Nothing matched; this ID was minted.
    Minted(EntityId),
}

/// A match key (0002 §8.5): an identifier property and its value, or a foreign entity ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum MatchKey {
    /// `{"P356": "10.1234/x"}`: one property and one value.
    Identifier(BTreeMap<EntityId, String>),
    /// A foreign entity ID.
    Entity(EntityId),
}

/// A retention policy (0002 §5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Retention {
    /// Gone when upstream deletes it.
    Cascade,
    /// Kept while anything local refers to it.
    Orphan,
    /// Kept.
    Retain,
}

/// A sitelink as `add` carries it: `{site: {title, badges, url}}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SitelinkPatch {
    /// The page title.
    pub title: String,
    /// Badge item IDs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub badges: Vec<EntityId>,
    /// The URL, where the site and title do not give it (0026 A12): a page under another
    /// scheme than `https` or on a port, or one of an aliased site outside its article
    /// path; and as the source wrote it, in a whole state that carries one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// A link between entities (0004 §9), as `same-as`, `different-from` and
/// `equivalent-property` carry it, or a local `redirect`, as `remove` repeats it in `link`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Link {
    /// Two items of different namespaces are the same thing.
    SameAs {
        /// Both members.
        ids: Vec<EntityId>,
    },
    /// Two IDs may never share a cluster.
    DifferentFrom {
        /// Both members.
        ids: Vec<EntityId>,
    },
    /// Two properties of different namespaces are equivalent.
    EquivalentProperty {
        /// Both members.
        ids: Vec<EntityId>,
    },
    /// The first stands for the second: retracted, it stands for itself again.
    Redirect {
        /// The retired ID, the record's key.
        from: EntityId,
        /// What it stood for.
        to: EntityId,
    },
}

impl Link {
    /// The members; none of a redirect, which joins no cluster.
    #[must_use]
    pub fn ids(&self) -> &[EntityId] {
        match self {
            Self::SameAs { ids }
            | Self::DifferentFrom { ids }
            | Self::EquivalentProperty { ids } => ids,
            Self::Redirect { .. } => &[],
        }
    }

    /// The operation name.
    #[must_use]
    pub fn op(&self) -> &'static str {
        match self {
            Self::SameAs { .. } => "same-as",
            Self::DifferentFrom { .. } => "different-from",
            Self::EquivalentProperty { .. } => "equivalent-property",
            Self::Redirect { .. } => "redirect",
        }
    }
}

/// An operation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Operation {
    /// Replaces an entity's mirrored state (mirror).
    Put {
        /// The entity, in provider form.
        id: EntityId,
        /// The state, in the storage form.
        entity: Entity,
        /// The upstream version.
        upstream: Upstream,
        /// The version this replaces (0012 §2.2).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prev_upstream: Option<Upstream>,
        /// When the instance first mirrored the entity, µs since the epoch.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        first_seen: Option<u64>,
        /// The size of the new state (0012 §2.4).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        size: Option<u64>,
        /// The size of the previous state.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prev_size: Option<u64>,
        /// A summary of what changed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        changes: Option<Changes>,
        /// The statement-level difference, under `sync_deltas: full`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        delta: Option<serde_json::Value>,
        /// The provider's own ID of the upstream entity, when `id` is a keyed ID the
        /// entity was mapped onto (0009 §9): what the `keyed_map` index records.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        upstream_id: Option<String>,
        /// The provider's IDs of items upstream merged into `upstream_id` (0009 §9: "the
        /// redirect updates the mapping index"), recorded as aliases of the key.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        upstream_aliases: Vec<String>,
    },
    /// Records an upstream deletion (mirror).
    Tombstone {
        /// The entity.
        id: EntityId,
        /// The upstream version that deleted it.
        upstream: Upstream,
    },
    /// Records a merge: upstream's in a mirror, a local one in `local`.
    Redirect {
        /// The retired ID, the record's key.
        from: EntityId,
        /// The target.
        to: EntityId,
        /// The upstream version, in a mirror.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        upstream: Option<Upstream>,
    },
    /// Creates a local entity under a freshly minted ID (local).
    Create {
        /// The minted ID; absent on the wire, where `ref` stands in.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<EntityId>,
        /// A temporary handle, `$w1`; wire only.
        #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
        temporary_ref: Option<String>,
        /// The state.
        entity: Entity,
        /// The match key, when resolved from a `create-or-add`.
        #[serde(default, rename = "match", skip_serializing_if = "Option::is_none")]
        match_key: Option<MatchKey>,
        /// Set when resolved from a `create-or-add`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        via: Option<Via>,
    },
    /// Creates, or adds to the entity the match key finds (wire only; 0002 §8.5).
    CreateOrAdd {
        /// A temporary handle, `$w1`.
        #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
        temporary_ref: Option<String>,
        /// The match key.
        #[serde(rename = "match")]
        match_key: MatchKey,
        /// The state.
        entity: Entity,
        /// Replace the matched entity's state rather than merging; needs a base revision.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        overwrite: bool,
        /// The revision the replacement is based on, as `baserevid` is (01 §2.5): required
        /// for `overwrite` when the match key finds an entity (0002 §8.2, A50).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        baserevid: Option<u64>,
    },
    /// Writes one revision of a source wiki's entity as a local record under the source's
    /// ID (0035 §3, A12): its whole state, or the redirect it became, or, when the source
    /// hid the text, neither (A14).
    Adopt {
        /// The ID, in local form.
        id: EntityId,
        /// The state; absent for a redirect or a withheld text.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        entity: Option<Entity>,
        /// The target, for a revision that made the page a redirect (a merge).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        redirect: Option<EntityId>,
        /// The source's revision ID of this revision.
        source_revid: u64,
        /// The revision it followed on the source; absent for the first one adopted.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source_parentid: Option<u64>,
        /// The source's timestamp, as its own string.
        source_time: String,
        /// The page ID of the entity's page on the source.
        source_pageid: u64,
        /// The source's minor-edit flag.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        minor: bool,
        /// The record parts the source hid and the record therefore lacks: `content`,
        /// `comment`, `attestation` (0035 A14).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        withheld: Vec<String>,
    },
    /// Merges terms, statements, sitelinks, references or qualifiers onto a subject.
    Add {
        /// The entity, when the subject is one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<EntityId>,
        /// The page ID, when the subject is a page (0038 §1).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        page: Option<u64>,
        /// Labels by language.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        labels: BTreeMap<String, String>,
        /// Descriptions by language.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        descriptions: BTreeMap<String, String>,
        /// Aliases by language.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        aliases: BTreeMap<String, Vec<String>>,
        /// Statements by property.
        #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
        claims: IndexMap<EntityId, Vec<Statement>>,
        /// Sitelinks by site.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        sitelinks: BTreeMap<String, SitelinkPatch>,
        /// References onto existing statements, by GUID.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        references: BTreeMap<StatementId, Vec<Reference>>,
        /// Qualifiers onto existing statements, by GUID.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        qualifiers: BTreeMap<StatementId, SnakGroups>,
        /// The whole state, with `overwrite`, from a `create-or-add`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        entity: Option<Entity>,
        /// The match key, when resolved from a `create-or-add`.
        #[serde(default, rename = "match", skip_serializing_if = "Option::is_none")]
        match_key: Option<MatchKey>,
        /// Set when resolved from a `create-or-add`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        via: Option<Via>,
        /// The state replaces the entity's (needs a base revision).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        overwrite: bool,
        /// The base revision of an `overwrite`, from its `create-or-add` (0002 §8.2, A50):
        /// checked as the record is written, never stored in it (payloads.md §3.3).
        #[serde(default, skip_serializing)]
        baserevid: Option<u64>,
    },
    /// Retracts local assertions.
    Remove {
        /// The entity, when the subject is one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<EntityId>,
        /// The page ID, when the subject is a page.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        page: Option<u64>,
        /// Statements by GUID.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        statements: Vec<StatementId>,
        /// Labels by language.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        labels: Vec<String>,
        /// Descriptions by language.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        descriptions: Vec<String>,
        /// Aliases by language and value.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        aliases: BTreeMap<String, Vec<String>>,
        /// Sitelinks by site.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        sitelinks: Vec<String>,
        /// References by GUID and reference hash.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        references: BTreeMap<StatementId, Vec<String>>,
        /// Qualifiers by GUID and snak hash.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        qualifiers: BTreeMap<StatementId, Vec<String>>,
        /// A link to retract, repeated.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        link: Option<Link>,
    },
    /// Overrides the rank of a statement from another graph, or suppresses it.
    Override {
        /// The statement's entity, the record's key; derivable from `statement`, so
        /// optional on the wire ([`Operation::complete`]).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<EntityId>,
        /// The statement.
        statement: StatementId,
        /// The rank to show it with.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rank: Option<Rank>,
        /// Hide it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        suppress: Option<bool>,
    },
    /// Sets the retention policy of an entity; on the wire, of several.
    ///
    /// The backfill a `retain` starts (01 §2.6; 0002 §5) is not built yet. Writing one
    /// records the policy and nothing else: no revision's content is fetched as a `put`, there is
    /// no `--history` choice and no `api` or `dump:{path}` source, and
    /// `retention.api_max_entities` is not read.
    Retain {
        /// The entity, in a record.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<EntityId>,
        /// The entities, on the wire.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        ids: Vec<EntityId>,
        /// The policy.
        policy: Retention,
    },
    /// Holds a mirrored entity's key, or releases it (mirror; 01 §5.4; 0006 A66): while a
    /// key is held, no sync writes it, so that what an operator's takedown erased does not
    /// come back with upstream's next change. The record carries no header key
    /// ([`Operation::key`]): it is about the key, not a state of the entity.
    Hold {
        /// The entity whose key is held.
        id: EntityId,
        /// Releases the key instead: syncs write it again.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        release: bool,
    },
    /// Mints a local entity and makes the foreign ID an alias of it (0002 §6).
    Convert {
        /// The foreign ID, the record's key.
        id: EntityId,
        /// The minted local ID.
        local: EntityId,
    },
    /// Links two items (0004 §9).
    SameAs {
        /// The highest-ranked member, the record's key; derivable from `ids` under the
        /// provider order, so optional on the wire ([`Operation::complete`]).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<EntityId>,
        /// Both members.
        ids: Vec<EntityId>,
    },
    /// Blocks two IDs from ever sharing a cluster.
    DifferentFrom {
        /// The highest-ranked member, the record's key; derivable from `ids` under the
        /// provider order, so optional on the wire ([`Operation::complete`]).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<EntityId>,
        /// Both members.
        ids: Vec<EntityId>,
    },
    /// Links two properties.
    EquivalentProperty {
        /// The highest-ranked member, the record's key; derivable from `ids` under the
        /// provider order, so optional on the wire ([`Operation::complete`]).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<EntityId>,
        /// Both members.
        ids: Vec<EntityId>,
    },
}

impl Operation {
    /// The `op` name.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::Put { .. } => "put",
            Self::Tombstone { .. } => "tombstone",
            Self::Redirect { .. } => "redirect",
            Self::Create { .. } => "create",
            Self::CreateOrAdd { .. } => "create-or-add",
            Self::Adopt { .. } => "adopt",
            Self::Add { .. } => "add",
            Self::Remove { .. } => "remove",
            Self::Override { .. } => "override",
            Self::Retain { .. } => "retain",
            Self::Hold { .. } => "hold",
            Self::Convert { .. } => "convert",
            Self::SameAs { .. } => "same-as",
            Self::DifferentFrom { .. } => "different-from",
            Self::EquivalentProperty { .. } => "equivalent-property",
        }
    }

    /// The record's header key (payloads.md §3): the subject, as text. `None` for a
    /// shape that is not yet a record.
    #[must_use]
    pub fn key(&self) -> Option<String> {
        match self {
            Self::Put { id, .. }
            | Self::Tombstone { id, .. }
            | Self::Adopt { id, .. }
            | Self::Convert { id, .. } => Some(id.as_str().to_string()),
            Self::Redirect { from, .. } => Some(from.as_str().to_string()),
            Self::Create { id, .. }
            | Self::Retain { id, .. }
            | Self::Override { id, .. }
            | Self::SameAs { id, .. }
            | Self::DifferentFrom { id, .. }
            | Self::EquivalentProperty { id, .. } => id.as_ref().map(|i| i.as_str().to_string()),
            Self::Add { id, page, .. } | Self::Remove { id, page, .. } => match (id, page) {
                (Some(i), None) => Some(i.as_str().to_string()),
                (None, Some(p)) => Some(p.to_string()),
                _ => None,
            },
            // A hold is about the key and is no record under it: it moves no cursor, and
            // compaction, which thins a key's records, never reaches it.
            Self::CreateOrAdd { .. } | Self::Hold { .. } => None,
        }
    }

    /// The subject of an `add` or `remove`, when exactly one is named.
    #[must_use]
    pub fn subject(&self) -> Option<Subject> {
        match self {
            Self::Add { id, page, .. } | Self::Remove { id, page, .. } => match (id, page) {
                (Some(i), None) => Some(Subject::Entity(i.clone())),
                (None, Some(p)) => Some(Subject::Page(*p)),
                _ => None,
            },
            _ => Subject::parse(&self.key()?).ok(),
        }
    }

    /// Whether this may be appended as a record as it stands: not a `create-or-add`,
    /// not a `create` with a `ref`, not a `retain` with `ids`, and with a key (an
    /// `override` or a link without `id` is completed first, [`Operation::complete`]).
    #[must_use]
    pub fn is_record_shape(&self) -> bool {
        match self {
            Self::CreateOrAdd { .. } => false,
            Self::Create {
                id, temporary_ref, ..
            } => id.is_some() && temporary_ref.is_none(),
            Self::Retain { id, ids, .. } => id.is_some() && ids.is_empty(),
            Self::Hold { .. } => true,
            other => other.key().is_some(),
        }
    }

    /// Whether this is a mirror operation, written to `mirror/{provider}`.
    #[must_use]
    pub fn is_mirror(&self) -> bool {
        matches!(
            self,
            Self::Put { .. } | Self::Tombstone { .. } | Self::Hold { .. }
        ) || matches!(
            self,
            Self::Redirect {
                upstream: Some(_),
                ..
            }
        )
    }

    /// The entity state an operation carries whole, if any.
    #[must_use]
    pub fn entity(&self) -> Option<&Entity> {
        match self {
            Self::Put { entity, .. }
            | Self::Create { entity, .. }
            | Self::CreateOrAdd { entity, .. } => Some(entity),
            Self::Add { entity, .. } | Self::Adopt { entity, .. } => entity.as_ref(),
            _ => None,
        }
    }

    /// Every statement the operation carries, whole states included.
    pub fn statements(&self) -> Box<dyn Iterator<Item = &Statement> + '_> {
        match self {
            Self::Add { claims, entity, .. } => Box::new(
                claims
                    .values()
                    .flatten()
                    .chain(entity.iter().flat_map(Entity::all_statements)),
            ),
            other => match other.entity() {
                Some(e) => Box::new(e.all_statements()),
                None => Box::new(std::iter::empty()),
            },
        }
    }

    /// Gives each snak of a local assertion (`create`, `create-or-add`, `add`) that names
    /// no data type its property's, from `types`, as Wikibase derives it from the property
    /// (05 §3.7; 0002 A52). A snak `types` does not know keeps none, and one that names a type keeps
    /// it, for [`crate::validate()`] to judge. A `put` is a mirror's state as served and an
    /// `adopt` types its own, so neither is touched.
    pub fn type_snaks(&mut self, types: &impl crate::PropertyTypes) {
        let mut fill = |snak: &mut scatter_wikibase_model::statement::Snak| {
            if snak.datatype.is_none() {
                snak.datatype = types.datatype(&snak.property).cloned();
            }
        };
        let mut statements: Vec<&mut Statement> = Vec::new();
        match self {
            Self::Create { entity, .. } | Self::CreateOrAdd { entity, .. } => {
                statements.extend(entity.statements.values_mut().flatten());
            }
            Self::Add {
                claims,
                entity,
                qualifiers,
                references,
                ..
            } => {
                statements.extend(claims.values_mut().flatten());
                if let Some(e) = entity {
                    statements.extend(e.statements.values_mut().flatten());
                }
                qualifiers
                    .values_mut()
                    .flat_map(|g| g.values_mut().flatten())
                    .for_each(&mut fill);
                references
                    .values_mut()
                    .flatten()
                    .flat_map(|r| r.snaks.values_mut().flatten())
                    .for_each(&mut fill);
            }
            _ => {}
        }
        for s in statements {
            s.snaks_mut().for_each(&mut fill);
        }
    }

    /// The `retain` fan-out: one record-shaped operation per entity (payloads.md §3.2).
    #[must_use]
    pub fn fan_out(self) -> Vec<Self> {
        match self {
            Self::Retain { id, ids, policy } => id
                .into_iter()
                .chain(ids)
                .map(|id| Self::Retain {
                    id: Some(id),
                    ids: Vec::new(),
                    policy,
                })
                .collect(),
            other => vec![other],
        }
    }

    /// The members of a link operation, or of the `link` a `remove` retracts.
    #[must_use]
    pub fn link_ids(&self) -> Option<&[EntityId]> {
        match self {
            Self::SameAs { ids, .. }
            | Self::DifferentFrom { ids, .. }
            | Self::EquivalentProperty { ids, .. } => Some(ids),
            Self::Remove { link: Some(l), .. } if !l.ids().is_empty() => Some(l.ids()),
            _ => None,
        }
    }

    /// Fills in a key the wire may leave out: an `override`'s `id` from its statement's
    /// subject, a link's `id` from its highest-ranked member under `order`. Anything
    /// already set is kept, for the validator to check.
    pub fn complete(&mut self, order: &ProviderOrder) {
        match self {
            Self::Override { id, statement, .. } if id.is_none() => {
                *id = statement.entity_id();
            }
            Self::SameAs { id, ids }
            | Self::DifferentFrom { id, ids }
            | Self::EquivalentProperty { id, ids }
                if id.is_none() =>
            {
                *id = order.highest(ids.iter()).cloned();
            }
            _ => {}
        }
    }

    /// Resolves a `create-or-add` into what happened (0002 §8.5, A19): an `add` keyed by
    /// the matched entity when the match key found one, else a `create` under the minted
    /// ID. Both carry `match` and `via`. With `overwrite`, the `add` carries the whole
    /// `entity` and `overwrite: true`; without it, the entity's parts are merged. Any
    /// other operation is returned as it is.
    #[must_use]
    pub fn resolve_create_or_add(self, resolution: Resolution) -> Self {
        let Self::CreateOrAdd {
            match_key,
            entity,
            overwrite,
            baserevid,
            ..
        } = self
        else {
            return self;
        };
        let (matched, minted) = match resolution {
            Resolution::Matched(id) => (Some(id), None),
            Resolution::Minted(id) => (None, Some(id)),
        };
        if let Some(id) = matched {
            if overwrite {
                let mut entity = entity;
                entity.id = id.clone();
                return Self::Add {
                    id: Some(id),
                    page: None,
                    labels: BTreeMap::new(),
                    descriptions: BTreeMap::new(),
                    aliases: BTreeMap::new(),
                    claims: IndexMap::new(),
                    sitelinks: BTreeMap::new(),
                    references: BTreeMap::new(),
                    qualifiers: BTreeMap::new(),
                    entity: Some(entity),
                    match_key: Some(match_key),
                    via: Some(Via::CreateOrAdd),
                    overwrite: true,
                    baserevid,
                };
            }
            return Self::Add {
                id: Some(id),
                page: None,
                labels: entity.labels,
                descriptions: entity.descriptions,
                aliases: entity.aliases,
                claims: entity.statements,
                sitelinks: entity
                    .sitelinks
                    .into_iter()
                    .map(|(site, l)| {
                        (
                            site,
                            SitelinkPatch {
                                title: l.title,
                                badges: l.badges,
                                url: l.url,
                            },
                        )
                    })
                    .collect(),
                references: BTreeMap::new(),
                qualifiers: BTreeMap::new(),
                entity: None,
                match_key: Some(match_key),
                via: Some(Via::CreateOrAdd),
                overwrite: false,
                baserevid: None,
            };
        }
        let id = minted.expect("one of the two");
        let mut entity = entity;
        entity.id = id.clone();
        Self::Create {
            id: Some(id),
            temporary_ref: None,
            entity,
            match_key: Some(match_key),
            via: Some(Via::CreateOrAdd),
        }
    }

    /// The entity type a `create` or `adopt` writes.
    #[must_use]
    pub fn created_type(&self) -> Option<&EntityType> {
        match self {
            Self::Create { entity, .. } | Self::CreateOrAdd { entity, .. } => {
                Some(&entity.entity_type)
            }
            Self::Adopt { entity, .. } => entity.as_ref().map(|e| &e.entity_type),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `put` carries `size` and `prev_size`, the sizes of the new and previous states: "The sizes of the new and previous states (0012 §2.4)" (0012 §2.2).
    #[test]
    fn a_put_carries_size_and_prev_size() {
        let id = EntityId::parse("Q1").unwrap();
        let entity = Entity::new(id.clone(), EntityType::Item);
        let op = Operation::Put {
            id: id.clone(),
            entity,
            upstream: Upstream::revision(42, Some("2024-01-01T00:00:00Z")),
            prev_upstream: Some(Upstream::revision(41, None)),
            first_seen: Some(1_000),
            size: Some(700),
            prev_size: Some(650),
            changes: None,
            delta: None,
            upstream_id: None,
            upstream_aliases: Vec::new(),
        };
        let line = serde_json::to_string(&op).unwrap();
        assert!(line.contains(r#""size":700"#));
        assert!(line.contains(r#""prev_size":650"#));
        assert!(line.contains(r#""first_seen":1000"#));
        let back: Operation = serde_json::from_str(&line).unwrap();
        match back {
            Operation::Put {
                size, prev_size, ..
            } => {
                assert_eq!(size, Some(700));
                assert_eq!(prev_size, Some(650));
            }
            other => panic!("not a put: {:?}", other.name()),
        }
    }

    /// `changes` is omitted from the wire when absent: "A summary of what changed." (0012 §2.2).
    #[test]
    fn a_put_without_changes_omits_the_field() {
        let id = EntityId::parse("Q1").unwrap();
        let entity = Entity::new(id.clone(), EntityType::Item);
        let op = Operation::Put {
            id: id.clone(),
            entity,
            upstream: Upstream::revision(42, None),
            prev_upstream: None,
            first_seen: None,
            size: None,
            prev_size: None,
            changes: None,
            delta: None,
            upstream_id: None,
            upstream_aliases: Vec::new(),
        };
        let line = serde_json::to_string(&op).unwrap();
        assert!(!line.contains("changes"));
        assert!(!line.contains("delta"));
        let back: Operation = serde_json::from_str(&line).unwrap();
        match back {
            Operation::Put { changes, delta, .. } => {
                assert!(changes.is_none());
                assert!(delta.is_none());
            }
            other => panic!("not a put: {:?}", other.name()),
        }
    }

    /// A `put` carries `delta`, the statement-level difference, through the wire: "Optional. The
    /// statement-level difference." (0012 §2.2).
    #[test]
    fn a_put_with_a_delta_carries_it() {
        let id = EntityId::parse("Q1").unwrap();
        let with = Operation::Put {
            id: id.clone(),
            entity: Entity::new(id.clone(), EntityType::Item),
            upstream: Upstream::revision(42, None),
            prev_upstream: None,
            first_seen: None,
            size: None,
            prev_size: None,
            changes: None,
            delta: Some(serde_json::json!({"P1": [{"op": "added"}]})),
            upstream_id: None,
            upstream_aliases: Vec::new(),
        };
        let line = serde_json::to_string(&with).unwrap();
        assert!(line.contains(r#""delta":{"P1":"#));
        let back: Operation = serde_json::from_str(&line).unwrap();
        match back {
            Operation::Put { delta, .. } => {
                assert_eq!(delta, Some(serde_json::json!({"P1": [{"op": "added"}]})));
            }
            other => panic!("not a put: {:?}", other.name()),
        }
    }

    /// Upstream edits and upstream log events keep their upstream timestamps: "Upstream edits and upstream log events keep their upstream timestamps." (0012 §2.4).
    #[test]
    fn a_put_keeps_its_upstream_timestamp() {
        let id = EntityId::parse("Q1").unwrap();
        let entity = Entity::new(id.clone(), EntityType::Item);
        let op = Operation::Put {
            id: id.clone(),
            entity,
            upstream: Upstream::revision(42, Some("2024-01-01T00:00:00Z")),
            prev_upstream: None,
            first_seen: None,
            size: None,
            prev_size: None,
            changes: None,
            delta: None,
            upstream_id: None,
            upstream_aliases: Vec::new(),
        };
        let line = serde_json::to_string(&op).unwrap();
        assert!(
            line.contains(r#""time":"2024-01-01T00:00:00Z""#),
            "the upstream timestamp must survive the wire: {line}"
        );
        let back: Operation = serde_json::from_str(&line).unwrap();
        match back {
            Operation::Put { upstream, .. } => {
                assert_eq!(upstream.time.as_deref(), Some("2024-01-01T00:00:00Z"));
            }
            other => panic!("not a put: {:?}", other.name()),
        }
    }

    /// A `redirect` in a mirror graph records an upstream merge: "In a mirror graph, records an upstream merge." (0002 §8.2).
    #[test]
    fn a_redirect_with_an_upstream_version_is_a_mirror_operation() {
        let op = Operation::Redirect {
            from: EntityId::parse("Q1").unwrap(),
            to: EntityId::parse("Q2").unwrap(),
            upstream: Some(Upstream::revision(42, Some("2024-01-01T00:00:00Z"))),
        };
        assert!(
            op.is_mirror(),
            "a redirect carrying an upstream version belongs in mirror/{{provider}}"
        );
        let line = serde_json::to_string(&op).unwrap();
        assert!(
            line.contains(r#""op":"redirect""#),
            "serialized as a redirect: {line}"
        );
        assert!(
            line.contains(r#""revid":42"#),
            "the upstream merge's revision survives the wire: {line}"
        );
        let back: Operation = serde_json::from_str(&line).unwrap();
        match back {
            Operation::Redirect { from, to, upstream } => {
                assert_eq!(from.as_str(), "Q1");
                assert_eq!(to.as_str(), "Q2");
                assert_eq!(upstream.map(|u| u.revid), Some(Some(42)));
            }
            other => panic!("not a redirect: {:?}", other.name()),
        }
    }
}
