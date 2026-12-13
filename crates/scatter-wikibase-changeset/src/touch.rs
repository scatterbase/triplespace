//! What a change set touches (0006 §8; 01 §7): the parts of an entity an operation
//! changes, by which a write on a stale base is patched or refused. A stale local base is
//! patched when the parts the write touches and the parts the records after its base
//! touched are disjoint.
//!
//! The parts are those Wikibase patches by: a statement by GUID, a label, a description
//! or the aliases of one language, and a sitelink by site. A reference or a qualifier is
//! part of its statement. An operation that replaces the entity whole, or that is not an
//! `add`, `remove` or `override`, touches everything, so it conflicts with any write.

use std::collections::BTreeSet;

use scatter_wikibase_model::id::StatementId;

use crate::op::Operation;

/// One part of an entity that a write can touch.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Part {
    /// A statement, with its qualifiers, references and rank.
    Statement(StatementId),
    /// The label in a language.
    Label(String),
    /// The description in a language.
    Description(String),
    /// The aliases in a language.
    Aliases(String),
    /// The sitelink to a site.
    Sitelink(String),
}

/// The parts one or more operations touch.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Touches {
    /// Nothing.
    #[default]
    None,
    /// These parts.
    Parts(BTreeSet<Part>),
    /// The whole entity.
    All,
}

impl Touches {
    /// Adds what another set touches.
    pub fn extend(&mut self, other: Self) {
        match (&mut *self, other) {
            (Self::All, _) | (_, Self::None) => {}
            (_, Self::All) => *self = Self::All,
            (Self::None, parts @ Self::Parts(_)) => *self = parts,
            (Self::Parts(mine), Self::Parts(theirs)) => mine.extend(theirs),
        }
    }

    /// Whether the two touch a part in common. Touching everything overlaps with any
    /// write that touches something.
    #[must_use]
    pub fn overlaps(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::None, _) | (_, Self::None) => false,
            (Self::All, _) | (_, Self::All) => true,
            (Self::Parts(a), Self::Parts(b)) => !a.is_disjoint(b),
        }
    }

    /// What all of `ops` touch.
    pub fn of<'a>(ops: impl IntoIterator<Item = &'a Operation>) -> Self {
        let mut out = Self::None;
        for op in ops {
            out.extend(op.touches());
        }
        out
    }

    fn insert(&mut self, part: Part) {
        self.extend(Self::Parts(BTreeSet::from([part])));
    }
}

impl Operation {
    /// The parts of its entity this operation touches (0006 §8).
    #[must_use]
    pub fn touches(&self) -> Touches {
        let mut t = Touches::None;
        match self {
            Self::Add {
                labels,
                descriptions,
                aliases,
                claims,
                sitelinks,
                references,
                qualifiers,
                entity,
                overwrite,
                ..
            } => {
                if entity.is_some() || *overwrite {
                    return Touches::All;
                }
                for l in labels.keys() {
                    t.insert(Part::Label(l.clone()));
                }
                for l in descriptions.keys() {
                    t.insert(Part::Description(l.clone()));
                }
                for l in aliases.keys() {
                    t.insert(Part::Aliases(l.clone()));
                }
                for s in claims.values().flatten() {
                    // A statement without a GUID is new: nothing else can have touched it.
                    if let Some(id) = &s.id {
                        t.insert(Part::Statement(id.clone()));
                    }
                }
                for s in sitelinks.keys() {
                    t.insert(Part::Sitelink(s.clone()));
                }
                for id in references.keys().chain(qualifiers.keys()) {
                    t.insert(Part::Statement(id.clone()));
                }
            }
            Self::Remove {
                statements,
                labels,
                descriptions,
                aliases,
                sitelinks,
                references,
                qualifiers,
                link,
                ..
            } => {
                if link.is_some() {
                    return Touches::All;
                }
                for id in statements
                    .iter()
                    .chain(references.keys())
                    .chain(qualifiers.keys())
                {
                    t.insert(Part::Statement(id.clone()));
                }
                for l in labels {
                    t.insert(Part::Label(l.clone()));
                }
                for l in descriptions {
                    t.insert(Part::Description(l.clone()));
                }
                for l in aliases.keys() {
                    t.insert(Part::Aliases(l.clone()));
                }
                for s in sitelinks {
                    t.insert(Part::Sitelink(s.clone()));
                }
            }
            Self::Override { statement, .. } => t.insert(Part::Statement(statement.clone())),
            _ => return Touches::All,
        }
        t
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn op(v: serde_json::Value) -> Operation {
        serde_json::from_value(v).unwrap()
    }

    // 0006 §8: terms are touched per type and language.
    #[test]
    fn a_label_and_a_description_in_one_language_are_disjoint() {
        let label = op(json!({"op": "add", "id": "Q6", "labels": {"fr": "Six"}}));
        let description = op(json!({"op": "add", "id": "Q6", "descriptions": {"fr": "nombre"}}));
        assert!(!label.touches().overlaps(&description.touches()));
        let relabel = op(json!({"op": "remove", "id": "Q6", "labels": ["fr"]}));
        assert!(label.touches().overlaps(&relabel.touches()));
    }

    // 0006 §8: statement modules on disjoint GUIDs never conflict; a reference is part of
    // its statement.
    #[test]
    fn statements_are_touched_by_guid() {
        let a = "Q6$11111111-1111-1111-1111-111111111111";
        let b = "Q6$22222222-2222-2222-2222-222222222222";
        let remove_a = op(json!({"op": "remove", "id": "Q6", "statements": [a]}));
        let remove_b = op(json!({"op": "remove", "id": "Q6", "statements": [b]}));
        let rank_a =
            op(json!({"op": "override", "id": "Q6", "statement": a, "rank": "deprecated"}));
        assert!(!remove_a.touches().overlaps(&remove_b.touches()));
        assert!(remove_a.touches().overlaps(&rank_a.touches()));
        let ref_b = op(json!({"op": "remove", "id": "Q6", "references": {b: ["abc"]}}));
        assert!(ref_b.touches().overlaps(&remove_b.touches()));
    }

    #[test]
    fn a_wholesale_write_touches_everything() {
        let label = op(json!({"op": "add", "id": "Q6", "labels": {"fr": "Six"}}));
        let retain = op(json!({"op": "retain", "id": "Q6", "policy": "retain"}));
        assert_eq!(retain.touches(), Touches::All);
        assert!(label.touches().overlaps(&retain.touches()));
        let mut all = Touches::of([&label, &retain]);
        assert_eq!(all, Touches::All);
        all.extend(Touches::None);
        assert_eq!(all, Touches::All);
        assert!(!Touches::All.overlaps(&Touches::None));
    }

    #[test]
    fn sitelinks_and_aliases_are_touched_by_site_and_language() {
        let enwiki =
            op(json!({"op": "add", "id": "Q6", "sitelinks": {"enwiki": {"title": "Six"}}}));
        let frwiki = op(json!({"op": "remove", "id": "Q6", "sitelinks": ["frwiki"]}));
        let alias = op(json!({"op": "add", "id": "Q6", "aliases": {"fr": ["VI"]}}));
        let unalias = op(json!({"op": "remove", "id": "Q6", "aliases": {"fr": ["6"]}}));
        assert!(!enwiki.touches().overlaps(&frwiki.touches()));
        assert!(alias.touches().overlaps(&unalias.touches()));
    }
}
