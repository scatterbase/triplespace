# 0002. Source graphs and mass ingest

- **Status:** Proposed
- **Date:** 2026-09-24
- **Updated:** 2026-12-18 (A53)
- **Author:** James Hare / Claude Opus
- **Uses:** [Wikibase data model and ontology contract](../api/wikibase-compat.md)

## Context

[0000](0000-init.md) makes bulk ingest a primary workload and lets foreign entities sit alongside local ones. It leaves open what a foreign entity holds, how removal works, and how granular log records are.

There is no existing bulk API to stay compatible with. The ingest API is designed for two workloads:

1. **Mass import of external graphs.** Examples are Wikidata (over 100 million entities, published as JSON dumps) and OpenAlex (hundreds of millions of works, published as a JSONL snapshot partitioned by update date). Upstream owns both the identity and the content of these entities. It publishes periodic snapshots, and it merges, redirects and deletes entities on its own schedule.
2. **Bulk creation of entities local to the instance,** such as citation records. Local entities need IDs allocated, references between new entities within a batch, re-runs that do not create duplicates, and coexistence with human editors.

Four scenarios were used to test the design:

| | Scenario |
|---|---|
| **A** | Wikidata is mirrored faithfully. An entity is deleted on Wikidata, and the local copy is erased as well. |
| **B** | Wikidata plans to delete a large set of items. An instance that mirrors Wikidata wants to become their new home. Millions of mirrored items are declared local in one event. Their data does not change, but later deletions on Wikidata no longer affect them. |
| **C** | An editor corrects an error in a mirrored OpenAlex entity. |
| **D** | An editor adds instance-specific properties, which do not exist on Wikidata, to mirrored Wikidata items. |

## Decision

### 1. Where an ID was minted is separate from who asserts a triple

*Current text: [05](../architecture/05-providers-and-ingest.md) §1.1.*

### 2. Source graphs

*Current text: [05](../architecture/05-providers-and-ingest.md) §1.2, §1.3, §8.2, §8.4.*

### 3. The main graph becomes a resolved view (amends 0001 §2)

*Current text: [05](../architecture/05-providers-and-ingest.md) §1.4.*

### 4. IRIs for foreign entities

*Current text: [05](../architecture/05-providers-and-ingest.md) §1.5, §8.1, §8.2, §8.3, §8.4, §8.5.*

### 5. Upstream deletion and retention (scenarios A and B)

*Current text: [05](../architecture/05-providers-and-ingest.md) §2.1, §2.2.*

### 6. Converting a foreign entity into a local one

*Current text: [05](../architecture/05-providers-and-ingest.md) §2.3, §2.4.*

### 7. Corrections and extensions (scenarios C and D)

*Current text: [05](../architecture/05-providers-and-ingest.md) §2.5.*

### 8. Ingest API

*Current text: [05](../architecture/05-providers-and-ingest.md) §3.1, §3.10.*

#### 8.1 One change-set format, three entry points

*Current text: [05](../architecture/05-providers-and-ingest.md) §3.1.*

#### 8.2 Operations

*Current text: [05](../architecture/05-providers-and-ingest.md) §3.2.*

#### 8.3 Import jobs

*Current text: [05](../architecture/05-providers-and-ingest.md) §3.3.*

#### 8.4 Foreign imports

*Current text: [05](../architecture/05-providers-and-ingest.md) §3.4, §8.4.*

#### 8.5 Local bulk creation

*Current text: [05](../architecture/05-providers-and-ingest.md) §3.5.*

#### 8.6 Throughput

*Current text: [05](../architecture/05-providers-and-ingest.md) §3.7.*

#### 8.7 Wire format sketch

*Current text: [05](../architecture/05-providers-and-ingest.md) §3.9.*

### 9. How the scenarios resolve

*Current text: [05](../architecture/05-providers-and-ingest.md) §1.6.*

## Consequences

- ~~**The log must be partitioned by graph, and mirror partitions must support compaction.** This constrains the choice of storage engine, which is still open in 0000.~~ *The constraint holds, and the engine is chosen: Postgres, with the log list-partitioned by log partition and compaction a batched delete ([0013](0013-postgres-storage.md) §2–3; 0000 Q6).*
- **Full history of mirrored data costs storage.** Keeping every revision of a full Wikidata mirror means billions of revisions, so `latest` is the practical default there. Full history is kept for retained entities, and elsewhere only where an instance opts in. ~~How affordable full history is depends on log granularity, which is still open in 0000: statement-level change sets are much smaller than whole-entity revisions.~~ *Granularity is settled (0000 Q2, §8 here): a mirror receives whole-entity `put`s.*
- **Rescue is time-sensitive.** Upstream history can be backfilled only while upstream still exposes it. Backfilling millions of entities through Wikidata's API is slow and rate-limited, so mass rescues should draw on the history dumps where possible.
- **The main graph is computed.** Any change in any source graph means re-resolving the affected entity, so reconciliation cost becomes part of projection throughput.
- **Retention can preserve data upstream removed deliberately.** If upstream deleted an entity as a legal takedown, a retained copy survives on the instance. Retained entities opt out of the faithful-mirror guarantee. Editors must be able to switch a retained entity to `cascade` after the fact.
- **The meaning of a three-letter prefix changes.** It now means "minted by the provider". An instance may be the only remaining holder of such an entity, and it will be asserting things about IRIs in a namespace it does not control and that no longer resolve upstream. The alias IRI is the one the instance can serve.
- **Local assertions about foreign entities build up and need maintenance.** Stale corrections, dangling overrides and orphaned annotations need tooling.
- **`snapshot` mode is destructive by design,** and its safeguards in §8.4 are required, not optional.

## Open questions

- **Q1. Graph IRIs.** *Settled by [0015](0015-record-format-and-partition-registry.md) §5.*
- **Q2. Configurable reconciliation.** *Settled by [0004](0004-identity-clusters-and-equivalence.md) §4–§9 (clusters, canonical ID by provider order, statement fusion) and [0015](0015-record-format-and-partition-registry.md) §3 (the `reconcile` config kind, keyed `default` or a provider code, recorded in the log).* *Extended by A31.*
- **Q3. A local alias that conflicts with an upstream redirect.** *Settled by [0004](0004-identity-clusters-and-equivalence.md) §5.*
- **Q4. Permissions.** *Settled by [0016](0016-permissions-and-access-control.md) §5.*
- **Q5. Legal erasure from the local graph.** *Settled by [0006](0006-log-integrity-and-erasure.md) §7 (the `erase` record, headers kept, bodies destroyed) and [0015](0015-record-format-and-partition-registry.md) §1 (per part); who may erase is `ts-erase` ([0016](0016-permissions-and-access-control.md) §2).*
- **Q6. Mirrored properties in local assertions.** *Settled by [0004](0004-identity-clusters-and-equivalence.md) §6 and A10.*
- **Q7. Statement IDs after conversion.** *Settled by [0018](0018-tenants.md) §7.* *Extended by A31.*
- **Q8. Match-key properties.** *Settled by [0013](0013-postgres-storage.md) §5.2.*
- **Q9. Wire formats beyond NDJSON.** For example, a binary or columnar format for maximum throughput.
- **Q10. IRIs for upstream revisions and actors.** *Settled by [0007](0007-actor-identity.md) §2 (`Special:Redirect/user/{id}`) and [0015](0015-record-format-and-partition-registry.md) §4 (`Special:Redirect/revision/{revid}`), both on the provider's wiki.*
- **Q11. Eager forks.** Whether to support freezing a copy of an entity now, as an operation distinct from `retain`.
- **Q13. Key-mapped references and keyword IRIs.** A reference whose snak the key-mapped adapter rewrote to a keyed value (`domain:example.org` for upstream's `Q9`) hashes as stored, so its node differs from the provider's; naming it as upstream does needs the key map at render time (A45). The items a key-mapped provider merged into an owner (`upstream_aliases`) are not listed on the Identifiers tab, only the owner. And OpenAlex's `K` type has both `upstream_prefix = "keywords/"` and an IRI template ending in `keywords/{upstream_id}`, which doubles the prefix if ever applied; harmless today.
- **Q12. Reserving `Y*` provider codes.** Whether `Y*` blocks are reserved for tenant-scoped foreign graphs, and how the reservation is recorded. (From the working notes, 0099 §5.)
- **Q14. Finding a conversion from the local ID it minted.** Whether a converted entity records, on its own side, the foreign ID it was converted from, and whether erasing the local entity whole erases its `convert` record with it. The record is under the foreign ID's key (§6), so nothing that starts from the local ID reaches it: an erasure of `Q500` whole reads the records under `Q500` and leaves the conversion of `WDQ42`, whose link to the erased item then stands; and when the removal of that link, a record under `Q500`, is erased, the live views do not put the link back as a rebuild does ([0126](0126-every-store-says-how-erasure-and-hiding-reach-it.md) A16). The state of `WDQ42` in the local graph names `Q500`, which is the wrong direction to look up. No route writes a `convert` yet, so the answer belongs with the build of §6: a column or table keyed by the local ID is one, and it would serve both cases.

## Amendment log

### A1. Conversion joins a cluster

- **Date:** 2026-09-25
- **Source:** 0004 §5, §9
- **Change:** extends §6; amends §8.2
- **Summary:** `convert` is a `same-as` link in which the local member is canonical, so §6's behaviour follows from the cluster rules. A local `redirect` now records only a merge within one namespace; its same-as meaning moves to the new `same-as` operation, beside `different-from` and `equivalent-property`. 0004's amendment of 2026-09-27 lets a local `redirect` of properties cross namespaces. 0004 §4–§9 also settled Q2 and §5 settled Q3.

Replaced text: §8.2 of this ADR.

### A2. Key-mapped providers

- **Date:** 2026-09-26
- **Source:** 0009 §9
- **Change:** amends §4, §5
- **Summary:** For an item a key-mapped provider maps onto a keyed entity, the canonical IRI is the key's, with `owl:sameAs` from the upstream item IRI. Retention works differently for keyed entities: an upstream deletion clears the mirror's contribution with an empty `put`, `cascade` and `orphan` do not apply, and `retain` still applies.

Replaced text (§4):

> - **The canonical IRI is the provider's own.** (for every foreign entity)

Replaced text: the `tombstone` and the `cascade` and `orphan` policies, which this entry stops applying to keyed entities.

### A3. Upstream hiding, and jobs in the local log

- **Date:** 2026-09-26
- **Source:** 0011 §5, §6.3
- **Change:** amends §5, §8.3
- **Summary:** Retention does not keep fields upstream hides for privacy or legal reasons; once a retained entity is local data, hiding within it is a local decision. A job record is appended to the local log with an instance-minted job ID, and further records under that key mark its finish, failure or revert.

Replaced text: §8.3 of this ADR.

### A4. Mirror metadata that survives compaction

- **Date:** 2026-09-26
- **Source:** 0012 §2.2
- **Change:** extends §8.2
- **Summary:** A `put` carries `prev_upstream`, `first_seen`, `size`, `prev_size`, a `changes` summary and, where the provider sets `sync_deltas: full`, a statement-level `delta`.

### A5. Bootstrap mode in Postgres

- **Date:** 2026-09-26
- **Source:** 0013 §9
- **Change:** extends §8.6
- **Summary:** Writers `COPY` records in parallel from offset blocks into tables with primary keys only; leaf hashes, segment subtrees, indexes and projections follow in order, and checkpoints are signed last. 0013 §5.2 also settled Q8.

### A6. Upstream revision records

- **Date:** 2026-09-26
- **Source:** 0015 §4
- **Change:** extends §5, §8.3
- **Summary:** Backfilled, dumped or streamed upstream revisions are upstream revision records, identified by upstream revision ID; content is a `put` carrying it. 0015's amendment of 2026-09-27 makes a `retain` backfill fetch every revision's content by default, from the API or an operator-supplied history dump; §5 recorded this in place, without a note. 0015 §4 and §5 also settled Q1 and Q10.

### A7. ID rewriting by grammar

- **Date:** 2026-09-27
- **Source:** 0017 §2
- **Change:** amends §4
- **Summary:** ID rewriting strips or adds the prefix and canonicalizes the rest by the type's ID grammar.

Replaced text: §4 of this ADR.

### A8. Tenants as providers

- **Date:** 2026-09-27
- **Source:** 0018 §5
- **Change:** extends §4
- **Summary:** A tenant with a code is a provider whose partition other tenants read directly; IDs are rewritten on read, and the reading tenant's IRI is an alias of the provider tenant's. 0018 §7 also settled Q7.

### A9. Jobs run as subsidiaries

- **Date:** 2026-09-27
- **Source:** 0024 §6
- **Change:** amends §8.3
- **Summary:** A job's actor is the subsidiary that submitted it; its operator is read from the actor record.

Replaced text: §8.3 of this ADR.

### A10. Mirrored properties a tenant uses are retained

- **Date:** 2026-09-27
- **Source:** Direct: James, review of 2026-09-27
- **Change:** extends §6
- **Summary:** The first local statement, qualifier or reference that uses a mirrored property (`WDP31`, say) sets that property's retention policy to `retain`, with a `retention/set` log event (0011 §6.1) whose performer is the editor and whose comment says why. An upstream deletion then materializes the property's last state into the local graph, as §5 already provides, so its label, description and data type survive and every local statement using it keeps rendering, validating and exporting unchanged; the property page says "Deleted on Wikidata on {date}" from the provider log (0011 §9). If upstream later **changes the data type** of a retained property, the new mirrored state conflicts with the retained one: the retained type wins for the tenant's existing statements, new statements are validated against it, and the conflict is listed for maintenance beside the corrections of §7 so an editor can convert or retire the property with `equivalent-property` (0004 §6). Adapter mappings onto a retyped property stop and are reported, as 0004 §6 says. A tenant may turn the automatic `retain` off in `site` configuration (`retention.auto_properties`) and accept dangling statements, which is Wikidata's own behaviour after a property deletion. This settled the second half of Q6.

### A11. Triplespace providers

- **Date:** 2026-09-27
- **Source:** 0022 §2
- **Change:** extends §8.4
- **Summary:** For a provider that is itself a Triplespace instance, the adapter reads the provider's `local` graph only, rewrites references to the reader's own entities back to bare local IDs, and verifies each batch against the provider's checkpoint and key chain by default; a provider registered `trust = stream` is read like any other source.

### A12. Edit filters in bulk jobs

- **Date:** 2026-09-27
- **Source:** 0030 §7
- **Change:** extends §8.5
- **Summary:** Filters apply to each operation of a bulk job in the `local` partition; `disallow` sends the operation to the rejects file with the filter named, and the job continues.

### A13. Sitelinks are URLs

- **Date:** 2026-09-27
- **Source:** 0026 §4
- **Change:** amends §3
- **Summary:** Sitelinks are URLs and their site is their host. The rule becomes: union by normalized URL; where two graphs give one host different URLs for an entity, the local graph wins, then the provider order; badges are the union; a denied host (0026 §3) is left out of the resolved view.

Replaced text: §3 of this ADR.

### A14. The hash guard

- **Date:** 2026-09-28
- **Source:** Direct: James, decision of 2026-09-28 (the hash guard, 0006 §2)
- **Change:** extends §8.4
- **Summary:** A `put` carries upstream's snak and reference hashes only where they differ from the instance's own recomputation; the ingester compares every one, keeps a differing hash in place and counts it on the job (0006 §2, as amended 2026-09-28).

### A15. Adoption

- **Date:** 2026-09-28
- **Source:** 0035 §3
- **Change:** extends §8.2, §8.5
- **Summary:** One further local operation, `adopt`, writes an entity's whole state as its first local record under the ID the source wiki minted. It is accepted only from an adoption job on a tenant that is that wiki continuing on Triplespace, on a `local` partition that holds no other entity records; it never updates, and re-running it skips what is present. It is the one whole-entity write to the local graph.

### A16. Special:Corrections

- **Date:** 2026-09-30
- **Source:** 0047 §6
- **Change:** extends §7
- **Summary:** The set is served as `Special:Corrections`, filterable by state, kind and upstream graph, with **Retire** for redundant corrections and an export per upstream graph.

### A17. Converted to the 0050 format

- **Date:** 2026-10-01
- **Source:** 0050 §13
- **Change:** consolidates §3–9
- **Summary:** A1–A16 were folded into the Decision, the unnumbered scenario section became §9, the open questions were numbered, and two consequences that called settled questions open were struck. No decision changed. Before this, A10, A11, A13, A14, A15 and A16 were blockquotes; the content-by-default sentence of A6 had been written into §5 without a note; and the other entries were recorded only in this ADR's header or in other ADRs. The file before conversion is commit `0b26a3a`.

### A18. IRIs minted here for a provider that publishes none

- **Date:** 2026-10-01
- **Source:** 0037 §2
- **Change:** amends §4
- **Summary:** GDELT publishes no IRIs, so its entities' canonical IRIs are minted under `https://scatter.red/gdelt/…`. 0037 §2 (2026-09-28) said it amended §4; nothing was written here until 0037's conversion to the 0050 format.

Replaced text: §4 of this ADR.

### A19. `create` is strictly creation; `create-or-add` takes the match key

- **Date:** 2026-10-02
- **Source:** Direct: James, decisions of 2026-10-02
- **Change:** amends §8.2, §8.5
- **Summary:** `create` always mints a new local entity and never writes to one that exists; the match-key behaviour moves to a new operation, `create-or-add`, which becomes an `add` when its match key finds an entity and may replace the entity's state with `overwrite` and an explicit base revision. The log records the resolved operation with `match` and `via: "create-or-add"` ([payloads.md](../api/payloads.md) §3.2).

Replaced text: §8.2 of this ADR; §8.5 of this ADR.

### A20. Proposals retire redundant corrections

- **Date:** 2026-10-05
- **Source:** 0067 §5
- **Change:** amends §7
- **Summary:** A redundant correction that followed a proposal is retired automatically under `upstream.retire_adopted`; the list of fixes to report upstream is now the proposals feature.

Replaced text: §7 of this ADR.

### A21. Shallow mirroring

- **Date:** 2026-10-07
- **Source:** 0070 §1
- **Change:** extends §8.4
- **Summary:** A referenced subset of a provider is kept current without a dump, entity by entity, as whole-state `put`s; a later dump sync continues from it.

### A22. Derived graphs

- **Date:** 2026-10-07
- **Source:** 0071 §1, §7
- **Change:** extends §2; amends §3
- **Summary:** A tenant has one derived graph per extraction source, written only by that source's extraction job, holding statements derived from pages. Derived graphs are sources; for labels, descriptions and rank they rank after the local graph and before the mirrors.

Replaced text: §2 of this ADR; §3, table of this ADR.

### A23. The retention default is a tenant setting

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** corrects §5
- **Summary:** The default retention policy is a tenant `site` setting, `retention.default`, so it is each tenant, not each instance, that sets the default; editors still override it per entity. This follows the rule that a dotted setting key an ADR names without a scope is a tenant `site` setting (PENDING D3). (PENDING E1)

Replaced text: §5 of this ADR.

### A24. Re-running `adopt` checks the content hash

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** corrects §8.2
- **Summary:** Re-running `adopt` skips an entity whose content hash matches what is already present and rejects one whose content differs, as 0035 §3 says; it does not silently skip every entity that is present. (PENDING E3)

Replaced text: §8.2 of this ADR.

### A25. `adopt` is the one whole-entity write that needs no base revision

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** corrects §8.2
- **Summary:** `adopt` is "the one whole-entity write that needs no base revision", not the one whole-entity write to the local graph: `create-or-add` with `overwrite` and an explicit base revision still replaces a matched entity's state, as §8.2's table says. 0035 §3 is corrected the same way. (PENDING E4)

Replaced text: §8.2 of this ADR.

### A26. The bulk sketch uses `create-or-add`

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** corrects §8.7
- **Summary:** In the local bulk job sketch, the `create` that carries a `match` key becomes `create-or-add`, since A19 made `create` take no match key. (PENDING E5)

Replaced text: §8.7 of this ADR.

### A27. Instance jobs run as the instance

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** amends §8.3
- **Summary:** Instance jobs, such as the shallow-mirror fetches of 0040 §6, are excepted from "every job's actor is a subsidiary": their actor is the instance (0040 §2). Every other job's actor is still a subsidiary account, so its operator is known. 0070 §3 is amended the same way. (PENDING E6)

Replaced text: §8.3 of this ADR.

### A28. `adapter` and `actor_model` are provider fields

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** amends §4
- **Summary:** `adapter` is one field per provider entry in `providers.toml`, not a record per type code; and `actor_model` (`individual` or `provider-only`) is an explicit provider field, since `issuer == slug` is not the test (OSM has authors). 0037 §1 and the TOML schema are amended the same way. (PENDING E8)

Replaced text: §4 of this ADR.

### A29. A provider may clear instead of tombstoning

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** amends §5
- **Summary:** 0036 stands: a provider may opt into the keyed-style clear, a `put` of the empty state, in place of a tombstone for an upstream deletion, by the registry flag `deletion = clear`; OSM sets it. §5 gains the option, and 0036 §2 cites 0002 §5 for it rather than 0009 §9. (PENDING E9)

Replaced text: §5 of this ADR.

### A30. Current text relocated to the architecture chapters

- **Date:** 2026-10-09
- **Source:** 0050 §14
- **Change:** relocates §1–§9

### A31. The resolved view is in source form; the provider order is the instance's

- **Date:** 2026-10-09
- **Source:** 0082 §1, §3, §5
- **Change:** amends §3, §6
- **Summary:** The resolved view keeps every ID as the graph that asserted it wrote it; identity clusters rewrite nothing, the canonical ID is an attribute of the cluster, the fused body is composed once per cluster, and the form a consumer sees is decided on the way out. Conversion (§6) no longer makes the foreign ID an alias that "resolves to" the local ID: the two are members of one cluster, a request for either returns the fused body under the requested ID with the local member as `canonical`, nothing stored is rewritten, and the fused body is emitted in RDF under both IRIs. The chapter folds §6 at 05 §2.3, which 0082's table did not list. Chapter text: 05 §1.4, §2.3. (REVIEW G1, G3, G5)

Replaced text: 05 §1.4, §2.3.

### A32. Three write modes, graph state and bulk append into a live partition

- **Date:** 2026-10-09
- **Source:** 0083 §1, §4, §5
- **Change:** amends §8.6; extends §7, §8, §8.2, §8.5
- **Summary:** An interactive write is one appending transaction under the partition lock, which covers the append alone (normalization, filters, the base check, ID allocation, the append, the graph state and the activity row); composition and everything derived from it run after commit. Bootstrap mode is for an empty partition; a third mode, bulk append, is for a partition that is already live: a job takes the lock once per block, `COPY`s the block, folds its leaves from the in-memory frontier, writes the block's graph states and commits, with composition set-based per block and the consumers of composition off for the job's duration. The `put` skip is evaluated in bulk against `view.entity_source` before a block is written, and a `stream` job is one transaction per block, not per entity. A provider added to a live instance is loaded in bootstrap mode and then composed against the existing `view` (catch-up). The local graph's current state for a foreign entity, the accumulation of local assertions (§7), is held in `view.graph_state`, written in tier 1 and read by composition and the delta as the old state. The chapter carries the modes at 05 §3.7 and §3.10. (REVIEW G8, G11, G12)

Replaced text: 05 §3.7.

### A33. Wikibase writes map onto the operations by ownership; the base check is per graph

- **Date:** 2026-10-09
- **Source:** 0084 §1, §2, §3, §5
- **Change:** amends §7, §8.2
- **Summary:** A Wikibase write submitted through the Action or REST API is diffed against the tenant's resolved view and reduced to the local-graph operations by whether what it touches is local-owned or mirror-owned: a new statement, term or sitelink is `add`; a changed rank, term or sitelink on mirrored content, or a removal of it, is `override`; a removal of local content is `remove`; `clear` removes every local assertion and touches no mirror graph. `override` may change a rank, a term or a sitelink of another graph's assertion, or suppress it, never its value: a value change on a statement a mirror graph owns is refused with `ts-foreign-statement`, naming the graph and the two alternatives (suppress and add, or propose upstream), so a correction (§7) is never a changed value under the mirrored statement's own ID. The base check is per source graph: a base in the local partition is checked against the local partition's newest record for the key; a base in a mirror partition asserts only that the key still has no local record, and a mirror advancing is never a conflict; a stale local base is accepted with `wikibase-conflict-patched` when the change set touches nothing a later local record touched, else `editconflict`. Chapter text: 05 §2.5, §3.2. (REVIEW G16, G17)

Replaced text: 05 §2.5, §3.2.

### A34. Retention is applied per tenant by the entity projection; `cascade` is never a default

- **Date:** 2026-10-09
- **Source:** Direct: James, design review of 2026-10-09
- **Change:** amends §5, §9
- **Summary:** A mirror tombstone carries nothing about retention: it is one record in a shared partition, and retention is per tenant per entity. When the tombstone lands, the entity projection applies each reading tenant's policy for the entity, per overlay, as a record in that tenant's partition attested by the instance under an authority record, with a `retention/apply` log event, as a tier-3 job after the tombstone's composition and never inside the sync's transaction; under `retain` that record carries the materialized state into the tenant's local graph, under `cascade` it retracts the tenant's assertions, under `orphan` it writes the hiding. The compaction exemption is any tenant's `retain` row, instance-wide. The shipped default of `retention.default` is `orphan`; `cascade` is never a default, and a tenant that wants it sets it. A fetch miss for an entity with no `entity_source` row writes no record: the referring value renders unresolved (folded at 05 §5.5, under 0070 §3). Scenarios A and B (§9) now read per tenant. (REVIEW G28)

Replaced text: 05 §1.6, §2.1.

### A35. Deterministic statement IDs hash the identifying qualifiers

- **Date:** 2026-10-09
- **Source:** Direct: James, design review of 2026-10-09
- **Change:** amends §4, §8.4
- **Summary:** A statement ID for a source that publishes none (OpenAlex) is a hash, as a name-based UUID, of the main snak and the qualifiers the adapter declares **identifying** for that property (an authorship's position, institution and award), never of score-like qualifiers, so that it stays stable across re-imports and two authorships on one work do not collide. "Derived from the entity, property and value" is withdrawn in §8.4 and in the OpenAlex entry of §4 (05 §8.4). (REVIEW G27)

Replaced text: 05 §3.4, §8.4.

### A36. The version cursor is the ingester's state; `snapshot` sweeps by `seen_job`

- **Date:** 2026-10-09
- **Source:** Direct: James, design review of 2026-10-09
- **Change:** extends §8.4
- **Summary:** The version cursor is `view.entity_source`, which records each entity's upstream version, content hash and `seen_job`, the last job that saw it; the ingester writes it as its own cursor state, not as a projection. A `snapshot` job writes `seen_job` for every entity it saw, whether or not it appended a `put`, and the sweep afterwards tombstones the rows of that provider and type whose `seen_job` is older than the job, so unchanged and absent are told apart; the sweep is itself resumable. The ledger's "extends" holds: nothing the chapter said is contradicted. (REVIEW G30)

### A37. Every ID a client sees is below 2^53; provider fields that never change

- **Date:** 2026-10-09
- **Source:** Direct: James, design review of 2026-10-09
- **Change:** amends §4
- **Summary:** Registry provider numbers are below 2^12 and entity-source numbers are assigned per tenant from 2^12 to 2^13 − 1 (4096–8191), so that `number << 40 | n` stays below 2^53 for `n` below 2^40 and every ID a client sees is exact in a JavaScript number; the range 2^22 to 2^23 − 1 is withdrawn. A provider's code, number, slug and per-type IRI templates are never changed once allocated. The provider catalogue (05 §8.1) holds both; the ledger names 0015 §5 and 0078 §4, and the chapter's provenance places the catalogue text under §4 here. (REVIEW G20, G32)

Replaced text: 05 §8.1.

### A38. Adapters rewrite value IDs and never map onto a tenant's properties

- **Date:** 2026-10-09
- **Source:** Direct: James, design review of 2026-10-09
- **Change:** amends §8.4; extends §4
- **Summary:** An adapter rewrites IDs wherever an entity ID occurs, the `unit` of a quantity, the `globe` of a coordinate and the `calendarmodel` of a time included, so that the stored form carries prefixed IDs and the content hash is over that form. An adapter maps a non-Wikibase source onto registry-provider properties where one fits and otherwise onto the provider's own **property type**, a `[[provider.type]]` row with `entity_type = "property"` whose properties the adapter mints under deterministic IDs with its mapping version; never onto a tenant's properties, and never created on first import. The bindings an adapter reads by role are the instance-scope `role` record's, never a tenant's. The provider catalogue (§4, 05 §8.1, §8.4, §8.8, §8.11) gains the property type; the ledger names 0004 §6 and §7, and the chapter's provenance places the adapter text under §8.4 here. (REVIEW G21, G26)

Replaced text: 05 §3.4.

### A39. A provider that is a tenant of this instance is never synced

- **Date:** 2026-10-09
- **Source:** Direct: James, design review of 2026-10-09
- **Change:** extends §4
- **Summary:** Whether a registry provider such as Librarybase (`LB`) is a remote wiki to sync or a tenant here is instance configuration read from the registry's `issuer`: an instance one of whose tenants is the provider's issuer refuses every sync job for that provider and reads the tenant's `local` partition as the provider's graph, and an instance that had been mirroring the provider before adopting it freezes the mirror partition as a precondition of the adoption. The ledger names 0018 §5, 0080 §3 and 0070 §7; the Librarybase entry of the provider catalogue (05 §8.3) is under §4 here. (REVIEW G31)

### A40. One adapter for every Wikibase provider

- **Date:** 2026-10-26
- **Source:** 0091 §1, §4
- **Change:** amends §4, §8.4
- **Summary:** Adapters are one per kind of upstream, not one per provider type: every MediaWiki+Wikibase provider is read by `scatter-adapter-wikibase` (formerly `scatter-adapter-wikidata`), parameterised by its registry entry, so registering a Wikibase provider needs no code; a provider whose upstream is not a Wikibase keeps an adapter of its own, and the `adapter` field (A28) names which. Chapter text: 05 §3.4, §8.1, §8.3.

Replaced text: 05 §3.4 of this ADR; 05 §8.1 of this ADR; 05 §8.1, the Adapter column of `WD`, `LB` and `OW` of this ADR; 05 §8.1, the Adapter column of `XD` of this ADR; 05 §8.3 of this ADR.

### A41. A foreign property's predicates come from its concept IRI

- **Date:** 2026-11-07
- **Source:** Direct: Claude, while building `scatter-wikibase-rdf` (SCA-301), 2026-11-07; confirmed by James, 2026-11-08
- **Change:** extends §4
- **Summary:** §4 gave Wikidata's predicates as the example of upstream IRIs kept, and the provider registry records a concept IRI template but no predicate base. The renderer derives one: where a foreign property's concept IRI is `{upstream base}entity/{upstream ID}`, as every Wikibase's is, its predicates are `{upstream base}prop/direct/{upstream ID}` and the rest of Wikibase's family; a foreign property whose template has any other shape, which no registered provider has today, has its predicates under the instance's base by its prefixed ID (`{base}prop/direct/XXP1`). A registry field for the predicate base was the alternative, needless while every provider of properties is a Wikibase. Chapter text: 05 §1.5.

Replaced text: 05 §1.5.

### A42. A foreign property's predicates follow Wikibase's rule

- **Date:** 2026-11-07
- **Source:** Direct: James, design discussion of 2026-11-07
- **Change:** amends §4
- **Summary:** A41 derived a foreign property's predicates only from a template ending `entity/{upstream_id}` and named every other foreign property under the instance's base. Shown that Wikibase itself (`RdfVocabulary::getConceptUriBase`) takes the concept base, drops a trailing `entity/` if there is one and appends `prop/`, James chose that rule exactly, so that a Wikibase with a concept base of another shape is read with the predicates it publishes. Only a template with something after the ID, which no Wikibase can have, falls back to the instance's base. Every registered provider with properties (Wikidata, Librarybase, Internet Domains, the OpenStreetMap wiki) has the `entity/` form, so no IRI written today changes. Chapter text: 05 §1.5.

Replaced text (05 §1.5, as it stood):

> A foreign property's predicates are derived from its concept IRI: where that is `{upstream base}entity/{upstream ID}`, as every Wikibase's is, they are `{upstream base}prop/direct/{upstream ID}` and the rest of Wikibase's family; any other property is named under the instance's base by its prefixed ID ([0002](../decisions/0002-source-graphs-and-mass-ingest.md) A41).

### A43. A mirrored statement keeps its upstream's nodes while it says what upstream says

- **Date:** 2026-11-07
- **Source:** Direct: James, design discussion of 2026-11-07
- **Change:** amends §4
- **Summary:** §4 said nodes from upstream keep upstream's IRIs, with Wikidata's statement nodes as the example, and that the local graph's statements about a foreign entity are named under the instance's base, but nothing said which statements of the resolved view are upstream's. James chose the rule that an upstream node keeps its IRI exactly while it says what upstream says: a statement whose every member a mirror or entity-source graph asserts, with no local correction on any member, is named as its upstream names it, statement, reference and value nodes alike, with the hashes taken over upstream's ID forms; every other statement, including a mirrored one under a rank override, is the instance's. The alternative, upstream's IRI whenever a mirror asserts the statement, would give one node two ranks in a store fed by the upstream and the tenant, the merge 02 §4.3's skolem IRIs are designed to keep clean. A correction therefore moves a statement to a new IRI, which the update stream carries as a delete and an insert. `Special:EntityData` renders from the resolved view with the resolver's per-statement provenance to apply it. Chapter text: 05 §1.5.

Replaced text: 05 §1.5.

### A44. Statements fused from two mirrors, and key-mapped statements

- **Date:** 2026-11-07
- **Source:** Direct: Claude, while building upstream statement nodes (SCA-301), 2026-11-07; confirmed by James, 2026-11-08
- **Change:** extends §4
- **Summary:** Two cases A43 leaves open. (1) A statement two mirrors both assert (Wikidata and Librarybase, say) takes the first member's ID in provider order, as the resolver already gives it, and is named under that provider's base; its references, combined from both, are named and hashed under the same provider, so a reference only the second mirror carries gets a node the first does not have. Naming each reference by the mirror that carries it would be exact and needs the resolver to keep per-reference provenance. (2) A key-mapped provider's statement is stored with the keyed entity's ID (`domain:wikipedia.org$…`), not the upstream item's (`XDQ11$…`), so its upstream statement IRI (`https://internetdomains.wiki/entity/statement/Q11-…`) cannot be derived from it; it is named under the instance's base. Naming it upstream's way needs the adapter to keep the upstream item ID beside the statement, or a lookup of the item the keyed entity was mapped from (05 §4.1). Chapter text: 05 §1.5.

### A45. A key-mapped statement keeps its upstream item, and is named after it

- **Date:** 2026-11-08
- **Source:** Direct: James, review of A44 on 2026-11-08
- **Change:** amends §4
- **Summary:** A44 (2) named a key-mapped provider's statements under the instance's base, since a statement ID carries the keyed entity's ID and not the upstream item's. James overturned it: the upstream item is kept and the statement named after it, and the item is listed among the entity's identifiers. The item was already in the record: a key-mapped `put` carries `upstream_id`, the owner item, beside the keyed state (05 §4.2), and every statement of a keyed entity from one provider's record is that item's, so nothing was added to the statement model and no canonical encoding changed. What was missing was the carry-through: the resolved view keeps each contribution's upstream item; the renderer names a key-mapped statement's statement, reference and value nodes under the provider's base as A43 names a `WDQ…` statement's, with the item from the first member's graph where two graphs assert it (A44 case 1); the provenance route reports `upstream_id` and `upstream_iri` for such a graph; and the entity page's Identifiers tab lists the upstream item, linked, before the identifier statements. The limits are Q13. Chapter text: 05 §1.5; 18 §3.2 (`GraphState`); 19 §2.

Replaced text: 05 §1.5.

### A46. A job is reverted record by record, and a batch is a job the submitter keys

- **Date:** 2026-11-08
- **Source:** 0104 §1, §3
- **Change:** amends §8.3
- **Summary:** Reverting a job no longer appends one inverse change set: it is a job of its own, mode `revert`, that appends the inverse of each record the job wrote, in reverse order, attributed to the reverter, skipping and listing any record changed since; and a batch, a job opened by the first write naming a value hashed with the tenant and the operator, is one more kind of local job. Chapter text: 05 §3.3; 16 §2.2.

Replaced text: 05 §3.3.

### A47. A table of new items

- **Date:** 2026-11-08
- **Source:** 0104 §11
- **Change:** extends §8.5
- **Summary:** `Special:CreateEntities` is the editor's form of local bulk creation: a pasted or uploaded table, a column per term or property and a row per item, every row checked before anything is written, created as one keyed batch of interactive `create`s. Chapter text: 05 §3.5; 21 §6.6.

### A48. An edit that only repeats a statement writes nothing

- **Date:** 2026-11-09
- **Source:** Direct: Claude, while fixing an empty revision written by `wbcreateclaim`, 2026-11-09; unconfirmed
- **Change:** extends §8.5
- **Summary:** `wbcreateclaim` with a value the entity already had appended an `add` that merged onto the existing statement: a record and a revision that changed nothing, an activity row whose diff was empty, and `"claim": null` in the answer. The difference between two states of an entity, which every interactive entity edit is written from, now leaves out a new statement that the `add` would merge onto one the local graph holds and the edit keeps, where it brings no reference that one lacks; an edit with nothing else in it appends nothing, as an edit with no difference already did. `wbcreateclaim` then answers with the existing statement under its own GUID and the current `lastrevid`, still with `success: 1`, and with a warning in MediaWiki's `warnings` block, under `wbcreateclaim`, that the entity already has the statement, naming its GUID (James, design discussion of 2026-11-09: a warning rather than an error or a flag). A statement only a mirror asserts is still added to the local graph, and one that brings a new reference is still written, the reference merged on. Wikibase would have made a second, duplicate statement; merging is this section's rule. Chapter text: 05 §3.5.

### A49. Projected statements join the resolved view

- **Date:** 2026-12-02
- **Source:** 0116 §4
- **Change:** extends §3
- **Summary:** The statements projected onto an entity from a tenant's own statements (inverse properties, subproperties, transitive properties) are a contribution to its resolved view, the tenant's own, after the local graph and before the derived graphs; rank is the source statement's unless the local graph sets one. Chapter text: 05 §1.4; 06 §7.4.

### A50. An overwrite carries `baserevid`

- **Date:** 2026-12-13
- **Source:** Direct: James, design discussion of 2026-12-13
- **Change:** extends §8.2
- **Summary:** `create-or-add` takes `baserevid`, the revision an `overwrite` replaces, decoded and checked as 01 §7 checks any base; an `overwrite` whose match key finds an entity and that carries none is refused, and one that finds nothing creates the entity with no base needed. §8.2 required a base revision for a wholesale replace, but the change-set format had no field for one and the batch path wrote an `overwrite` with no check; an architecture review found it. `clear` in `wbeditentity` is not a wholesale replace and needs no base. Chapter text: 01 §7; 05 §3.2; payloads.md §3.2, §3.3.

Replaced text: 05 §3.2 ("`create-or-add` with `overwrite` and a base revision is that replacement").

### A51. How an overwrite's base is checked

- **Date:** 2026-12-13
- **Source:** Direct: Claude, while building A50, 2026-12-13; unconfirmed
- **Change:** extends §8.2
- **Summary:** The `add` an `overwrite` becomes carries its `baserevid` to the write, which checks it and does not store it, as payloads.md §3.3 has for any base. A `baserevid` in a provider's range asserts only that the entity has no local record, as any base in a mirror's range does; one in the local range that names no record of the entity is refused. An `overwrite` is written alone, never in a block, so that it gets its base check. Chapter text: payloads.md §3.3.

### A52. A batch types the snaks that name no data type

- **Date:** 2026-12-16
- **Source:** Direct: Claude, while building the indexing of identifiers written without a data type (found with SCA-639), 2026-12-16; confirmed by James, 2026-12-16
- **Change:** extends §8.6
- **Summary:** The property type map a batch is validated against also gives each snak of a `create`, `create-or-add` or `add` that names no data type its property's, before validation; a snak whose property the map does not know stays untyped, a `put` keeps the state its mirror served, and an `adopt` is typed by its adoption. It is the ingest API's half of 0084 A3: an untyped `external-id` snak was stored without its type and never reached `view.identifier`, so a later `create-or-add` could not match on it. Text added to 05 §3.7.

### A53. The `hold` operation

- **Date:** 2026-12-18
- **Source:** Direct: Claude, while building the takedown of a mirrored entity, 2026-12-18; unconfirmed
- **Change:** extends §8.2
- **Summary:** A mirror graph takes one more operation, `hold`: `{"op": "hold", "id": …}` holds its entity's key, and with `"release": true` lets it go. While a key is held no sync, batch or single write puts a record under it (0006 A66). It is written only by an operator's takedown of a mirrored entity and by its release, and validation refuses it in a batch or a job, in every graph. Its record carries no header key, revision ID or page ID: a record under the key would be the key's newest, which the version cursor, the base check and compaction all read as a state of the entity. It was made an operation of the change-set payload, as `retain` is one that states a policy about an entity, so that a mirror partition that exists takes it without a new payload type. Chapter text: 05 §3.2; 01 §5.4.

Replaced text: none.
