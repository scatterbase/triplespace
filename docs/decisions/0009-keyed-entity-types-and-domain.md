# 0009. Keyed entity types and Domain

- **Status:** Proposed
- **Date:** 2026-09-26
- **Updated:** 2027-01-01 (A21)
- **Author:** James Hare / Claude Opus
- **Uses:** [0000](0000-init.md), [0006](0006-log-integrity-and-erasure.md), [0008](0008-namespaces-and-document-pages.md), [Wikibase data model and ontology contract](../api/wikibase-compat.md)

## Context

Every entity type in Triplespace so far has a **minted** ID. `Q5` was minted by the instance, and `WDQ42` was minted by Wikidata ([0002](0002-source-graphs-and-mass-ingest.md) §1). Two IDs can denote the same thing, and [0004](0004-identity-clusters-and-equivalence.md) exists to work out when they do.

Some things already have an identifier that is unique by construction. An Internet domain name is one: `en.wikipedia.org` denotes exactly one domain, and the name is the identity criterion. Minting `Q77` for it only creates a second identifier that has to be kept in step with the first.

[internetdomains.wiki](https://internetdomains.wiki/) is a Wikibase about Internet domains. Each of its domain items carries the domain name as a value, one to one. Triplespace should be able to mirror it as a remote Wikibase ([0002](0002-source-graphs-and-mass-ingest.md)) without using its item IDs as the names of domains.

Domains are also a bulk-ingest target. Citation data carries URLs, and every URL names a domain. Ingest should be able to say things about a domain without first looking up or allocating an ID for it.

## Decision

### 1. Keyed entity types

*Current text: [04](../architecture/04-entities-and-identifiers.md) §3.1, §3.10.*

### 2. The Domain key

*Current text: [04](../architecture/04-entities-and-identifiers.md) §3.6.*

### 3. IDs, JSON and values

*Current text: [04](../architecture/04-entities-and-identifiers.md) §3.2.*

### 4. A Domain exists because its key is valid

*Current text: [04](../architecture/04-entities-and-identifiers.md) §3.3.*

### 5. Terms

*Current text: [04](../architecture/04-entities-and-identifiers.md) §3.6.*

### 6. IRIs under `scatter.red`

*Current text: [04](../architecture/04-entities-and-identifiers.md) §3.5.*

### 7. Log keys are surrogates

*Current text: [04](../architecture/04-entities-and-identifiers.md) §3.4.*

### 8. Keyed types rank first in identity clusters (amends 0004 §4)

*Current text: [04](../architecture/04-entities-and-identifiers.md) §3, §4.1, §4.4.*

### 9. Key-mapped providers (amends 0002 §4 and §5)

*Current text: [05](../architecture/05-providers-and-ingest.md) §2, §4.1, §4.2, §8.4, §8.6.*

### 10. Operations

*Current text: [04](../architecture/04-entities-and-identifiers.md) §3.3, §4.10.*

### 11. The Domain namespace

*Current text: [10](../architecture/10-pages-and-content-models.md) §1.4, §3.7.*

### 12. Crates (amends 0005 §2)

*Current text: [22](../architecture/22-crates-and-stack.md) §2.1.*

## Consequences

- **Domains need no ID allocation.** Bulk ingest of domains is idempotent and needs no lookups, which suits URL-heavy citation data.
- **Two instances share Domain IRIs.** Their RDF about the same domain uses the same subject without an alignment step.
- **The `scatter.red` domain carries more weight.** It now names data subjects, not just vocabulary terms and content-derived claim IDs. What it serves at those IRIs becomes a commitment of its own.
- **Stock Wikibase clients will not understand Domain values.** `wikibase-domain` is a new data type and `domain` a new entity type. Tools like Pywikibot read the raw JSON but cannot format or validate these values.
- **Every present Domain costs a surrogate and a mapping record.** Erasability is worth that, but it adds an index lookup to every write.
- **Canonical IRIs can move to a Domain.** When a local item is linked to a Domain, its canonical IRI changes (§8). Consumers have to follow `owl:sameAs`, as 0004 already requires.
- **internetdomains.wiki's data quality shows through.** Duplicate identity values hold data back until they are resolved upstream, and invalid values leave items unmapped.

## Open questions

- **Q1. Namespace number.** *Settled by [0008](0008-namespaces-and-document-pages.md) §2 (0008 A6).*
- **Q2. Provider code.** *Settled by a registry change of 2026-09-28: `XD` (`XDQ` items, `XDP` properties), slug `internetdomains`, provider number 5, in `docs/registry/providers.toml` (registry commit, 2026-09-28).*
- **Q3. The identity property.** *Settled by the provider's adapter configuration: `P1` (string), dropped from the mirrored state on mapped items. The form of its values is Q8.*
- **Q4. Resolving duplicates locally.** Whether the instance may choose which upstream item maps to a key while a duplicate stays unresolved upstream, and with what operation.
- **Q5. What `scatter.red` serves** at `https://scatter.red/domain/{key}`: nothing, a 303 redirect to an instance, or a small document.
- **Q6. The next keyed types.** *Settled by [0017](0017-entity-id-grammar.md) §5 (Keyword is the second keyed type; disjointness comes from the `type:` prefix) and [0029](0029-resolver-namespaces.md) §1 (DOI is a resolver, not a keyed type.*
- **Q7. Tier-2 link properties.** Which Wikidata properties, if any, should link Wikidata items to Domains.
- **Q8. The identity property's form.** (Rest of Q3.) Whether `P1`'s values are stored as A-labels or U-labels.

## References

- [UTS #46: Unicode IDNA Compatibility Processing](https://www.unicode.org/reports/tr46/)
- [RFC 5890](https://www.rfc-editor.org/rfc/rfc5890) (IDNA definitions: A-label and U-label), [RFC 1035](https://www.rfc-editor.org/rfc/rfc1035) §2.3.4 (size limits)
- [ICANN gTLD Applicant Guidebook](https://newgtlds.icann.org/en/applicants/agb), string requirements (ASCII top-level labels consist of letters only)
- [Wikibase JSON format](https://doc.wikimedia.org/Wikibase/master/php/docs_topics_json.html) (entity values without `numeric-id`)
- [`idna` crate](https://crates.io/crates/idna)
- [internetdomains.wiki](https://internetdomains.wiki/)

## Amendment log

### A1. The crate table moves to 0005

- **Date:** 2026-09-26
- **Source:** 0005 §2, revision of 2026-09-26
- **Change:** supersedes §12
- **Summary:** 0005 §2 became the one crate table CI checks; `scatter-keyed` was folded into `scatter-normalize`, which builds for wasm and depends on `idna`.

Replaced text: §12 of this ADR.

### A2. Keyed IDs carry their type

- **Date:** 2026-09-27
- **Source:** 0017 §1, §3, §5
- **Change:** amends §3, §4, §9, §10; extends §1, §5, §8
- **Summary:** A keyed ID is the type's name, a colon and the key: `domain:en.wikipedia.org`. This replaces the disjointness argument of §3; titles are unchanged, and a bare key is not an ID. Keyword is a second keyed type, with an editable display rule; keywords never join identity clusters; OpenAlex keywords are mapped by key.

Replaced text: §1 of this ADR; §3 of this ADR; §4 of this ADR; §9 of this ADR; §10 of this ADR.

### A3. Sitelinks and Domains

- **Date:** 2026-09-27
- **Source:** 0026 §5
- **Change:** extends §5
- **Summary:** Every sitelink's host is a valid Domain key; a sitelink does not make the Domain present; the host index lets the Domain page count the entities that link there.

### A4. A second key-mapped provider

- **Date:** 2026-09-28
- **Source:** 0036 §5
- **Change:** extends §9
- **Summary:** The OpenStreetMap wiki's tag items are mapped by key, as internetdomains.wiki's domain items are.

### A5. Namespaces name models

- **Date:** 2026-09-30
- **Source:** 0041 §3–4
- **Change:** amends §11
- **Summary:** The `Domain` namespace is a `pages` namespace with the model `triplespace-domain`, and `Domain talk` uses `triplespace-talk`.

Replaced text: §11 of this ADR.

### A6. Notations

- **Date:** 2026-10-01
- **Source:** 0048 §3, §6
- **Change:** extends §8, §9
- **Summary:** Notations never join identity clusters; the OpenStreetMap wiki's items map onto notations in the `osm` scheme, with `key_scheme` in the key map.

### A7. Converted to the 0050 format

- **Date:** 2026-10-01
- **Source:** 0050 §13
- **Change:** consolidates §1–12
- **Summary:** A1–A6 were folded into the Decision, the open questions were numbered, and the partly struck Q3 was split, its open half becoming Q8. No decision changed. Before this, every entry was recorded only in this ADR's header or in other ADRs, apart from the `composite` talk namespace, written into §11 in place. The file before conversion is commit `0b26a3a`.

### A8. Surrogate key form and mapping record

- **Date:** 2026-10-02
- **Source:** Direct: James, implementation of 2026-10-02 (`triplespace-projections`)
- **Change:** extends §7
- **Summary:** The header key of a keyed entity's records is `{type}#{n}`; the surrogate-to-key mapping is a `scatter:v0/keyed-surrogate` record in the instance `log`, keyed by the surrogate, appended before the first record under it; `view.keyed_surrogate` is projected from it at the instance tenant and a replay that cannot find a surrogate fails rather than drops data. A `put` written under a key-mapped subject carries `upstream_id`, the provider's own item ID, which is what `view.keyed_map` records (§9).

### A9. `clusters` and `label` in the registry entry

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** extends §1
- **Summary:** A keyed-type registry entry also records `clusters`, whether entities of the type may join identity clusters (default true; false for Keyword and Notation, which 0004 §1 keeps out of clusters), and `label`, the type's display name. (PENDING A14)

### A10. A Domain's document node carries the prefixed ID

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** corrects §6
- **Summary:** A Domain's document node is `{base}/wiki/Special:EntityData/{id}` with the prefixed ID, `domain:en.wikipedia.org`, as 0017 §1 requires for every keyed ID, not the bare key; 0017 §3's list of the 0009 sections it updated gains §6. (PENDING A15)

Replaced text: §6 of this ADR.

### A11. Current text relocated to the architecture chapters

- **Date:** 2026-10-09
- **Source:** 0050 §14
- **Change:** relocates §1–§12

### A12. Surrogates are allocated under a lock in the appending transaction

- **Date:** 2026-10-09
- **Source:** Direct: James, design review of 2026-10-09
- **Change:** amends §7
- **Summary:** A surrogate is allocated in the appending transaction under an advisory lock on `(keyed_type, key)`, so two writers meeting a new key cannot mint two surrogates for it; the mapping record is appended in the same transaction as the first record that uses the surrogate, rather than "before" it; a bulk job reserves a block of surrogates up front, as it reserves ID blocks, so a key-mapped bootstrap of millions of keys is not millions of serialized appends; and the mapping is erased only when no live record in any partition of the instance is keyed to the surrogate, so one tenant's erasure never strips the key from another tenant's assertions. (REVIEW G29)

Replaced text: 04 §3.4.

### A13. Merge aliases, and what a sync does when a key moves

- **Date:** 2026-10-12
- **Source:** Direct: James, choices of 2026-10-12 after the internetdomains.wiki sync test (stage 2 of the real-dump test plan)
- **Change:** extends §9
- **Summary:** The mapping index holds, beside each key's owner, the items upstream merged into the owner, as aliases of the key; the `put` under the key carries them as `upstream_aliases`, and the newest `put` under a key decides its rows. When an item becomes mapped, the foreign item it was is tombstoned; when an item merged into a mapped item had a foreign item, that is tombstoned too. A merge between two unmapped items is an ordinary mirror `redirect`, written once. A key whose owner a sync saw but which no item claims any longer is cleared with a `put` of the empty state, and the snapshot sweep clears keyed entities rather than tombstoning them, leaving one already cleared alone. A state re-written because the mapping moved, at an upstream revision already recorded, claims no revision ID; its version names the revision. The table and text are in 05 §3.4 and §4.2, the index in [03](../architecture/03-storage-caches-and-search.md), the record field in [payloads.md](../api/payloads.md) §3.1.

Replaced text: 05 §4.2.

### A14. How an upstream alias answers

- **Date:** 2026-10-16
- **Source:** Direct: James, reading `Item:XDQ1` on his instance, 2026-10-16
- **Change:** extends §9
- **Summary:** §9 and 05 §4.1 have the prefixed upstream ID of a mapped item resolve to the Domain through the mapping index; this fixes the shape. An entity read by such an ID (`wbgetentities`, `Special:EntityData`, the REST entity routes) that `view.entity` does not hold is looked up in `view.keyed_map` by provider slug and upstream ID (the tenant's row first, then the instance's), and when the map holds it the answer is the keyed entity under its own ID with Wikibase's `redirects: {from, to}` beside it, as an upstream merge would answer — the alias is the ID of an item that no longer exists as a subject (§9, A13). The site sends `Item:XDQ9` to the Domain page with a `302`, keeping the query. An ID the map does not hold stays an ordinary foreign item, or `missing`. `triplespace_projections::read::mapped_alias` is the one lookup.

### A15. Key maps are rules in the registry entry

- **Date:** 2026-10-26
- **Source:** 0091 §2, §3, §5
- **Change:** amends §9, §12
- **Summary:** A key map is a list of `[[provider.adapter_config.key_map]]` rules, each naming an identity property by its upstream ID (not by role), a keyed type and optionally a class, with `class_property` and `identity_property_on_mapped` beside them; internetdomains.wiki's is one rule with no class, and the flat fields are retired. `scatter-adapter-internetdomains` is retired into `scatter-adapter-wikibase`. Chapter text: 05 §4.1, §8.6; 22 §2.1, §2.2.

Replaced text: 05 §4.1 of this ADR; 05 §8.6 of this ADR; 22 §2.1, the row of this ADR.

### A16. The `remote` keyed type

- **Date:** 2026-11-15
- **Source:** 0110 §1
- **Change:** extends §1
- **Summary:** A fourth keyed type, `remote`, names a page or revision on a site that a registered host runs, by the host, the site's name, `p` or `r`, and the number the host gave it: `remote:wikimedia:enwiki-p12`. Its normalizer reads nothing but the key. Chapter text: 04 §3.1, §3.11.

### A17. Only `same-as` with a keyword or notation is refused

- **Date:** 2026-11-20
- **Source:** Direct: Claude, while building the write-time refusal of keyword and notation links, 2026-11-20; unconfirmed
- **Change:** extends §8
- **Summary:** Write-time validation refuses a `same-as` with a member whose keyed type the registry marks `clusters = false` (keyword, notation), as the mismatched-types problem `LinkTypes`; `different-from` with such a member, and the removal of an existing link, are accepted, since neither joins a cluster and a link written before the refusal must stay removable. The rule was stated in §8 but not enforced: `clusters` was parsed and never read. Chapter text: 04 §4.1.

### A18. A keyed value is a canonical key, checked when it is written

- **Date:** 2026-11-29
- **Source:** Direct: Claude, while building the remote keyed type, 2026-11-29; confirmed by James, 2026-11-29
- **Change:** extends §3
- **Summary:** A value of a keyed data type must be a canonical key of that type: the Action API writes what a client sent in its canonical form and refuses, as `invalid-snak`, a value the type's grammar rejects or a key of another type; change-set validation, which jobs and adapters go through, refuses those and a value not in its normalized form. Until now such a value was stored as written, so `domain:Example.ORG` or a malformed remote key could be the value of a statement and name no entity, or name one by a second ID; found when `remote:wikimedia:en.wikipedia.org-p12` was accepted. It holds for every keyed type and every way a change set arrives, a dump or an adapter included. Chapter text: 04 §3.2.

### A19. The lock of the instance's `log` is what a surrogate is given under

- **Date:** 2026-12-31
- **Source:** Direct: Claude, while building 0013 A136, 2026-12-31; unconfirmed
- **Change:** amends §7
- **Summary:** A writer that meets a key without a surrogate takes the lock of the instance's `log`, asks again, and only then mints one. §7 had an advisory lock on the type and the key, which was never built: two writers that met a new key at once were kept apart by the unique index of `view.keyed_surrogate` alone, which failed the second. The partition's lock is the one its record needs anyway, and it lets a unit of work that appends other records first hold the numbers back before it does (0013 A137). It is wider: writers that meet different new keys wait for each other, as they did from their first append on. Chapter text: 04 §3.4.

Replaced text: 04 §3.4.

### A20. A write to an ID that no entity can have is refused

- **Date:** 2027-01-01
- **Source:** Direct: James, design discussion of 2027-01-01
- **Change:** extends §3, §7
- **Summary:** An ID whose prefix is neither a keyed type nor an entity source of the tenant's is no entity's, and a write to it is refused before it is numbered or appended, by the Action API, by REST and by a batch. Such a write had gone as far as the sequence of a keyed type that does not exist, and answered `failed-save` with the database's own error. A resolver's key, `doi:10.1000/xyz`, is the likeliest: the refusal says that a resolver finds entities and cannot itself be edited, and how to look the entity up. One function decides it for all of them. An ID of a keyed type with a malformed key keeps its answer. Chapter text: 04 §2.1; 06 §3.1; 18 §1.5.

### A21. The refusal is `invalid-entity-id`, before any other

- **Date:** 2027-01-01
- **Source:** Direct: Claude, while building A20, 2027-01-01; unconfirmed
- **Change:** extends §3 (A20)
- **Summary:** Four calls are made here. (1) The code is the one a read of such an ID already has, and not `no-such-entity`, which would say that the entity might be made. (2) It comes before what a module would say of an entity that is not there, so some answers change their code: a statement's ID with such a prefix was `no-such-claim`, `wbsetlabel` could say `derived-label` and `wbsetsitelink` `not-item`; in REST, erasing such an ID was 404 `ts-erase-no-revisions` and writing its ACL 404 `ts-no-target`, and both are 400 now. (3) Erasing from a mirror keeps `ts-erase-not-mirrored`, which its contract gives every ID that is no mirrored entity's. (4) For `url:` the message names `sites` and `titles` of `wbgetentities`, since the resolver of sitelinks is not built. Only the entity a write is to is checked. A property or a value inside the statement that names such an ID is stored as before. Chapter text: 18 §1.5.
