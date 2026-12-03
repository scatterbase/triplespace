//! Statements projected through inverse properties (0116 §1–§3; 06 §7.1–7.3): which of an
//! entity's statements project, and the statement each projects onto the entity it names.
//!
//! Where *cited by wiki page* and *cites work* are declared inverses, a work's statement
//! that a page cites it projects, onto the page, the statement that the page cites the
//! work. The projected statement carries the asserted one's qualifiers, references and
//! rank, one more reference that names where it came from, and an ID that is a name-based
//! UUID of the asserted statement's ID and the inverse property, so it is the same every
//! time it is worked out.
//!
//! The declarations and the role bindings are values passed in ([`Rules`]); nothing here
//! reads a store. Subproperties and transitive properties (0116 §9, §10) are not here yet.

use std::collections::BTreeMap;

use scatter_wikibase_model::entity::Entity;
use scatter_wikibase_model::id::{EntityId, StatementId, Subject};
use scatter_wikibase_model::statement::{Rank, Reference, Snak, SnakGroups, SnakKind, Statement};
use scatter_wikibase_model::value::{DataType, DataValue, EntityIdValue};

/// The role of the property whose statements on a property declare its inverses
/// (Wikidata's P1696).
pub const ROLE_INVERSE_PROPERTY: &str = "inverse-property";
/// The role of the reference property that names a projected statement's source entity
/// (Wikidata's P3452).
pub const ROLE_INFERRED_FROM: &str = "inferred-from";
/// The role of the reference property that names a projected statement's source statement.
pub const ROLE_INFERRED_FROM_STATEMENT: &str = "inferred-from-statement";

/// The `kind` of a statement projected through an inverse property.
pub const KIND: &str = "inverse";

/// What a tenant's properties and role bindings say about inverses.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Rules {
    /// Each property with a declared inverse, to its inverses and their data types.
    inverses: BTreeMap<EntityId, Vec<(EntityId, DataType)>>,
    /// The properties bound to [`ROLE_INFERRED_FROM`], in the binding's order, with their
    /// data types.
    pub inferred_from: Vec<(EntityId, DataType)>,
    /// The first property bound to [`ROLE_INFERRED_FROM_STATEMENT`] that takes a string.
    pub inferred_from_statement: Option<(EntityId, DataType)>,
}

impl Rules {
    /// Declares `a` and `b` inverses of one another (06 §7.1): one declaration holds in
    /// both directions, and a property declared its own inverse is symmetric.
    pub fn declare(&mut self, a: &EntityId, a_type: &DataType, b: &EntityId, b_type: &DataType) {
        for (from, to, to_type) in [(a, b, b_type), (b, a, a_type)] {
            let list = self.inverses.entry(from.clone()).or_default();
            if !list.iter().any(|(p, _)| p == to) {
                list.push((to.clone(), to_type.clone()));
            }
        }
    }

    /// Whether no pair is declared, so that nothing projects.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.inverses.is_empty()
    }

    /// Every rule, as `(property, inverse)`: a pair of inverses is two, a symmetric
    /// property one. In property order.
    #[must_use]
    pub fn pairs(&self) -> Vec<(&EntityId, &EntityId)> {
        self.inverses
            .iter()
            .flat_map(|(a, list)| list.iter().map(move |(b, _)| (a, b)))
            .collect()
    }

    /// The inverses of `property`, with their data types.
    #[must_use]
    pub fn inverses_of(&self, property: &EntityId) -> &[(EntityId, DataType)] {
        self.inverses.get(property).map_or(&[], Vec::as_slice)
    }
}

/// The properties `property`'s own statements declare its inverses (06 §7.1): the
/// entity values of its statements with a property bound to
/// [`ROLE_INVERSE_PROPERTY`], each once. A deprecated declaration declares nothing.
#[must_use]
pub fn declared_inverses(property: &Entity, role_properties: &[EntityId]) -> Vec<EntityId> {
    let mut out: Vec<EntityId> = Vec::new();
    for p in role_properties {
        for statement in property.statements.get(p).into_iter().flatten() {
            if statement.rank == Rank::Deprecated {
                continue;
            }
            if let SnakKind::Value(DataValue::EntityId(v)) = &statement.mainsnak.kind
                && !out.contains(&v.id)
            {
                out.push(v.id.clone());
            }
        }
    }
    out
}

/// One statement projected onto another entity.
#[derive(Debug, Clone, PartialEq)]
pub struct Projected {
    /// The entity the statement is projected onto: the asserted statement's value.
    pub target: EntityId,
    /// The asserted statement's ID.
    pub source_statement: StatementId,
    /// The asserted statement's property.
    pub source_property: EntityId,
    /// The projected statement, with its ID.
    pub statement: Statement,
}

/// The statements `source`'s statements project through inverse properties (06 §7.2,
/// §7.3). `source` is what the tenant's own graphs assert of the entity.
///
/// A statement projects when it has an ID, its main snak has an entity as its value,
/// and the inverse property's data type takes `source` as a value. A statement naming
/// its own entity, or a form or a sense, projects nothing here.
#[must_use]
pub fn project(source: &Entity, rules: &Rules) -> Vec<Projected> {
    let mut out = Vec::new();
    if rules.is_empty() {
        return out;
    }
    let source_type = source.entity_type.name();
    for s in source.all_statements() {
        let Some(sid) = &s.id else { continue };
        let SnakKind::Value(DataValue::EntityId(value)) = &s.mainsnak.kind else {
            continue;
        };
        if value.id == source.id || value.id.lexeme_part().is_some() {
            continue;
        }
        for (inverse, datatype) in rules.inverses_of(&s.mainsnak.property) {
            if datatype.entity_type() != Some(source_type) {
                continue;
            }
            let mut statement = Statement::new(Snak::value(
                inverse.clone(),
                DataValue::EntityId(EntityIdValue {
                    entity_type: source_type.to_string(),
                    id: source.id.clone(),
                }),
                Some(datatype.clone()),
            ));
            statement.rank = s.rank;
            statement.qualifiers.clone_from(&s.qualifiers);
            statement.references.clone_from(&s.references);
            statement
                .references
                .extend(provenance(source, source_type, sid, rules));
            statement.id = Some(StatementId::name_based(
                &Subject::Entity(value.id.clone()),
                &[
                    KIND.as_bytes(),
                    sid.canonical_str().as_bytes(),
                    inverse.as_str().as_bytes(),
                ],
            ));
            out.push(Projected {
                target: value.id.clone(),
                source_statement: sid.clone(),
                source_property: s.mainsnak.property.clone(),
                statement,
            });
        }
    }
    out
}

/// The reference that says where a projected statement came from (06 §7.3): the source
/// entity under the first [`ROLE_INFERRED_FROM`] property whose data type takes it, and
/// the source statement's ID under the [`ROLE_INFERRED_FROM_STATEMENT`] property. A snak
/// whose role has no fitting property is left out; with neither, there is no reference.
fn provenance(
    source: &Entity,
    source_type: &str,
    sid: &StatementId,
    rules: &Rules,
) -> Option<Reference> {
    let mut snaks = SnakGroups::new();
    if let Some((p, dt)) = rules
        .inferred_from
        .iter()
        .find(|(_, dt)| dt.entity_type() == Some(source_type))
    {
        snaks.entry(p.clone()).or_default().push(Snak::value(
            p.clone(),
            DataValue::EntityId(EntityIdValue {
                entity_type: source_type.to_string(),
                id: source.id.clone(),
            }),
            Some(dt.clone()),
        ));
    }
    if let Some((p, dt)) = &rules.inferred_from_statement {
        snaks.entry(p.clone()).or_default().push(Snak::value(
            p.clone(),
            DataValue::String(sid.canonical_str().to_string()),
            Some(dt.clone()),
        ));
    }
    (!snaks.is_empty()).then(|| Reference { snaks, hash: None })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn id(s: &str) -> EntityId {
        EntityId::parse(s).unwrap()
    }

    fn entity(v: Value) -> Entity {
        Entity::from_value(v).unwrap().entity
    }

    fn remote_snak(property: &str, key: &str) -> Value {
        json!({"snaktype": "value", "property": property, "datatype": "wikibase-remote",
            "datavalue": {"type": "wikibase-entityid",
                "value": {"entity-type": "remote", "id": key}}})
    }

    /// `P14` *cited by wiki page* (remote) and `P15` *cites work* (item) are inverses;
    /// `P16` is `inferred-from` for items and `P17` names the statement.
    fn rules() -> Rules {
        let mut r = Rules::default();
        r.declare(
            &id("P14"),
            &DataType::WikibaseRemote,
            &id("P15"),
            &DataType::WikibaseItem,
        );
        r.inferred_from = vec![
            (id("P18"), DataType::WikibaseRemote),
            (id("P16"), DataType::WikibaseItem),
        ];
        r.inferred_from_statement = Some((id("P17"), DataType::String));
        r
    }

    fn work() -> Entity {
        entity(json!({
            "type": "item", "id": "Q586289",
            "claims": {"P14": [{
                "id": "Q586289$11111111-2222-3333-4444-555555555555",
                "mainsnak": remote_snak("P14", "remote:wikimedia:enwiki-p84699472"),
                "type": "statement", "rank": "deprecated",
                "qualifiers": {"P20": [{"snaktype": "value", "property": "P20",
                    "datatype": "string", "datavalue": {"type": "string", "value": "q"}}]},
                "qualifiers-order": ["P20"],
                "references": [{"snaks": {"P21": [{"snaktype": "value", "property": "P21",
                    "datatype": "string", "datavalue": {"type": "string", "value": "r"}}]},
                    "snaks-order": ["P21"]}]
            }]}
        }))
    }

    // 0116 §3 (06 §7.3): the projected statement is on the value, with the inverse
    // property, the source as its value, the source's qualifiers, references and rank,
    // and one more reference naming the source entity and statement.
    #[test]
    fn an_inverse_projects_onto_the_value() {
        let out = project(&work(), &rules());
        assert_eq!(out.len(), 1);
        let p = &out[0];
        assert_eq!(p.target.as_str(), "remote:wikimedia:enwiki-p84699472");
        assert_eq!(p.source_property.as_str(), "P14");
        let s = &p.statement;
        assert_eq!(s.mainsnak.property.as_str(), "P15");
        assert_eq!(s.mainsnak.datatype, Some(DataType::WikibaseItem));
        match &s.mainsnak.kind {
            SnakKind::Value(DataValue::EntityId(v)) => {
                assert_eq!((v.entity_type.as_str(), v.id.as_str()), ("item", "Q586289"));
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            s.rank,
            Rank::Deprecated,
            "a deprecated source projects deprecated"
        );
        assert!(s.qualifiers.contains_key(&id("P20")));
        assert_eq!(s.references.len(), 2);
        let added = &s.references[1].snaks;
        // The first `inferred-from` property that takes an item is used, not the first.
        assert!(added.contains_key(&id("P16")) && !added.contains_key(&id("P18")));
        assert_eq!(
            added[&id("P17")][0].data_value(),
            Some(&DataValue::String(
                "Q586289$11111111-2222-3333-4444-555555555555".into()
            ))
        );
        let sid = s.id.as_ref().unwrap();
        assert_eq!(sid.entity_id().unwrap().as_str(), p.target.as_str());
        // The ID is the same every time, and differs by inverse property.
        assert_eq!(project(&work(), &rules())[0].statement.id, s.id);
    }

    // 0116 §1 (06 §7.1): one declaration holds in both directions; a deprecated one
    // declares nothing.
    #[test]
    fn a_declaration_holds_both_ways() {
        let r = rules();
        assert_eq!(r.inverses_of(&id("P15"))[0].0.as_str(), "P14");
        let page = entity(json!({
            "type": "remote", "id": "remote:wikimedia:enwiki-p12",
            "claims": {"P15": [{
                "id": "remote:wikimedia:enwiki-p12$11111111-2222-3333-4444-555555555555",
                "mainsnak": {"snaktype": "value", "property": "P15",
                    "datatype": "wikibase-item", "datavalue": {"type": "wikibase-entityid",
                    "value": {"entity-type": "item", "id": "Q7"}}},
                "type": "statement", "rank": "normal"}]}
        }));
        let out = project(&page, &r);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].target.as_str(), "Q7");
        assert_eq!(out[0].statement.mainsnak.property.as_str(), "P14");
        // No `inferred-from` property takes a remote page but P18.
        assert!(
            out[0].statement.references[0]
                .snaks
                .contains_key(&id("P18"))
        );

        let property = entity(json!({
            "type": "property", "id": "P14", "datatype": "wikibase-remote",
            "claims": {"P9": [
                {"mainsnak": {"snaktype": "value", "property": "P9",
                    "datatype": "wikibase-property", "datavalue": {"type": "wikibase-entityid",
                    "value": {"entity-type": "property", "id": "P15"}}},
                 "type": "statement", "rank": "normal"},
                {"mainsnak": {"snaktype": "value", "property": "P9",
                    "datatype": "wikibase-property", "datavalue": {"type": "wikibase-entityid",
                    "value": {"entity-type": "property", "id": "P30"}}},
                 "type": "statement", "rank": "deprecated"}]}
        }));
        let declared = declared_inverses(&property, &[id("P9")]);
        assert_eq!(declared, [id("P15")]);
    }

    // 0116 §2 (06 §7.2): nothing projects without a declaration, through an inverse
    // whose data type does not take the subject, from a statement with no entity value,
    // or onto the entity itself.
    #[test]
    fn what_does_not_project() {
        assert!(project(&work(), &Rules::default()).is_empty());
        let mut lexeme_only = Rules::default();
        lexeme_only.declare(
            &id("P14"),
            &DataType::WikibaseRemote,
            &id("P15"),
            &DataType::WikibaseLexeme,
        );
        assert!(project(&work(), &lexeme_only).is_empty());
        let mut own = Rules::default();
        own.declare(
            &id("P40"),
            &DataType::WikibaseItem,
            &id("P40"),
            &DataType::WikibaseItem,
        );
        let item = entity(json!({
            "type": "item", "id": "Q1",
            "claims": {"P40": [
                {"id": "Q1$11111111-2222-3333-4444-555555555555",
                 "mainsnak": {"snaktype": "value", "property": "P40",
                    "datatype": "wikibase-item", "datavalue": {"type": "wikibase-entityid",
                    "value": {"entity-type": "item", "id": "Q1"}}},
                 "type": "statement", "rank": "normal"},
                {"id": "Q1$21111111-2222-3333-4444-555555555555",
                 "mainsnak": {"snaktype": "somevalue", "property": "P40",
                    "datatype": "wikibase-item"},
                 "type": "statement", "rank": "normal"},
                {"id": "Q1$31111111-2222-3333-4444-555555555555",
                 "mainsnak": {"snaktype": "value", "property": "P40",
                    "datatype": "wikibase-item", "datavalue": {"type": "wikibase-entityid",
                    "value": {"entity-type": "item", "id": "Q2"}}},
                 "type": "statement", "rank": "normal"}]}
        }));
        let out = project(&item, &own);
        // A symmetric property projects itself back, once.
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].target.as_str(), "Q2");
        assert_eq!(out[0].statement.mainsnak.property.as_str(), "P40");
    }
}
