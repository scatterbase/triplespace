# 0029. Resolver namespaces

- **Status:** Proposed
- **Date:** 2026-09-27
- **Updated:** 2026-12-31 (A13)
- **Author:** James Hare / Claude Fable
- **Uses:** [0002](0002-source-graphs-and-mass-ingest.md), [0004](0004-identity-clusters-and-equivalence.md), [0023](0023-moderation.md), [0026](0026-sitelinks.md), [0028](0028-tenancy-policy.md)

## Context

Many things carry an identifier that is unique by convention but is not the thing itself: a DOI names a publication, an ORCID a researcher, an ISBN an edition, a Handle whatever its registrant says. [0009](0009-keyed-entity-types-and-domain.md) and [0017](0017-entity-id-grammar.md) considered making DOI a **keyed entity type**, so that `doi:10.1000/xyz` would be an entity in its own right, and left it open: its grammar and normalizer were unsettled, and it was not clear that a DOI should be a subject rather than a value.

James's proposal is different in kind. A **resolver prefix** is a namespace that *looks up* an entity by a value: `DOI:10.1000/xyz` is not a page about the DOI, it is a way of reaching the item that carries that DOI. The namespace is tied to a property. If exactly one entity has that property with that value, and that entity has no other value for the property, the reader is sent to it. Some resolvers fold case (DOIs are case-insensitive by definition), some do not.

The instance already has every part of this. [0013](0013-postgres-storage.md) §5.2's `view.identifier` indexes every normalized external-identifier value in the resolved view by property, so that "which entity has DOI *x*" is one lookup; [0004](0004-identity-clusters-and-equivalence.md) §7 defines per-property normalizers for `external-id` values, DOI lowercasing among them; [0009](0009-keyed-entity-types-and-domain.md) §1–2 defines what a key grammar and normalizer are; [0008](0008-namespaces-and-document-pages.md) §1 makes a namespace a registry entry with a kind and a normalizer; and [0003](0003-statement-ui.md) §7 binds properties from any provider to roles. What is missing is the namespace kind that ties them together.

## Decision

### 1. A resolver is a namespace bound to a property (extends 0003 §7; settles 0009 Q6 and 0017 Q6)

*Current text: [06](../architecture/06-statements-and-properties.md) §3.1.*

### 2. The `resolver` namespace kind (extends 0008 §1 and §3)

*Current text: [06](../architecture/06-statements-and-properties.md) §3.2.*

### 3. Resolution

*Current text: [06](../architecture/06-statements-and-properties.md) §3.3.*

### 4. Where resolvers appear

*Current text: [06](../architecture/06-statements-and-properties.md) §3.4.*

### 5. A resolver bound to sitelinks (uses 0026 §2)

*Current text: [06](../architecture/06-statements-and-properties.md) §3.5.*

### 6. API (extends 0012 §5)

*Current text: [18](../architecture/18-api.md) §2.3, §3.2, §3.3.*

### 7. UI (extends 0010 §3)

*Current text: [19](../architecture/19-site-ui.md) §2.1, §6.4.*

### 8. Configuration and registry (extends 0015 §3 and §5)

*Current text: [23](../architecture/23-configuration-and-registry.md) §2.2, §4.4, §5.2.*

### 9. Crates (amends 0005 §2)

*Current text: [22](../architecture/22-crates-and-stack.md) §2.1.*

## Consequences

- **A DOI is a way to find a thing, not a thing.** Citation data keeps its items, and `DOI:10.1000/xyz` is a stable, human-readable address for "the item with this DOI" that survives merges, redirects and changes of canonical ID.
- **Resolvers and identifier normalization are one mechanism.** Declaring a resolver fixes how its property's values compare everywhere, which removes a class of near-duplicates (case variants of one DOI) from fusion and lookup at once.
- **Nothing is guessed.** Every non-unique case is a page a person can act on, which is also where duplicates surface.
- **Properties from any provider serve**, through roles, so a tenant that mirrors Wikidata gets a working DOI resolver from `WDP356` without a local property.
- **The keyed-type question for DOI closes**, and the pattern for the next identifier is clear: if it names a thing the tenant wants to describe directly, it is a keyed type; if it names a thing that already has an item, it is a resolver.
- **One more namespace kind, no new table, no RDF.**

## Open questions

- **Q1. Namespace numbers.** *Settled by the numbering policy of 0008 A17.*
- **Q2. Resolvers across tenants.** Whether a resolver at the farm base should search every tenant's identifiers under a `search.farm_wide` policy ([0028](0028-tenancy-policy.md) §9).
- **Q3. Resolving to non-canonical members.** When the entity found is a non-canonical cluster member, the redirect goes to the canonical entity ([0004](0004-identity-clusters-and-equivalence.md) §4); whether the page should say so.
- **Q4. Grammar strictness for DOI.** The suffix may contain almost any character; whether to accept everything after `10.xxxx/` or apply Crossref's practical limits.
- **Q5. Which candidates ship.** `orcid`, `isbn` and `handle` are drafted; `arxiv`, `pmid`, `viaf` and `isni` are obvious next ones.

## References

- [DOI Handbook: DOI names are case-insensitive](https://www.doi.org/doi-handbook/HTML/doi-name-syntax.html)
- [Wikibase: `Special:ItemByTitle`](https://www.wikidata.org/wiki/Special:ItemByTitle), [`Special:GoToLinkedPage`](https://www.wikidata.org/wiki/Special:GoToLinkedPage) and [`Special:ItemDisambiguation`](https://www.wikidata.org/wiki/Special:ItemDisambiguation)
- [Wikidata: formatter URL (P1630)](https://www.wikidata.org/wiki/Property:P1630) and the `wdtn:` normalized-value predicates
- `docs/registry/resolvers.toml`

## Amendment log

### A1. Crate table

- **Date:** 2026-09-27
- **Source:** 0005 §2
- **Change:** supersedes §9
- **Summary:** 0005 §2 is the one crate table CI checks, and carries every change this section listed (0005 A25).

Replaced text: §9 of this ADR.

### A2. Main-namespace titles resolve last

- **Date:** 2026-09-29
- **Source:** 0038 §8
- **Change:** extends §6
- **Summary:** With the main namespace implemented, `/resolve` tries main-namespace titles last, after every form above. A bare ID still reaches its entity first; a main-namespace page with the same title is returned in an `also` field.

### A3. Namespace kinds name models

- **Date:** 2026-09-30
- **Source:** 0041 §4
- **Change:** amends §2
- **Summary:** The kinds beside `resolver` are now `pages`, `reserved` and `virtual`: entity view, document, composite and thread namespaces are `pages` namespaces told apart by content model. `resolver` stays a kind, because a resolver namespace holds no pages and so has no model.

Replaced text: §2 of this ADR.

### A4. Special pages for the item form and disambiguation

- **Date:** 2026-10-01
- **Source:** 0047 §5, §9
- **Change:** extends §3
- **Summary:** The item form is `Special:NewItem` with `statement={property}:{key}` filled in, and the disambiguation page uses `Special:ItemDisambiguation`'s layout.

### A5. Notation scheme names

- **Date:** 2026-10-01
- **Source:** 0048 §2
- **Change:** extends §2, §6
- **Summary:** Scheme names join the one namespace of keyed-type and resolver names, and `/resolve` tries a notation key after keyed IDs and before resolver strings.

### A6. Converted to the 0050 format

- **Date:** 2026-10-01
- **Source:** 0050 §13
- **Change:** consolidates §1–9
- **Summary:** A1–A5 were folded into the Decision. The open questions were numbered. No decision changed. Before this, A2–A4 were blockquotes, and A5 was recorded only in 0048. The file before conversion is commit `0b26a3a`.

### A7. Entity sources

- **Date:** 2026-10-08
- **Source:** 0078 §3, §5
- **Change:** extends §2, §6
- **Summary:** Registry provider slugs and, per tenant, the tenant's entity-source names join the one namespace of keyed-type, resolver and notation scheme names; `wikidata:Q42` is an input form of `WDQ42`. A source may not take a registry name, and a registry name added later is shadowed on a tenant whose source has it. An entity source's namespace is a `resolver` namespace with its own lookup. `/resolve` tries source IDs with the other entity IDs.

### A8. Thread talk is `virtual`

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** corrects §2
- **Summary:** Drop "as Thread talk is": `Thread talk` has been `virtual` since 0049 §2, so it is no longer the example of a `reserved` talk namespace. A resolver's paired talk namespace stays `reserved` and empty. (PENDING E14)

Replaced text: §2 of this ADR.

### A9. Notation keys resolve; other bare keys are suggestions

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** amends §6
- **Summary:** The `/resolve` order of 0012 §5 folds §6's step: a string that normalizes to a notation key (0048 §2) resolves, as the one exception to the bare-key rule; any other bare string that normalizes to a valid key of a resolver is returned as a suggestion, not resolved. The order stays entity IDs (source IDs among them), keyed-type IDs, notation keys, resolver-prefixed strings, main-namespace titles. (PENDING E40)

Replaced text: §6 of this ADR.

### A10. Current text relocated to the architecture chapters

- **Date:** 2026-10-09
- **Source:** 0050 §14
- **Change:** relocates §1–§9

### A11. A DOI is percent-decoded only when written as a URI

- **Date:** 2026-11-06
- **Source:** Direct: James, choosing between the fixes for the DOI normalizer's idempotence, 2026-11-06; Claude wrote the details while building it, unconfirmed
- **Change:** amends §1
- **Summary:** The normalizer percent-decoded every input, so the key was not a fixed point: `10.1000/%2541` became `10.1000/%41` and then `10.1000/A`. James chose to decode only URL forms; a bare DOI is taken as written, so a `%` in it is a character of the DOI, as the DOI Handbook allows. Two details are Claude's, for James to confirm: the `doi:` prefix counts as a URI form and is decoded too, and a bare DOI with `%` that was decoded before (`10.1000/%58yz` was `10.1000/xyz`) now keeps it, which changes the stored key of any such value at the next rebuild. Folded at 06 §3.1.

Replaced text: 06 §3.1.

### A12. Resolver pages and `GET /resolve`, as built

- **Date:** 2026-11-22
- **Source:** Direct: James, 2026-11-22, confirming the binding to `WDP356` through the `wikidata` field, raw titles with underscores kept, the `404` pages and the uncached `303`, and directing that DOIs and other case-insensitive resolvers' values normalize to lowercase. The rest (the response shapes and statuses, the migration's reach, the create link for signed-in readers only), Claude, while building resolver pages and `GET /resolve` (SCA-459), 2026-11-22; unconfirmed
- **Change:** extends §1, §3, §6
- **Summary:** Until a tenant can bind roles of its own, a role-bound resolver binds Wikidata's property for its role, named by a new `wikidata` field in `resolvers.toml` (`P356` for DOI), in the mirrored form `WDP356`, as the statement UI reads its roles; a local DOI property is not bound. A bound property's values are compared by the resolver's key everywhere: `view.identifier` keys them so, a match key's lookup reads them so, and statement fusion, the merge of an identical statement on write and an import's diff compare them so, so a DOI written in either case is one value; the stored value is kept as its graph wrote it. A migration re-keyed the bare ASCII DOIs already indexed (all but a few of Wikidata's); any other row takes its key when its entity is next composed, or by `triplespace rebuild`. `GET /resolve` answers every resolver match with `200`, an invalid key included (`invalid`, why), with `key`, `external`, the bound `properties` and either `target` or `candidates`, at most 50, each with its `values`; a string that names nothing is `404 unresolved`, with `suggestions` for a bare keyed-type key. Only resolvers bound to a property serve; the `URL:` resolver (§5), source IDs (0078 §5) and `redirected_from` are not built. The site reads a resolver title as the path gives it, underscores kept, since the grammar decides what a key holds; the no-entity and invalid-key pages are `404`s, as a missing page is; *Create an item with this DOI* is shown to a signed-in reader, as `Special:NewItem` admits one; and the `303` is not cached. The identity line's "Reached via DOI …" is not drawn yet. Chapter text: 06 §3.1, §3.3; 18 §3.3.

### A13. A sitelink's URL is not unique in the table; the lookup gives it to one entity

- **Date:** 2026-12-31
- **Source:** Direct: Claude, while building the fixes of the 2026-12-31 review, 2026-12-31; unconfirmed
- **Change:** corrects §5
- **Summary:** The resolver bound to sitelinks still finds one entity for a URL, and the reason given for it was no longer so: `view.sitelink` has a row for each entity that holds the URL (0026 A11), and which of them has the page is decided at the read (06 §4.5). `resolvers.toml` said the same in a comment. Chapter text: 06 §3.5.

Replaced text: 06 §3.5.
