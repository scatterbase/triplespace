# 0116. Inverse properties, subproperties and transitive properties

- **Status:** Proposed
- **Date:** 2026-12-02
- **Updated:** 2026-12-09 (A7)
- **Author:** James Hare / Claude Fable
- **Uses:** [0003](0003-statement-ui.md), [0004](0004-identity-clusters-and-equivalence.md), [0031](0031-property-constraints.md), [0070](0070-shallow-entity-mirroring.md), [0071](0071-derived-statements-from-mirrored-pages.md), [0082](0082-source-form-and-the-shared-view.md), [0114](0114-badges.md), [Wikibase data model and ontology contract](../api/wikibase-compat.md)

## Context

Some properties come in pairs that say one thing from two ends. On the news-clippings tenant an item for a work carries *cited by wiki page* (`P14`) with a remote page as its value, such as `remote:wikimedia:enwiki-p84699472` ([0110](0110-remote-pages-and-revisions.md) §1); the same fact, read from the page, is that the page *cites work* the item. Wikibase leaves both ends to editors: each is asserted separately, a bot or a gadget keeps them in step, and Wikidata's *inverse* constraint reports the ones that are missing. On a stock Wikibase the remote page's entity would show nothing until someone wrote the second statement.

By December 2026 Triplespace had the parts of an answer and not the answer:

- **Projected statements** existed as a design for pages only ([0038](0038-page-metadata-and-categories.md) §2): derived facts that are never records, go when their source goes, fuse with an identical asserted statement and name their source in provenance. Their sources were category mappings and a thread's status. Nothing projected a statement from one entity onto another, and none of it was built.
- **The inverse constraint** ([0031](0031-property-constraints.md) §2) reports a missing inverse and writes nothing; and it is checked for the referring entity only, "since nothing re-resolves referrers".
- **Derived graphs** ([0071](0071-derived-statements-from-mirrored-pages.md)) had shown how a tenant's statements about an entity it does not own are stored and composed: a reverse index by subject, a tenant overlay row for a shared subject, recomposition of the subjects as tier-2 work, name-based statement IDs so that corrections survive.
- **The reference index** `view.entity_ref` records that one entity refers to another, not by which property ([0013](0013-postgres-storage.md) A108), so it cannot answer "which statements with this property name me" without reading each referrer.

James asked on 2026-12-02 whether projections could support the first case. They could not: the statement had no design. This ADR is that design. Claude put five choices to him and he made each, then confirmed the seven calls Claude had made in the first draft and answered three of its open questions, which widened the ADR from inverses to subproperties and transitive properties.

### Direction

James's direction, from the design discussion of 2026-12-02:

- **"I would then like to go to [the remote page] and see a 'cites work' claim with a value of Q586289 that is automatically inferred because it is obviously true that if X 'cited by wiki page' Y, then Y 'cites work' X. This is one of the applications of projection."**
- **"Materialise."** Of whether the statement is stored in the view or worked out when the target is read.
- **"Projected claims appear in Wikibase JSON and RDF, with provenance information as reference snaks."**
- **"Qualifiers/references/rank carry over, and deprecated source statements can project if they are marked as deprecated."**
- **"Asserting the inverse by hand fuses."**
- **"Mirrored entities can be targets."**
- **"All confirmed."** Of the calls in the first draft: only the tenant's local and derived graphs project; main snaks with entity values only, on entity subjects, and page statements do not project; a projected statement never projects, so pairs cannot echo; a source that is deleted, hidden or read-restricted projects nothing; projected statements rank after the local graph and before derived graphs; `inferred-from` may bind several properties, the first whose data type takes the source being used; no cap on one target's projected statements.
- **"Yes."** Of three open questions in the first draft: whether the reference should also name the source statement; whether statements on, or naming, forms and senses project; and whether transitive properties and subproperties are projected the same way rather than left to queries.

## Decision

### 1. An inverse is declared on the property, read by role (uses 0003 §7 and 0031 §1)

*Current text: [06](../architecture/06-statements-and-properties.md) §1.2, §7.1.*

### 2. Which statements project (extends 0110 §9)

*Current text: [06](../architecture/06-statements-and-properties.md) §7.2; [13](../architecture/13-mirrored-pages.md) §1.7.*

### 3. The projected statement (extends 0038 §2)

*Current text: [06](../architecture/06-statements-and-properties.md) §1.2, §5.3, §7.3.*

### 4. Resolution, fusion and corrections (extends 0002 §3; uses 0004 §8 and 0002 §7)

*Current text: [05](../architecture/05-providers-and-ingest.md) §1.4; [06](../architecture/06-statements-and-properties.md) §7.4.*

### 5. Recomposing the target (extends 0083 §2)

*Current text: [03](../architecture/03-storage-caches-and-search.md) §6.2; [06](../architecture/06-statements-and-properties.md) §7.5.*

### 6. Storage (extends 0013 §5.6 and §7)

*Current text: [03](../architecture/03-storage-caches-and-search.md) §4.4, §5, §6.1, §7.*

### 7. Output and the API (extends 0012 §5)

*Current text: [06](../architecture/06-statements-and-properties.md) §7.6.*

### 8. Crates (extends 0005 §2)

*Current text: [22](../architecture/22-crates-and-stack.md) §2.1.*

### 9. Subproperties

*Current text: [06](../architecture/06-statements-and-properties.md) §1.2, §7.7.*

### 10. Transitive properties (uses 0114 §2 and 0070 §2.3)

*Current text: [06](../architecture/06-statements-and-properties.md) §1.2, §7.8.*

### 11. How the three combine

*Current text: [06](../architecture/06-statements-and-properties.md) §7.9.*

## Alternatives considered

- **Work the statement out when the target is read,** as a `class` badge is ([0114](0114-badges.md) §2). It needs no table and no fan-out, but the statement would be on the page and nowhere else: not in the entity's JSON or RDF, so not in SPARQL, search, constraints or a dump. James chose to materialise it.
- **Write the inverse as a record,** by a job that asserts it in the local graph, as a bot does on Wikidata. The statement would then have two definitions that can disagree, and removing the source would leave it behind. A projected statement has one source and cannot go stale.
- **Read the declaration from the *inverse* constraint** (Q21510855) rather than from *inverse property*. A constraint says what editors ought to assert; a mirrored Wikidata carries thousands, and binding the constraint roles would then turn projection on as a side effect. A role of its own keeps the switch separate.
- **A reasoner run to a fixpoint,** in which every projected statement may project again until nothing new follows. It is the complete answer and has no bound a composer can keep: one edit could recompose a tenant. Three passes in a fixed order (§11) and a depth limit give statements whose every source can be named, at the cost of some that a full closure would add; those stay a query's to find.
- **Find the sources through `view.entity_ref`.** The index has no property column since [0013](0013-postgres-storage.md) A108, and composing a target would read every source entity. Rows written by the source's composer, holding the statement whole, make the target's composition one index probe.
- **Refuse an asserted inverse** with `ts-derived-property`, as a thread's status is refused ([0038](0038-page-metadata-and-categories.md) §9). That rule exists because a status has one place it is set. An inverse imported from Wikidata, or written before the pair was declared, is an ordinary statement, and fusing it loses nothing.

## Consequences

- **An inverse is stated once.** The work's item says which page cites it; the page's entity says which works it cites; an editor maintains one of them.
- **A referrer's change now recomposes what it refers to,** for declared pairs in a tenant's own graphs only. The rule that references never drive composition ([0082](0082-source-form-and-the-shared-view.md) §5) keeps holding for clusters and for mirrors, and what is recomposed is bounded by what the tenant asserted.
- **Keyed entities become present by being named.** A remote page that many works cite has a page with statements though nobody edited it, and is listed by `list=allpages` in its namespace.
- **A tenant gets overlay rows it did not write.** Projecting onto a mirrored entity makes an overlay row for it, composed from the shared graphs and the projected statements.
- **The inverse constraint is satisfied without a bot** wherever the pair is declared, since the checker reads the resolved view.
- **A consumer of the JSON or RDF cannot tell a projected statement from an asserted one except by its reference.** That is why the reference is added, and why a tenant that wants it binds `inferred-from`.
- **A heavily cited target is a large entity.** A page that ten thousand works are said to cite carries ten thousand statements, and nothing caps them.
- **A transitive property multiplies statements.** A chain of *n* entities projects up to *n*²/2 statements across them, within the depth limit, and a change in the middle of a chain recomposes everything that reaches it. A tenant declares a property transitive knowing that.
- **Projection is not complete.** Chains stop at `entities.closure_depth` links, at a qualified or deprecated link, and at the edge of the tenant's own graphs; what lies past them is true and unstated.
- **The projection waits on what it rests on.** Role bindings exist ([0003](0003-statement-ui.md) A21); the composer's tables and the worker exist; projected statements of any kind ([0038](0038-page-metadata-and-categories.md) §2) and the `derived` entry of the provenance response are not built, and this ADR's are the first to need them.

## Open questions

- **Q1. Statements a mirror or an entity source asserts.** They project nothing (§2), which James confirmed. Whether a tenant may later turn projection on for a mirror's statements, as `constraints.scope` widens checking to `all` ([0031](0031-property-constraints.md) §2), and whether as a batch job over chosen properties.
- **Q2. Page statements as sources.** They project nothing (§2), which James confirmed. A statement on a document page names an entity, and its inverse would need the page as a value, which no data type takes; whether a page's remote key or a page data type should later stand for it.
- **Q3. Links with qualifiers, and deprecated links.** §10 chains neither. Whether a qualified link should chain with its qualifiers dropped, or where every link carries the same ones, and whether a chain through a deprecated link should project a deprecated statement, as a deprecated source does through an inverse (§3).
- **Q4. Declaring a property transitive.** §10 reads it from the property's class, through a role that names an item. Role bindings as built take properties only ([0003](0003-statement-ui.md) A21), as `subject-page` already needs them not to; whether to widen the binding, or to declare transitivity some other way.
- **Q5. The depth.** §9 and §10 use `entities.closure_depth`, the shallow mirror's setting ([0070](0070-shallow-entity-mirroring.md) §2.3), as `class` badges do. Whether projection wants a depth of its own.
- **Q6. Property chains.** Whether a statement implied by two different properties in sequence (a work's author's employer) is ever projected, or always a query.

## References

- [0038](0038-page-metadata-and-categories.md) §2, projected statements; [0071](0071-derived-statements-from-mirrored-pages.md) §5, §7, §12, the pattern this follows.
- [0110](0110-remote-pages-and-revisions.md), the keyed type of the first case.
- Wikidata: *inverse property* (P1696), *subproperty of* (P1647), *inferred from* (P3452), the *inverse* constraint (Q21510855).

## Amendment log

### A1. The projected contribution comes last, an entity no graph holds is served from the rows, and `derived` is a list

- **Date:** 2026-12-03
- **Source:** Direct: Claude, while building the inverse projection, 2026-12-03; confirmed by James, 2026-12-03
- **Change:** amends §4; extends §2, §6 and §7
- **Summary:** Four calls made while building the first slice (inverse properties only), which James confirmed. **Order (§4):** the projected statements are an entity's last contribution, after its mirrors and entity sources and not only after the local graph. The decision named the local graph alone; the code that checks who may read an entity takes the graph it is served from to be its first contribution, which a projected contribution placed before a mirror would become for a mirrored target, and a statement a mirror also asserts keeps the mirror's ID this way. **A target no graph holds (§2):** a keyed entity that is present only because a statement is projected onto it has no record, so no page ID and no row of `view.entity`; its statements are read from `view.projected_statement` when it is served (`wbgetentities`, the page bundle, the provenance response), and it is not in search, RDF or the reports until a graph holds it. Open: whether such an entity should be given a page ID and a row, which needs a record or a new rule for page IDs. **`source_version` (§6):** holds the offset of the source's local record when the row was written, since the composed version is not known until the source's row is written. **`derived` (§7):** the provenance entry is a list of `{kind, entity, statement, property}`, since two source statements can project the same statement. Chapter text: 06 §7.2, §7.4, §7.6; 05 §1.4; 03 §4.4.

Replaced text: 06 §7.4; 05 §1.4.

### A2. A changed declaration is reconciled through the composition queue

- **Date:** 2026-12-03
- **Source:** Direct: Claude, while building the declaration batch job, 2026-12-03; confirmed by James, 2026-12-03
- **Change:** extends §5 and §6
- **Summary:** Three calls made while building what §5 calls a batch job with progress, which James confirmed. **The batch is the composition queue.** No job kind is added: a new table, `view.projection_rule`, holds the rules last applied; the composer compares it with the declarations when a property of the tenant is composed or removed and when the binding of `inverse-property` changes, and queues the composition of every entity that uses a property whose rules differ. Progress is the queue's lag, as for any composition work, where a job would have had a row and a page of its own. **The reference roles.** Rebinding `inferred-from` or `inferred-from-statement` queues every entity that projects a statement. **Shared declarations.** A declaration on a property that only the shared view holds, such as a mirrored Wikidata property's, is composed for no tenant, so a change to it is seen when the tenant's rules are next compared and until then reaches a statement when its entity is next composed. A rebuild clears the table with the tenant's rows. Chapter text: 06 §7.5; 03 §4.4, §5.

### A3. The refusal is the Action API's, and an echoed projected statement writes nothing

- **Date:** 2026-12-03
- **Source:** Direct: Claude, while building the `ts-derived-statement` refusal, 2026-12-03; confirmed by James, 2026-12-03
- **Change:** extends §7
- **Summary:** Three calls made while building the refusal, which James confirmed. **Where it is checked.** In the Action API's one write path, which every statement module and `wbeditentity` goes through; the change-set API is not checked, where a `remove` of a statement ID the local graph does not assert already removes nothing and an `override` is the correction §4 allows. **What the error carries.** `derived`, the `{kind, entity, statement, property}` the provenance response gives the statement, beside the code and a message naming the source statement; and a change of rank alone is written as the rank override, not refused. **An entity no graph holds.** An edit that echoes a projected statement unchanged writes nothing for it, where it would otherwise have become a local statement under the projected ID, kept when its source went; a change of its rank is refused, since the entity has no record for a correction to stand in, which waits on A1's open point about giving such an entity a row. Chapter text: 06 §7.6.

### A4. An ACL change queues what it encloses

- **Date:** 2026-12-03
- **Source:** Direct: James, review of the first slice, 2026-12-03 ("Work on this", of a source restricted after it is composed); the scope is Claude's, while building it, unconfirmed
- **Change:** extends §2
- **Summary:** §2 has a hidden entity project nothing, and the first slice tested that only when the entity was composed. An ACL that is written, changed or retired now queues the composition of what it encloses: an entity's own ACL the entity, a set's its members before and after, a namespace's or a graph's every entity that projects a statement or uses a property with a rule. The tenant's own ACL queues nothing, since a private tenant's entities are as private as their targets. Open for James: a restriction on one statement or on a property is not tested when projecting, and a restriction that expires has no record to queue from, so both follow only when the entity is next composed. Chapter text: 06 §7.2.

### A5. A bulk load keeps the block path, and a queued key is applied once

- **Date:** 2026-12-03
- **Source:** Direct: James, review of the measurement, 2026-12-03 ("Go ahead with 1 and 2")
- **Change:** amends §5
- **Summary:** §5 had a bulk load compose its targets set-based with the rest of its block, and the first slice composed every block of a projecting tenant record by record. Measured on 20,000 items, that cost seven times the load with the role unbound where no statement projected, and twenty-two times where every item did. Two changes, which James chose from three proposed: the block path is kept for the entities that neither project a statement, carry one nor are properties, with the rules read once for the block; and the worker that claims a queued item claims every other waiting item for the same key, so a target queued by each of its sources is composed once (a new index, `projection_work_key`, on the queue, which serves every consumer). Not taken: writing the projected rows of the entities that do project set-based with the block. Measurements: `docs/testing/performance.md` §13. Chapter text: 06 §7.5; 03 §4.4.

Replaced text: 06 §7.5.

### A6. A read restriction withdraws what its targets project in its own transaction

- **Date:** 2026-12-07
- **Source:** Direct: James, 2026-12-07, chose withdrawal when the restriction is applied over a filter when the target is read ("Yes, build the write-time withdrawal"), after the attack battery once read a projection of an entity restricted a moment before
- **Change:** extends §2
- **Summary:** A4 queued the composition of what an ACL encloses, so a statement projected from a restricted entity was served on its target until the worker composed the source: 0.5 to 0.9 seconds on an idle server, by measurement, the queue's lag on a busy one and without end with no worker. An entity is resolved from `view.projected_statement` when it is read, so the transaction that applies an ACL restricting `read` now deletes the rows whose source the ACL hides and queues each entity they were projected onto, and no read falls in between. An entity's own ACL is tested as composition tests it; a set's takes its members' rows; a namespace's or a graph's takes every row of the tenant, and composition writes back those that still project. A filter on read was the alternative: a permission test per source on every read of a target, the reader's permissions carried through the resolver that composition also uses, and nothing for the target's derived rows. Those rows (the target's statements in search, RDF and the reports) still follow by the queue's lag. Chapter text: 06 §7.2.

Replaced text: in 06 §7.2, nothing removed; the rule gains the sentence on withdrawal.

### A7. A restriction that expires is queued by the sweep

- **Date:** 2026-12-09
- **Source:** Direct: James, design discussion of 2026-12-09
- **Change:** amends §2
- **Summary:** A `read` restriction that lapses by its expiry queues the composition of what it encloses through the sweep of 0118 A14, as a record that retired it would have. A4 left this to the next composition of the entity, since an expiry has no record to queue from. A restriction on one statement or on a property stays untested when projecting, as A4 has it. Not built. Chapter text: 06 §7.2.

Replaced text: 06 §7.2.
