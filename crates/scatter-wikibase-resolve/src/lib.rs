//! The resolved view of one entity (0002 §3; 0004 §8): what the source graphs say about
//! it, reconciled by the default rules, with the local graph's corrections applied.
//!
//! The crate is pure and knows no registry: the contributions arrive in **graph order**,
//! the local graph first and then the mirrors in the instance's provider order (0004 §4),
//! and the corrections arrive as data. The rules:
//!
//! | What | Rule |
//! |---|---|
//! | Statements, references, aliases | Union. Statements with the same key (main snak and qualifiers, 0004 §8) fuse into one; references are combined, duplicates removed by hash |
//! | Labels, descriptions, rank | The first graph in order that says anything wins |
//! | Sitelinks | Union by site; the first graph in order wins a site. Where later graphs link the same page, its badges are the union, compared by cluster |
//! | Corrections | A rank override applies to the fused statement; a suppression removes the member statement it names, and the fused statement once every member is suppressed |
//!
//! Clusters are a parameter ([`resolve_with`]): a property or an entity value that is a
//! non-canonical member of a cluster is compared as its canonical member, so statements
//! that say the same thing through two members fuse (0004 §6–§8). Values of a property
//! bound to a resolver are compared by the resolver's key, so a DOI written in either case
//! is one value ([`Bound::embedded`]; 0029 A12).
//!
//! [`resolve`] also says, per fused statement, which graphs assert it, so that the
//! `identifier` and `statement_assertion` tables can be written from the same pass.

#![forbid(unsafe_code)]

pub mod hosts;

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};

use scatter_wikibase_fusion::key::{Bound, Canon, statement_key};
use scatter_wikibase_model::entity::{Entity, Sitelink};
use scatter_wikibase_model::hash::Hasher;
use scatter_wikibase_model::id::{EntityId, StatementId};
use scatter_wikibase_model::sites::SiteRegistry;
use scatter_wikibase_model::statement::{Rank, Statement};

/// One graph's state for the entity.
#[derive(Debug, Clone, PartialEq)]
pub struct Contribution {
    /// The graph name: `local`, `mirror/wikidata`, …
    pub graph: String,
    /// The state the graph asserts. For a local graph that only adds to a foreign
    /// subject this is the partial state the adds built.
    pub entity: Entity,
    /// The provider's own ID of the item this state was mapped from, for a key-mapped
    /// provider's state under a keyed subject (05 §4.2: the `put`'s `upstream_id`);
    /// `None` for a state under the subject's own ID. Every statement of the state is
    /// the item's, so the statements of the resolved view this graph asserts are named
    /// after it where RDF names them as upstream does (0002 A44).
    pub upstream_id: Option<String>,
}

/// A local correction of one statement (0002 §7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Correction {
    /// Show the statement with this rank.
    Rank(Rank),
    /// Hide the member statement.
    Suppress,
}

/// One statement of the resolved view and where it came from.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedStatement {
    /// The statement key (0004 §8).
    pub key: String,
    /// The graphs that assert a member, in graph order.
    pub graphs: Vec<String>,
    /// The members' own IDs, in graph order, where they have one.
    pub members: Vec<StatementId>,
}

/// The resolved view of one entity.
#[derive(Debug, Clone, PartialEq)]
pub struct Resolved {
    /// The resolved state. Its ID is the first contribution's.
    pub entity: Entity,
    /// Per statement in `entity`, in the same order, its key and provenance.
    pub statements: Vec<ResolvedStatement>,
    /// The graphs that contributed, in order.
    pub graphs: Vec<String>,
}

impl Resolved {
    /// The canonical JSON of the resolved state, in the storage form.
    #[must_use]
    pub fn canonical_json(&self) -> String {
        self.entity.to_canonical_json()
    }

    /// Whether the resolved state is exactly one contribution's state, so that a reader
    /// may take the record itself rather than a stored copy (0013 §5.1).
    #[must_use]
    pub fn equals(&self, contribution: &Entity) -> bool {
        self.equals_given(&self.canonical_json(), contribution)
    }

    /// [`Self::equals`], given this state's canonical JSON, which a caller that needs it
    /// anyway has already built: one serialization instead of two. A structural comparison
    /// would be cheaper still but is not exact: a statement ID compares without case and is
    /// written as given, and `-0.0 == 0.0` serializes two ways.
    #[must_use]
    pub fn equals_given(&self, canonical_json: &str, contribution: &Entity) -> bool {
        debug_assert_eq!(canonical_json, self.canonical_json());
        canonical_json == contribution.to_canonical_json()
    }
}

/// The canon resolution compares by: the resolvers [`Bound::embedded`] binds, and a map
/// from each non-canonical member of a cluster to its canonical member.
struct ClusterCanon<'a> {
    clusters: &'a BTreeMap<String, String>,
}

impl Canon for ClusterCanon<'_> {
    fn canonical_id(&self, id: &EntityId) -> EntityId {
        self.clusters
            .get(id.as_str())
            .and_then(|c| EntityId::parse(c).ok())
            .unwrap_or_else(|| id.clone())
    }

    fn resolver_for(&self, property: &EntityId) -> Option<&scatter_normalize::resolver::Resolver> {
        Bound::embedded().resolver_for(property)
    }
}

/// Resolves the contributions, in graph order, under the corrections. `None` when there
/// are no contributions.
#[must_use]
pub fn resolve(
    contributions: &[Contribution],
    corrections: &BTreeMap<StatementId, Correction>,
) -> Option<Resolved> {
    resolve_with(contributions, corrections, &BTreeMap::new())
}

/// [`resolve`], comparing properties and entity values by their clusters: `clusters`
/// maps each non-canonical member the contributions name to its cluster's canonical
/// member (0004 §6–§8). Stored IDs are not changed; a fused statement keeps the first
/// graph's.
#[must_use]
pub fn resolve_with(
    contributions: &[Contribution],
    corrections: &BTreeMap<StatementId, Correction>,
    clusters: &BTreeMap<String, String>,
) -> Option<Resolved> {
    let canon = ClusterCanon { clusters };
    let first = contributions.first()?;
    let mut entity = Entity::new(first.entity.id.clone(), first.entity.entity_type.clone());
    entity.datatype = contributions.iter().find_map(|c| c.entity.datatype.clone());
    let hasher = Hasher::local();

    merge_terms(&mut entity, contributions, &canon);

    // Statements: fuse by key across graphs, in the order first seen.
    let mut fused: Vec<(Statement, ResolvedStatement, bool)> = Vec::new();
    let mut index: BTreeMap<String, usize> = BTreeMap::new();
    for c in contributions {
        for s in c.entity.all_statements() {
            let suppressed =
                s.id.as_ref()
                    .is_some_and(|id| corrections.get(id) == Some(&Correction::Suppress));
            let key = statement_key(s, &canon);
            if let Some(&i) = index.get(&key) {
                let (base, prov, all_suppressed) = &mut fused[i];
                prov.graphs.push(c.graph.clone());
                if let Some(id) = &s.id {
                    prov.members.push(id.clone());
                }
                *all_suppressed &= suppressed;
                if !suppressed {
                    merge_references(base, s, &hasher);
                    if base.id.is_none() {
                        base.id.clone_from(&s.id);
                    }
                }
            } else {
                index.insert(key.clone(), fused.len());
                let mut base = s.clone();
                dedupe_references(&mut base, &hasher);
                fused.push((
                    base,
                    ResolvedStatement {
                        key,
                        graphs: vec![c.graph.clone()],
                        members: s.id.iter().cloned().collect(),
                    },
                    suppressed,
                ));
            }
        }
    }
    let mut statements = Vec::new();
    for (mut s, prov, all_suppressed) in fused {
        if all_suppressed {
            continue;
        }
        // A rank override on any member applies to the fused statement; the first
        // graph's rank otherwise, which is the local graph's when it asserts the statement.
        if let Some(Correction::Rank(r)) = prov
            .members
            .iter()
            .find_map(|m| corrections.get(m))
            .filter(|c| matches!(c, Correction::Rank(_)))
        {
            s.rank = *r;
        }
        entity
            .statements
            .entry(s.mainsnak.property.clone())
            .or_default()
            .push(s);
        statements.push(prov);
    }
    // `statements` is in fused order; `entity.statements` groups by property. Re-derive
    // the provenance list in the entity's own order so the two line up.
    let by_key: BTreeMap<String, ResolvedStatement> =
        statements.into_iter().map(|p| (p.key.clone(), p)).collect();
    let ordered: Vec<ResolvedStatement> = entity
        .all_statements()
        .map(|s| by_key[&statement_key(s, &canon)].clone())
        .collect();

    Some(Resolved {
        entity,
        statements: ordered,
        graphs: contributions.iter().map(|c| c.graph.clone()).collect(),
    })
}

/// Whether two links are to one page: the same normalized URL (0026 §1), or the same title
/// where neither names a URL. Both are of one site.
#[must_use]
pub fn same_page(a: &Sitelink, b: &Sitelink) -> bool {
    let sites = SiteRegistry::default_registry();
    match (sites.sitelink_key(a), sites.sitelink_key(b)) {
        (Some(a), Some(b)) => a == b,
        (None, None) => a.title == b.title,
        _ => false,
    }
}

/// Gives `link` the badges that `other`, a later graph's link to the same site, has and it
/// has not: none where the two are to different pages, since a badge is of a page. Two items
/// of one cluster are one badge, and the first graph's ID for it stays.
// 0026 §4 (A23)
fn merge_badges(link: &mut Sitelink, other: &Sitelink, canon: &ClusterCanon) {
    if other.badges.iter().all(|b| link.badges.contains(b)) || !same_page(link, other) {
        return;
    }
    let mut have: BTreeSet<EntityId> = link.badges.iter().map(|b| canon.canonical_id(b)).collect();
    for badge in &other.badges {
        if have.insert(canon.canonical_id(badge)) {
            link.badges.push(badge.clone());
        }
    }
}

/// Terms: the first graph wins a language; aliases are a union in order; the first graph
/// wins a sitelink's site, with the badges of every graph that links its page.
fn merge_terms(entity: &mut Entity, contributions: &[Contribution], canon: &ClusterCanon) {
    for c in contributions {
        for (lang, text) in &c.entity.labels {
            entity
                .labels
                .entry(lang.clone())
                .or_insert_with(|| text.clone());
        }
        for (lang, text) in &c.entity.descriptions {
            entity
                .descriptions
                .entry(lang.clone())
                .or_insert_with(|| text.clone());
        }
        for (lang, values) in &c.entity.aliases {
            let list = entity.aliases.entry(lang.clone()).or_default();
            for v in values {
                if !list.contains(v) {
                    list.push(v.clone());
                }
            }
        }
        for (site, link) in &c.entity.sitelinks {
            match entity.sitelinks.entry(site.clone()) {
                Entry::Vacant(v) => {
                    v.insert(link.clone());
                }
                Entry::Occupied(mut first) => merge_badges(first.get_mut(), link, canon),
            }
        }
    }
}

fn reference_hashes(s: &Statement, hasher: &Hasher) -> BTreeSet<String> {
    s.references
        .iter()
        .map(|r| r.hash.clone().unwrap_or_else(|| hasher.reference(r)))
        .collect()
}

fn dedupe_references(s: &mut Statement, hasher: &Hasher) {
    let mut seen = BTreeSet::new();
    s.references
        .retain(|r| seen.insert(r.hash.clone().unwrap_or_else(|| hasher.reference(r))));
}

fn merge_references(base: &mut Statement, other: &Statement, hasher: &Hasher) {
    let mut have = reference_hashes(base, hasher);
    for r in &other.references {
        let h = r.hash.clone().unwrap_or_else(|| hasher.reference(r));
        if have.insert(h) {
            base.references.push(r.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use scatter_wikibase_model::id::EntityId;
    use serde_json::json;

    fn entity(v: serde_json::Value) -> Entity {
        Entity::from_value(v).unwrap().entity
    }

    fn statement(
        p: &str,
        v: &str,
        id: Option<&str>,
        rank: &str,
        refs: &[&str],
    ) -> serde_json::Value {
        let mut s = json!({"mainsnak": {"snaktype": "value", "property": p,
            "datavalue": {"value": v, "type": "string"}, "datatype": "string"},
            "type": "statement", "rank": rank,
            "references": refs.iter().map(|r| json!({"snaks": {"P9": [{"snaktype": "value", "property": "P9",
                "datavalue": {"value": r, "type": "string"}, "datatype": "string"}]}, "snaks-order": ["P9"]})).collect::<Vec<_>>()});
        if let Some(id) = id {
            s["id"] = json!(id);
        }
        s
    }

    const M1: &str = "domain:example.org$00000000-0000-0000-0000-000000000001";
    const M2: &str = "domain:example.org$00000000-0000-0000-0000-000000000002";
    const L1: &str = "domain:example.org$00000000-0000-0000-0000-00000000000A";

    fn mirror() -> Entity {
        entity(json!({"type": "domain", "id": "domain:example.org",
            "labels": {"en": {"language": "en", "value": "example.org"}, "de": {"language": "de", "value": "example.org (de)"}},
            "aliases": {"en": [{"language": "en", "value": "example"}]},
            "claims": {"P1": [statement("P1", "a", Some(M1), "normal", &["r1"]),
                              statement("P1", "b", Some(M2), "normal", &[])]}}))
    }

    fn local() -> Entity {
        entity(json!({"type": "domain", "id": "domain:example.org",
            "labels": {"en": {"language": "en", "value": "Example"}},
            "aliases": {"en": [{"language": "en", "value": "ex"}, {"language": "en", "value": "example"}]},
            "claims": {"P1": [statement("P1", "a", Some(L1), "preferred", &["r1", "r2"])],
                       "P2": [statement("P2", "c", None, "normal", &[])]}}))
    }

    #[test]
    fn local_wins_terms_and_rank_and_statements_fuse() {
        let contributions = [
            Contribution {
                graph: "local".into(),
                entity: local(),
                upstream_id: None,
            },
            Contribution {
                graph: "mirror/internetdomains".into(),
                entity: mirror(),
                upstream_id: None,
            },
        ];
        let r = resolve(&contributions, &BTreeMap::new()).unwrap();
        let e = &r.entity;
        assert_eq!(e.labels["en"], "Example");
        assert_eq!(e.labels["de"], "example.org (de)");
        assert_eq!(e.aliases["en"], vec!["ex", "example"]);
        let p1 = &e.statements[&EntityId::parse("P1").unwrap()];
        assert_eq!(p1.len(), 2, "a fused with a, b kept");
        assert_eq!(
            p1[0].id.as_ref().unwrap().as_str(),
            L1,
            "the ID comes from the first graph"
        );
        assert_eq!(p1[0].rank, Rank::Preferred);
        assert_eq!(p1[0].references.len(), 2, "r1 deduplicated, r2 added");
        assert_eq!(r.statements.len(), 3);
        assert_eq!(
            r.statements[0].graphs,
            vec!["local", "mirror/internetdomains"]
        );
        assert_eq!(r.statements[1].graphs, vec!["mirror/internetdomains"]);
        assert_eq!(r.statements[2].graphs, vec!["local"]);
        assert_eq!(r.graphs, vec!["local", "mirror/internetdomains"]);
        assert!(!r.equals(&mirror()) && !r.equals(&local()));
    }

    #[test]
    fn a_single_source_resolves_to_itself() {
        let m = mirror();
        let r = resolve(
            &[Contribution {
                graph: "mirror/internetdomains".into(),
                entity: m.clone(),
                upstream_id: None,
            }],
            &BTreeMap::new(),
        )
        .unwrap();
        assert!(r.equals(&m));
        assert_eq!(r.canonical_json(), m.to_canonical_json());
        assert!(resolve(&[], &BTreeMap::new()).is_none());
    }

    #[test]
    fn corrections_apply() {
        let mut corrections = BTreeMap::new();
        corrections.insert(
            StatementId::parse(M2).unwrap(),
            Correction::Rank(Rank::Deprecated),
        );
        corrections.insert(StatementId::parse(M1).unwrap(), Correction::Suppress);
        let r = resolve(
            &[Contribution {
                graph: "mirror/x".into(),
                entity: mirror(),
                upstream_id: None,
            }],
            &corrections,
        )
        .unwrap();
        let p1 = &r.entity.statements[&EntityId::parse("P1").unwrap()];
        assert_eq!(p1.len(), 1, "the suppressed statement is gone");
        assert_eq!(p1[0].rank, Rank::Deprecated);
        // Suppressing one member of a fused statement leaves the other member's.
        let both = [
            Contribution {
                graph: "local".into(),
                entity: local(),
                upstream_id: None,
            },
            Contribution {
                graph: "mirror/x".into(),
                entity: mirror(),
                upstream_id: None,
            },
        ];
        let r = resolve(&both, &corrections).unwrap();
        let p1 = &r.entity.statements[&EntityId::parse("P1").unwrap()];
        assert_eq!(p1.len(), 2);
        assert_eq!(p1[0].id.as_ref().unwrap().as_str(), L1);
        assert_eq!(
            p1[0].references.len(),
            2,
            "the suppressed member's references are not merged"
        );
        assert_eq!(p1[1].rank, Rank::Deprecated);
        assert_eq!(
            r.statements[0].members.len(),
            2,
            "provenance still lists the suppressed member"
        );
    }

    /// Otherwise the rank comes from the highest-ranked mirror graph, in the same provider order as §4.4: "Otherwise the rank comes from the highest-ranked mirror graph" (0004 §8).
    #[test]
    fn rank_comes_from_the_highest_ranked_mirror_when_local_does_not_say() {
        let mut m1 = mirror();
        m1.statements
            .get_mut(&EntityId::parse("P1").unwrap())
            .unwrap()[0]
            .rank = Rank::Deprecated;
        let contributions = [
            Contribution {
                graph: "mirror/first".into(),
                entity: m1,
                upstream_id: None,
            },
            Contribution {
                graph: "mirror/second".into(),
                entity: mirror(),
                upstream_id: None,
            },
        ];
        let r = resolve(&contributions, &BTreeMap::new()).unwrap();
        let p1 = &r.entity.statements[&EntityId::parse("P1").unwrap()];
        assert_eq!(
            p1[0].rank,
            Rank::Deprecated,
            "the first mirror in provider order wins the rank"
        );
        assert_eq!(
            p1[0].id.as_ref().unwrap().as_str(),
            M1,
            "the ID comes from the highest-ranked graph that asserts it"
        );
        assert_eq!(
            p1[0].references.len(),
            1,
            "the second mirror's duplicate reference is dropped"
        );
        assert_eq!(
            r.statements[0].graphs,
            vec!["mirror/first", "mirror/second"]
        );
    }

    /// To remove the fused statement, every member is suppressed: "To remove the fused statement, every member is suppressed" (0004 §8).
    #[test]
    fn suppressing_every_member_removes_the_fused_statement() {
        let mut corrections = BTreeMap::new();
        corrections.insert(StatementId::parse(L1).unwrap(), Correction::Suppress);
        corrections.insert(StatementId::parse(M1).unwrap(), Correction::Suppress);
        let contributions = [
            Contribution {
                graph: "local".into(),
                entity: local(),
                upstream_id: None,
            },
            Contribution {
                graph: "mirror/x".into(),
                entity: mirror(),
                upstream_id: None,
            },
        ];
        let r = resolve(&contributions, &corrections).unwrap();
        let p1 = &r.entity.statements[&EntityId::parse("P1").unwrap()];
        assert_eq!(p1.len(), 1, "only b remains");
        assert_eq!(p1[0].id.as_ref().unwrap().as_str(), M2);
        assert_eq!(r.statements.len(), 2);
    }

    // 0029 A12: a DOI is one value in either case, so a local and a mirrored statement
    // of the bound property that differ only in case fuse; an unbound property's do not.
    #[test]
    fn a_bound_propertys_values_fuse_by_their_resolvers_key() {
        let doi = |p: &str, v: &str| {
            json!({"mainsnak": {"snaktype": "value", "property": p,
                "datavalue": {"value": v, "type": "string"}, "datatype": "external-id"},
                "type": "statement", "rank": "normal"})
        };
        let item = |claims: serde_json::Value| {
            entity(json!({"type": "item", "id": "WDQ5", "claims": claims}))
        };
        let contributions = [
            Contribution {
                graph: "local".into(),
                entity: item(json!({"WDP356": [doi("WDP356", "10.1000/abc")],
                                    "WDP1": [doi("WDP1", "abc")]})),
                upstream_id: None,
            },
            Contribution {
                graph: "mirror/wikidata".into(),
                entity: item(json!({"WDP356": [doi("WDP356", "10.1000/ABC")],
                                    "WDP1": [doi("WDP1", "ABC")]})),
                upstream_id: None,
            },
        ];
        let r = resolve(&contributions, &BTreeMap::new()).unwrap();
        let e = &r.entity;
        assert_eq!(e.statements[&EntityId::parse("WDP356").unwrap()].len(), 1);
        assert_eq!(e.statements[&EntityId::parse("WDP1").unwrap()].len(), 2);
    }

    /// The resolved view keeps every ID as the graph that asserted it wrote it (no rewriting
    /// by identity clusters): "It keeps every ID as the graph that asserted it wrote it" (0002 §3).
    #[test]
    fn keeps_every_id_as_the_graph_that_asserted_it_wrote_it() {
        let contributions = [
            Contribution {
                graph: "local".into(),
                entity: local(),
                upstream_id: None,
            },
            Contribution {
                graph: "mirror/internetdomains".into(),
                entity: mirror(),
                upstream_id: None,
            },
        ];
        let r = resolve(&contributions, &BTreeMap::new()).unwrap();
        // The fused "a" statement keeps the local graph's own ID, not a canonical one.
        let p1 = &r.entity.statements[&EntityId::parse("P1").unwrap()];
        assert_eq!(p1[0].id.as_ref().unwrap().as_str(), L1);
        // The mirror's own IDs survive as the fused statement's members, unrewritten.
        assert_eq!(
            r.statements[0].members,
            vec![
                StatementId::parse(L1).unwrap(),
                StatementId::parse(M1).unwrap()
            ]
        );
        // The mirror-only statement keeps the mirror's own ID.
        assert_eq!(p1[1].id.as_ref().unwrap().as_str(), M2);
        assert_eq!(
            r.statements[1].members,
            vec![StatementId::parse(M2).unwrap()]
        );
    }

    /// Where two graphs give one host different URLs for an entity, the local graph wins,
    /// then the provider order: "the local graph wins, then the provider order" (0002 §3).
    #[test]
    fn local_graph_wins_a_sitelink_then_the_provider_order() {
        let with_link = |url: &str| {
            entity(json!({"type": "item", "id": "Q1",
                "labels": {"en": {"language": "en", "value": "example.org"}},
                "sitelinks": {"example.org": {"site": "example.org", "title": "example.org", "url": url}}}))
        };
        let contributions = [
            Contribution {
                graph: "local".into(),
                entity: with_link("https://example.org/local"),
                upstream_id: None,
            },
            Contribution {
                graph: "mirror/internetdomains".into(),
                entity: with_link("https://example.org/mirror"),
                upstream_id: None,
            },
        ];
        let r = resolve(&contributions, &BTreeMap::new()).unwrap();
        assert_eq!(
            r.entity.sitelinks["example.org"].url.as_deref(),
            Some("https://example.org/local"),
            "the local graph wins the site"
        );
        // Without a local link, the provider order decides.
        let contributions = [
            Contribution {
                graph: "mirror/first".into(),
                entity: with_link("https://example.org/mirror"),
                upstream_id: None,
            },
            Contribution {
                graph: "mirror/second".into(),
                entity: with_link("https://example.org/second"),
                upstream_id: None,
            },
        ];
        let r = resolve(&contributions, &BTreeMap::new()).unwrap();
        assert_eq!(
            r.entity.sitelinks["example.org"].url.as_deref(),
            Some("https://example.org/mirror"),
            "the first provider in order wins the site"
        );
    }

    /// The badges of a link are those of every graph that links its page, two items of one
    /// cluster being one badge, and none of a graph that links another page (0026 §4, A23).
    #[test]
    fn a_links_badges_are_those_of_every_graph_that_links_its_page() {
        let from = |graph: &str, title: &str, badges: &[&str]| Contribution {
            graph: graph.into(),
            entity: entity(json!({"type": "item", "id": "WDQ1", "sitelinks": {
                "enwiki": {"site": "enwiki", "title": title, "badges": badges}}})),
            upstream_id: None,
        };
        let badges = |c: &[Contribution], clusters: &[(&str, &str)]| {
            let clusters = clusters
                .iter()
                .map(|(a, b)| ((*a).to_string(), (*b).to_string()))
                .collect();
            let r = resolve_with(c, &BTreeMap::new(), &clusters).unwrap();
            let link = &r.entity.sitelinks["enwiki"];
            let badges: Vec<String> = link.badges.iter().map(ToString::to_string).collect();
            (link.title.clone(), badges)
        };
        let all = [
            from("local", "Earth (planet)", &["Q7", "WDQ20"]),
            // The same page, written another way.
            from("mirror/first", "Earth_(planet)", &["WDQ20", "WDQ21"]),
            from("mirror/second", "Mars", &["WDQ22"]),
            from("mirror/third", "Earth (planet)", &["WDQ23", "WDQ21"]),
        ];
        let title = "Earth (planet)".to_string();
        let union = |ids: &[&str]| (title.clone(), ids.iter().map(ToString::to_string).collect());
        assert_eq!(badges(&all, &[]), union(&["Q7", "WDQ20", "WDQ21", "WDQ23"]));
        // Q7 is the same thing as WDQ23: one badge, under the first graph's ID.
        assert_eq!(
            badges(&all, &[("WDQ23", "Q7")]),
            union(&["Q7", "WDQ20", "WDQ21"])
        );
        // One graph's badges are as it has them.
        assert_eq!(badges(&all[3..], &[]), union(&["WDQ23", "WDQ21"]));
    }

    /// Statements, references and values are already IRI nodes, so one graph can annotate
    /// a node that another graph asserts: "one graph can annotate a node that another graph asserts" (0002 §3).
    #[test]
    fn one_graph_annotates_a_node_another_graph_asserts() {
        // The mirror asserts the "a" statement; the local graph annotates the same node
        // with an extra reference and a preferred rank, without restating its ID.
        let mut local_annotation = local();
        local_annotation
            .statements
            .get_mut(&EntityId::parse("P1").unwrap())
            .unwrap()[0]
            .id = None;
        let contributions = [
            Contribution {
                graph: "mirror/internetdomains".into(),
                entity: mirror(),
                upstream_id: None,
            },
            Contribution {
                graph: "local".into(),
                entity: local_annotation,
                upstream_id: None,
            },
        ];
        let r = resolve(&contributions, &BTreeMap::new()).unwrap();
        let p1 = &r.entity.statements[&EntityId::parse("P1").unwrap()];
        assert_eq!(
            p1.len(),
            2,
            "the annotated statement fused with the mirror's"
        );
        assert_eq!(
            p1[0].id.as_ref().unwrap().as_str(),
            M1,
            "the node stays the mirror's"
        );
        assert_eq!(
            p1[0].references.len(),
            2,
            "the local graph's reference annotates the mirror's node"
        );
        assert_eq!(
            r.statements[0].graphs,
            vec!["mirror/internetdomains", "local"],
            "both graphs assert the one node"
        );
        assert_eq!(
            r.statements[0].members,
            vec![StatementId::parse(M1).unwrap()],
            "only the mirror's member has an ID"
        );
    }
}
