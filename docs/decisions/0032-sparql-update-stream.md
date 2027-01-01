# 0032. The SPARQL Update stream

- **Status:** Proposed
- **Date:** 2026-09-27
- **Updated:** 2027-01-01 (A29)
- **Author:** James Hare / Claude Fable
- **Uses:** [0002](0002-source-graphs-and-mass-ingest.md), [0004](0004-identity-clusters-and-equivalence.md), [0006](0006-log-integrity-and-erasure.md), [0018](0018-tenants.md), [0022](0022-federation.md), [0024](0024-subsidiary-accounts.md), [Wikibase contract](../api/wikibase-compat.md)

## Context

[0013](0013-postgres-storage.md) §8 made RDF an output: `triplespace-rdf` streams the resolved view, the source graphs and the metadata graph as N-Quads into two dump products, and an external triplestore loads them. Nothing keeps that triplestore current. The activity stream of [0020](0020-change-feeds.md) §4 carries change sets, page operations and log events, which is what another Triplespace instance or a bot wants and what a triplestore cannot use. A QLever instance loaded from last week's dump is a week behind until it reloads, which at Wikidata scale is hours of work.

Wikidata's answer is the WDQS updater: a stream of per-entity diffs, each one `DELETE`s and `INSERT`s, applied to Blazegraph in order. QLever now accepts SPARQL 1.1 Update, as do Oxigraph, Fuseki, Virtuoso and GraphDB. James's requirement is that Triplespace **emit a SPARQL Update stream** that any of them can apply.

Three things are already in place. The resolution projection re-resolves an entity whenever any contributing record changes and bumps `resolved_version` ([0013](0013-postgres-storage.md) §5.1); the diff of [0012](0012-api-requirements.md) §7 already computes the truthy triples added and removed by a change; and every dump is a projection of a known point in the log. What is missing is the **delta** between two resolved states as triples, kept long enough for a consumer to fetch, ordered so that consumers agree, and serialized as Update requests.

Three choices James made in review shape the rest: the stream is **selectable per subscription** (the resolved view alone, or with source and metadata graphs); delivery is **pull**, with a sync client the operator runs, so the instance never holds a consumer's credentials; and blank nodes are **skolemized** in the stream and in the dump it continues from, so every delete is `DELETE DATA`.

## Decision

### 1. The stream is the dump, kept current (extends 0001 §2 and 0013 §8)

*Current text: [02](../architecture/02-graphs-rdf-and-query.md) §6.1.*

### 2. The delta is computed when the view changes (extends 0013 §7; uses 0002 §2–3)

*Current text: [02](../architecture/02-graphs-rdf-and-query.md) §6.2.*

### 3. Storage: `view.rdf_delta` (extends 0013 §5.6)

*Current text: [03](../architecture/03-storage-caches-and-search.md) §4.11, §5.*

### 4. Tenants: shared deltas and overlay deltas (uses 0018 §6)

*Current text: [08](../architecture/08-tenants-and-instances.md) §10.5.*

### 5. Erasure and hiding reach the consumer, and the store (extends 0014 §5; uses 0006 §7)

*Current text: [02](../architecture/02-graphs-rdf-and-query.md) §6.3.*

### 6. Delivery: pull, with a sync client (extends 0012 §5)

*Current text: [02](../architecture/02-graphs-rdf-and-query.md) §6.4, §6.5.*

### 7. Blank nodes are skolemized (extends 0013 §8)

*Current text: [02](../architecture/02-graphs-rdf-and-query.md) §4.3.*

### 8. What this stream is not

*Current text: [02](../architecture/02-graphs-rdf-and-query.md) §6.6.*

### 9. Crates (amends 0005 §2 and §4.4)

*Current text: [22](../architecture/22-crates-and-stack.md) §2.1.*

## Consequences

- **A triplestore can stay current** with any Triplespace tenant by loading one dump and following one stream, using only standard SPARQL 1.1 Update. QLever is the first target; nothing is specific to it.
- **The dump and the stream are one contract.** At every cursor the stream reproduces the dump. A test loads a dump into Oxigraph, applies the stream to a later cursor, and compares the result with the dump taken at that cursor, for every `graphs=` form; erasure and hiding cases are in the fixture set.
- **Deltas are stored, not recomputed.** `view.rdf_delta` grows with the instance's rate of change times the retention window, not with the size of the mirrors: a Wikidata sync of a million changed entities is a million rows, for thirty days. At Wikidata's edit rate that is on the order of 10^8 rows and tens of gigabytes in the window; the bootstrap audit of 0013 should measure it beside `entity_ref`.
- ~~**Cluster changes fan out twice.** Once into the resolved view, as 0004 accepts, and now into the stream, where a consumer receives one event per referrer. Linking a heavily cited author is a burst of events; the consumer applies them in order and is done.~~ *The stored graph is in source form, so a cluster change recomposes the cluster's members only and there is one delta per member and none per referrer (A8).*
- **Erasure has a sixth layer to walk** and a window that bounds it, as with every other derived copy.
- **Rebuilds invalidate cursors.** A `view` rebuild is a new epoch and every consumer reloads. Rebuilds are rare and announced; the epoch makes the failure loud rather than silent.
- **Skolem IRIs are a documented departure**, confined to somevalue snaks, offered as a second dump form and never in the plain one. A Wikidata tool that counts blank nodes sees the plain dump; a store that follows the stream sees IRIs.
- **The instance does no pushing.** Operators run `sparql-sync` where the triplestore is, with that store's credentials. The instance's cost is serving a filtered range read, which is the cost of any feed.
- **The local quad store gets simpler.** One delta table feeds the instance's own SPARQL endpoint and everyone else's.

## Open questions

- **Q1. Retention default and the epoch's lifetime.** Thirty days is a guess; the right value is the longest a consumer is expected to be down, measured against the table's size at Wikidata scale.
- **Q2. Metadata-graph volume under `full`.** *Settled by A2.*
- **Q3. Batching within an event.** *Settled by A2.*
- **Q4. Other formats.** RDF Patch (Jena's delta format) and LDES both express the same delta; whether to offer either beside SPARQL Update, once a consumer asks.
- **Q5. A farm-wide stream.** Whether a consumer may subscribe to every tenant's resolved view at the farm base, each event carrying its tenant, under the `feeds.farm_wide` policy of [0028](0028-tenancy-policy.md) §9.
- **Q6. The skolem hash input.** *Settled by A2.*
- **Q7. Consumers verifying what they applied.** *Settled by A2.*

## References

- [SPARQL 1.1 Update](https://www.w3.org/TR/sparql11-update/) and the [SPARQL 1.1 Protocol](https://www.w3.org/TR/sparql11-protocol/) (`application/sparql-update`)
- [QLever: SPARQL Update support](https://github.com/ad-freiburg/qlever) and [QLever access tokens](https://github.com/ad-freiburg/qlever/wiki)
- [Wikidata Query Service Streaming Updater](https://wikitech.wikimedia.org/wiki/Wikidata_Query_Service/Streaming_Updater) (per-entity diffs, Kafka offsets as cursors)
- [RDF 1.1 Concepts §3.5 — Replacing blank nodes with IRIs (skolemization)](https://www.w3.org/TR/rdf11-concepts/#section-skolemization)
- [Server-sent events](https://html.spec.whatwg.org/multipage/server-sent-events.html)
- [RDF Patch](https://afs.github.io/rdf-patch/), [LDES — Linked Data Event Streams](https://w3id.org/ldes/specification)
- [0013 — Postgres as the log store and serving model](0013-postgres-storage.md) §8, [0020 — Change feeds](0020-change-feeds.md) §4, [0022 — Federation](0022-federation.md) Part A

## Amendment log

### A1. Crate table

- **Date:** 2026-09-27
- **Source:** 0005 §2
- **Change:** supersedes §9
- **Summary:** 0005 §2 is the one crate table CI checks, and carries every change this section listed (0005 A28). The paragraph on the local quad store as a consumer, which followed the table, moved to §6 at conversion.

Replaced text: §9 of this ADR.

### A2. Decisions of 2026-09-27 (evening)

- **Date:** 2026-09-27
- **Source:** Direct: James, decisions of 2026-09-27 (evening)
- **Change:** amends §1, §3, §6, §7
- **Summary:** Decision 16, 0032's calls: `metadata=local` by default and `metadata=all` on request, on the stream and the full dump alike (§1); one event per appending transaction, with a `txn` column (§3, §6); skolem IRIs content-derived under `https://scatter.red/genid/` (§7); provenance (tenant, partition, offset, revid) as a comment line per event, never as triples (§6). The sections were revised in place. This settled Q2, Q3, Q6 and Q7.

Replaced text: not recorded; the sections were revised in place before the repository's history begins (commit `1e53c95`, 2026-09-27).

### A3. Converted to the 0050 format

- **Date:** 2026-10-01
- **Source:** 0050 §13
- **Change:** consolidates §1–9
- **Summary:** A1–A2 were folded into the Decision. The open questions were numbered. §9's quad-store paragraph moved to §6. No decision changed. Before this, A2 was four struck questions with notes. The file before conversion is commit `0b26a3a`.

### A4. The query service

- **Date:** 2026-10-04
- **Source:** 0059 §1
- **Change:** extends §6
- **Summary:** The local quad store, a consumer of `view.rdf_delta`, now has one reader: the query service of 0059, which answers compiled queries and raw SPARQL from it. Nothing about the stream or its deltas changes.

### A5. Who renders each side of a delta

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** corrects §2
- **Summary:** `scatter-wikibase-rdf` renders the resolved-view and source-graph (`resolved`, `local`, `mirror/{provider}`) sides of a delta; `triplespace-rdf` renders the metadata-graph sides, since the revision, actor, event and provenance nodes are its vocabulary (0013 §8). §2 had named `scatter-wikibase-rdf` for every side. (PENDING A19)

Replaced text: §2 of this ADR.

### A6. Current text relocated to the architecture chapters

- **Date:** 2026-10-09
- **Source:** 0050 §14
- **Change:** relocates §1–§9

### A7. The sync client's marker triple

- **Date:** 2026-10-09
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** extends §6
- **Summary:** Beside committing its cursor to its state file, `sparql-sync` writes a marker triple `<{base}/.well-known/query> scatter:cursor "{epoch}:{seq}"` in the store's default graph after each batch, which the query service reads to check the endpoint's position (0059 §2). The two were compatible but §6 did not say so. (PENDING T1)

### A8. Source form: one delta per member, the fused body under every member

- **Date:** 2026-10-09
- **Source:** 0082 §1, §3, §4, §5
- **Change:** amends §2; extends §1, §3, §4
- **Summary:** The internal graph is in source form: the dump and the stream carry the IDs each source wrote, and the response-time rewriting of entity IDs to a consumer's preferred form never applies to either (§1); `rdf_delta.entity_id` is in source form (§3). In RDF the fused body is emitted under every member's concept IRI with `owl:sameAs` between the members, in the dump and in the stream alike. The shared deltas of §4 are computed under the instance's policy record, and the shared query store holds the same shape: one shared resolved graph and an overlay graph per tenant. 0082's table names §2 and §4; the chapters also cite 0082 §3 for §1's text and 0082 §1 for §3's column comment, which are extensions. Chapter text: 02 §6.2. (REVIEW G1, G3, G5, G6)

Replaced text: 02 §6.2.

### A9. The delta is a tier-3 consumer; one sequencer; per-tenant epochs

- **Date:** 2026-10-09
- **Source:** 0083 §3, §7
- **Change:** amends §2, §3, §5; extends §6
- **Summary:** The delta is computed by a tier-3 consumer of composition events behind the `site` setting `updates.enabled` (default off), with its own queue, rate and lag, in no write's transaction and off during bootstrap and bulk modes; it reads the old state from `view.graph_state` (delta graphs) and the previous composed row, and the new state from the composed row, and it is not computed in any write or any composition (§2). `rdf_delta` is indexed by `(partition, "offset")` so the erasure purge reaches metadata-only rows (§5). 0083's table gives a row for §4 (by §7); the chapter section that holds §4, 08 §10.5, cites 0082 §5 and not 0083, so the row is corrected to §6, whose chapter text (02 §6.4) cites 0083 §7. (REVIEW G10, G14)

Replaced text: 02 §6.2.

Replaced text: 03 §4.11.

Replaced text: 02 §6.3.

### A10. The skolem hash is over the statement UUID

- **Date:** 2026-10-09
- **Source:** Direct: James, design review of 2026-10-09
- **Change:** amends §7
- **Summary:** The skolem IRI's hash is over the **statement UUID**, never the entity part of the statement ID, so the node is the same under every member ID the fused body is emitted under and whatever form a consumer asked for; the snak role (main snak, qualifier, reference); the property; and an index defined as the snak's position within its role on the statement. A reference snak hashes the reference hash in place of the index, so identical references share a node as they share a `ref:` IRI. The hash function and the byte layout of the preimage are fixed in `wikibase-compat.md`. The federation parts of the same row (bootstrap from the export bundle, record bodies on the stream for `source = local`, `verified_at_size` in `entity_source` only, a `delete/statement` event) are logged in 0022. (REVIEW G48)

Replaced text: 02 §4.3.

### A11. Dumps from a replica under one snapshot

- **Date:** 2026-10-09
- **Source:** Direct: James, design review of 2026-10-09
- **Change:** extends §1
- **Summary:** A dump is taken from a replica under `pg_export_snapshot()`, with parallel workers sharing the one snapshot, so that every file of a dump describes one instant and the primary is not read; the stream a consumer follows from that dump is served from a replica too, since its single sequencer (A9) makes insert order commit order. The rest of the row — the embedded query backend is the small profile's and is refused above a configured triple count, the Wikidata profile requires `query.backend = remote`, `term_prefix` is kept as schema and not read by the large profile — is logged in 0059, 0013 and 0033. Nothing of §1's chapter text is contradicted; the dump rule is stated in 02 §4.1. (REVIEW G49)

### A12. A dump reads the primary where there is no replica

- **Date:** 2026-11-07
- **Source:** Direct: James, design discussion of 2026-11-07
- **Change:** amends §1
- **Summary:** A11 took every dump from a replica so that the primary is never read. Single-node installs, Librarybase's among them, have none. Asked, James chose that `triplespace dump` reads the replica the operator names (`--replica`, `TRIPLESPACE_REPLICA_URL`) and otherwise the primary, under the same exported `REPEATABLE READ` snapshot either way, so a dump describes one instant wherever it is read and only the load's placement differs. Chapter text: 02 §4.1.

Replaced text: 02 §4.1.

### A13. The skolem hash is specified with the dumps

- **Date:** 2026-11-07
- **Source:** Direct: James, design discussion of 2026-11-07
- **Change:** amends §7
- **Summary:** §7 said the hash function and the preimage's byte layout were fixed in wikibase-compat.md, and they were not. Asked whether to leave the skolem form for the update stream or specify it with the dumps, James chose to specify it now and write the skolemized form beside the plain one: SHA-256 over the inputs §7 names, as lowercase hex, under `https://scatter.red/genid/`, the layout and a test vector in [wikibase-compat.md](../api/wikibase-compat.md) §5.7. Chapter text: 02 §4.3.

Replaced text: 02 §4.3.

### A14. The skolem preimage: property IRIs, per-property indexes, references without the UUID

- **Date:** 2026-11-07
- **Source:** Direct: Claude, while building the skolemized dumps (SCA-301), 2026-11-07; confirmed by James, 2026-11-08
- **Change:** extends §7
- **Summary:** Five calls made writing the layout A13 asked for. (1) The property enters as its concept IRI, not its ID, so two instances that prefix one upstream property differently (a registry provider and a tenant source of the same Wikibase) agree. (2) The index is the snak's position among its property's snaks in the role, not among all the role's snaks, so adding a qualifier of another property does not rename an existing node. (3) A reference snak hashes the reference hash in place of the statement UUID, not of the index: with the UUID in it, two statements citing one reference would give its unknown value two nodes while sharing its `ref:` node, and a store fed both would hold a reference with two unknown values. (4) The UUID is upper-cased, as Wikibase writes it, since statement IDs compare without case. (5) The property's `owl:complementOf` restriction, Wikibase's other blank node, is skolemized from `novalue|{property IRI}`. The plain form labels each blank node with the same hash, so the two forms map one to one; a dump's two files show it. Chapter text: 02 §4.3; [wikibase-compat.md](../api/wikibase-compat.md) §5.7.

### A15. The old state is what the stream last showed; `txn` is stamped when work is queued

- **Date:** 2026-11-22
- **Source:** Direct: James, design discussion of 2026-11-22
- **Change:** amends §2, §3
- **Summary:** The delta consumer takes an entity's old triples from its own record of what the stream last showed, a table `view.rdf_shown` keyed by tenant, graph and entity, and not from a previous composed row, which the write path does not keep: `view.entity` is replaced in place. The table is filled once when `updates.enabled` is turned on, in one dump-sized pass that stores no delta and begins a new epoch; it costs a second copy of the public triples in Postgres and leaves tiers 1 and 2 untouched. Asked the same day what `txn` should be, since no transaction ID is recorded anywhere, James chose to stamp it when composition queues the consumer's work, with `pg_current_xact_id()`, and carry it to `rdf_delta`; one event per record was the alternative, which would deliver an edit that appends several records as several events. He also chose the order of the work under SCA-239: this stream first, for the `resolved` and `local` graphs, with the metadata graph and `full`, then 0059, then 0063, as separate changes. Chapter text: 02 §6.2; 03 §4.11.

Replaced text: 02 §6.2; 03 §4.11.

### A16. A shared delta is rendered under a reserved base; overlays have spans

- **Date:** 2026-11-22
- **Source:** Direct: James, design discussion of 2026-11-22
- **Change:** extends §3, §4
- **Summary:** A shared-row delta is rendered once under the reserved base `https://tenant.invalid/` and stored with the empty-string tenant; a tenant's stream writes its own base in its place, in IRIs only. §4 stored the delta once without saying how one stored delta could be byte-identical to every reading tenant's dump, which renders each entity with that tenant's base; read from the renderer, the base is the only thing a mirrored entity's triples take from the tenant, in the document node and in any statement not named as its upstream names it, and a test that renders one mirrored entity for two tenants holds the renderer to that. The consumer records in `view.rdf_overlay` the span of `seq` over which a tenant overlays a shared entity, and a shared delta is left out of that tenant's stream inside a span only; asking whether an overlay exists when the stream is read would drop or admit shared deltas from before or after it. A tenant's read restriction on a shared entity is an overlay with nothing in it. James was offered per-tenant deltas for the first build and chose to build the shared form now, on this proposal. The stored bytes of a shared delta are therefore the dump's only after the substitution, the one exception to the rule that a delta's lines are never written again. Chapter text: 08 §10.5; 03 §4.11.

### A17. Calls made building the stream: shared nodes, the epoch row, the head, the routes

- **Date:** 2026-11-22
- **Source:** Direct: Claude, while building the update stream (SCA-239), 2026-11-22; calls 1, 2, 4, 5 and 10 confirmed by James, 2026-11-22; the rest confirmed by James, 2026-12-03
- **Change:** extends §2, §3, §6
- **Summary:** Ten calls made writing the consumer and its routes. (1) Reference and value nodes are named by the hash of their content and shared between entities, so a per-entity difference would delete a node another entity still shows; the consumer counts the entities showing each node per tenant and graph in `view.rdf_node` and deletes a node's triples only with the last. Across the shared stream and a tenant's own rows the count errs toward keeping a node, so an overlay can leave an orphan node behind and never a missing one. (2) The transaction of A15 travels in the work key, `{txn}:{entity ID}`, and `ops.projection_work` gains no column, since a consumer is handed keys and nothing else. (3) `ops.tenant_epoch` gains `enabled`, `filled` and `horizon`: work is queued for a tenant while its row is enabled, the server brings the rows in line with `updates.enabled` every minute, the shared stream is on while any tenant's is, and `horizon` is the `seq` before which a cursor is refused, set by the fill and moved by the sweep. (4) A stream's head is the last delta stored, read in the reader's snapshot, and that is the cursor a dump is stamped with; a dump taken while work is queued holds changes whose deltas follow its cursor, which is harmless because both operations are set operations. (5) Changes to one entity that are queued together are one delta, and an event is the deltas of one composing transaction within one batch of the consumer. (6) A change to the rendering version refills the tenant and begins a new epoch. (7) Both sides are sorted N-Triples lines under TOAST's lz4, not N-Quads and not a codec of the crates'; `seq` is a sequence drawn under one advisory lock; the sweep runs hourly, per tenant, with `updates.retention`. (8) `GET /updates` gives the next cursor in an `Updates-Cursor` header beside the `Link`; a tenant whose stream is off answers `404` `ts-updates-off`; the `410` body names `{base}/dumps/` and the current cursor rather than one dump. (9) An entity's read restriction queues it for the consumer from the moderation projection, since no composition follows one. (10) A backup carries `ops.tenant_epoch`, so that a cursor from before a restore cannot pass as current, and a restore begins a new epoch for every stream and has it record its graphs again, since the rebuild left no deltas. Not built by this change, and still §1–§6 as written: the metadata graph and `graphs=full`, mirror source graphs, the batch files, the erasure purge of stored rows, the record in an event's provenance line, the `412`, the `stream` rate class, a tenant's own provider list, and `sparql-sync` loading the dump on its first run; it polls `GET /updates`, posts each document with the marker triple of A7 as one more request, and commits its cursor once the store has answered. Chapter text: 02 §6.2, §6.4; 03 §4.11.

### A18. A bulk load turns the stream's fill off, and ends with a refill and a new epoch

- **Date:** 2026-12-03
- **Source:** Direct: James, design discussion of 2026-12-03 (SCA-477)
- **Change:** extends §2
- **Summary:** A bulk or bootstrap load on a tenant whose stream is on turns the stream's fill off for the load; when the load ends, the tenant is refilled and a new epoch begins, so a consumer reloads from the dump. The text already said such a load produces no deltas; as built, a bulk sync queues every entity for the delta consumer and produces them, because skipping them alone would leave `view.rdf_shown` stale and every later delta for those entities wrong. James chose the text over amending it to the code: choosing bulk mode is the operator saying the load is a reload, and a delta for every entity of such a load is work no consumer reads. The refill is what keeps `view.rdf_shown` right. Not built at this entry; the refill is one transaction today and needs batching for a large mirror (SCA-477). Chapter text: 02 §6.2.

Replaced text: none; 02 §6.2 gains the refill and the new epoch.

### A19. Which loads switch the stream off, and a fill in batches

- **Date:** 2026-12-04
- **Source:** Direct: Claude, while building A18 (SCA-477), 2026-12-04; confirmed by James, 2026-12-04
- **Change:** extends §2
- **Summary:** Builds A18 with these calls:
  - The load that switches the stream off is a dump sync, `triplespace sync --dump`, whether it runs in bootstrap mode or as the ordinary sync. A crawl, which only queues entities for the follower, does not, and neither does a tenant's bulk job over an NDJSON batch, which may be a handful of entities.
  - A load into a provider's mirror switches off every stream that is on, the shared one and each tenant's, and its end refills each from a new epoch: its shared rows are read by every tenant's stream, and a tenant that overlays a mirrored entity has rows of its own that the load recomposes. A load into a tenant's source does so for that tenant alone.
  - The switch is a column, `ops.tenant_epoch.loading`. While it is set, composition queues no work for the delta consumer and the consumer stores nothing; the stream serves nothing for the tenant, as before its first fill. The load's end clears it and queues the fill, and so does a load that fails. A load that is killed leaves it set until the load is run again and ends, or the stream is turned off and on.
  - `sync --keep-stream` leaves the stream on, so that the load's changes are deltas as a follower's are. A18 has choosing a bulk load be the operator saying it is a reload; nothing let the operator say otherwise, and a weekly re-sync that changes little would send every consumer back to the dump.
  - A fill is done in batches of a thousand entities, in entity-ID order, each a unit of work that queues the next (`fill_at`, `fill_start`). The stream's epoch and horizon are set by the last batch, at the `seq` where the fill began. An entity that changes while a fill is under way is recorded again without a delta where the fill has passed it, and left for the fill where it has not. Emptying what the stream stored for the tenant is still one statement, in the first batch.
  - Not done here: measuring `view.rdf_shown`, `view.rdf_node` and `view.rdf_delta` in the bootstrap audit (SCA-477), and a fill at Wikidata's size, which has not been run.

  Chapter text: 02 §6.2; 03 §4.11.

Replaced text: 02 §6.2; 03 §4.11.

### A20. A hidden entity leaves the stream without its content

- **Date:** 2026-12-07
- **Source:** Direct: James, 2026-12-07, chose this ("Retract without content") over leaving the stream as it was, after a probe read a restricted entity's label and statements in the stream's `DELETE DATA`
- **Change:** amends §2, §5; extends §3, §6
- **Summary:** §5 had a read ACL produce a delta whose deleted side named every triple that left the public form, so the stream published to any reader, in the act of hiding an entity, what the entity had said; and the deltas stored while it was public went on serving its content for the retention window. Now the delta that takes a deleted or read-restricted entity out of a graph holds **patterns** and no triples, served as `DELETE WHERE`, and the same transaction rewrites every delta the stream stored for the entity in that graph to patterns too. `view.rdf_delta` gains the column `retracted`. A consumer that had applied the earlier deltas holds what it was sent, as with erasure; the patterns reach it next.

  Chapter text: 02 §6.2, §6.3, §6.4; 03 §4.11.

Replaced text: in 02 §6.3, "An `erase` record or a read ACL produces a delta whose deleted side names every triple that left the public form" now speaks of erasure alone; in 02 §6.2, "A **read ACL** or an **erasure** produces a delta whose deleted side is what left the public form and whose inserted side is empty, or the tombstone form where one exists."

### A21. Calls made building A20: which nodes a pattern names, and what is rewritten

- **Date:** 2026-12-07
- **Source:** Direct: Claude, while building A20, 2026-12-07; confirmed by James, 2026-12-07
- **Change:** extends §5
- **Summary:** Six calls:
  - A pattern names a subject by its IRI, `<s> ?p ?o`, for the entity, its statements and whatever else of its own the entity showed. These IRIs hold the entity's ID, a statement's UUID or a hash, and no content.
  - A **sitelink's node** is named by the title it links to, so it is never named: it goes by `?s schema:about <entity> . ?s ?p ?o`, which takes the entity's data node with it. A **site's node** (`wikibase:wikiGroup`) is shared by every entity linked to that site and is left in place.
  - A **reference or value node** the entity was the last to show is named by its IRI, which is the hash of its content. Someone who guesses the content can confirm the guess from the hash; the content is not sent. One that another entity still shows stays, as under A17.
  - An **earlier delta** is rewritten in place and keeps its `seq`, `txn` and time: its two sides are emptied and it holds the patterns for the subjects it touched, except reference and value nodes it brought in, which another entity may show. A consumer that reads the range afterwards therefore drops the entity at its first delta in the range and is sent nothing of it after; the cursors do not move.
  - This applies wherever the consumer finds an entity present and showing nothing: a deletion, a read restriction on the entity or on anything that encloses it, and a mirrored entity's tombstone. An entity that leaves a graph any other way is a delta of triples, as before.
  - A tenant that hides a **shared** entity gets the pattern delta in its own rows; the shared rows stored earlier are not rewritten, since they are every tenant's and hold a mirror's public data.
  - Not done here: the erasure purge of §5, which is still not built; batch files under `/dumps/updates/`, which are not written yet and would need rewriting the same way.

  Chapter text: 02 §6.3.

Replaced text: none; 02 §6.3 gains the paragraph.

### A22. A namespace's or a graph's read restriction begins a new epoch

- **Date:** 2026-12-09
- **Source:** Direct: James, design discussion of 2026-12-09
- **Change:** extends §6
- **Summary:** A tenant's epoch is also bumped by a `read` restriction written, changed or retired on one of its namespaces or graphs, through a fill, as 0118 A11 decides and for its reasons: the stream follows such a restriction by having its consumers reload, not by a delta for every entity it encloses. Not built. Chapter text: 02 §6.4; 09 §9.7.

Replaced text: none.

### A23. An erased entity leaves the stream as a hidden one does, in the erasure's unit of work

- **Date:** 2026-12-24
- **Source:** Direct: Claude, while building 0126 §2, 2026-12-24; unconfirmed
- **Change:** amends §5
- **Summary:** An erasure that takes content out of an entity's public form withdraws the entity from the stream in its own unit of work: the deltas stored for it are rewritten to patterns, what the stream last showed of it is forgotten, a delta of patterns is stored, and the consumer then inserts its whole public form. Before, nothing in the erasure touched the stream's tables: the stored rows kept the erased triples until the retention sweep, thirty days by default, and the consumer's next delta wrote them once more on its deleted side. Three calls were made. The deleting delta holds patterns and not the erased triples, which §5 said it would name: naming them publishes them again to every reader, which is the reason A20 gave for hiding, and it holds for erasure with more force. The whole entity is withdrawn and inserted again, not only the triples that went, because a pattern names a subject and not a triple. And the rewrite runs in the erasure's unit of work and not as a later step of the erasure path, as the composition does (0126 A4), so the retention window no longer bounds how long an erased triple stays in the table. A takedown in a mirror partition does the same for the shared stream and each tenant whose rows hold the entity. Chapter text: 02 §6.3.

Replaced text: 02 §6.3, the paragraphs on the consumer and the store.

### A24. An erasure reaches the stream of a wiki that is no longer public

- **Date:** 2026-12-24
- **Source:** Direct: Claude, while building 0126 §2, 2026-12-24; unconfirmed
- **Change:** extends §5
- **Summary:** An erasure rewrites an entity's rows of the stream whether or not an anonymous reader may read the wiki now. The stream is not written while a wiki is private, and still holds what it stored while the wiki was public; the erasure's handler skipped a private wiki, so those rows kept the erased triples. A code review of the branch found it. Chapter text: 02 §6.3.

### A25. A fill records the shared entities the tenant hides

- **Date:** 2026-12-26
- **Source:** Direct: Claude, while fixing what a review of the branch found, 2026-12-26; unconfirmed
- **Change:** extends §2, §4
- **Summary:** A fill of a tenant's stream has a second pass, after the tenant's own entities: the shared entities that the tenant hides from an anonymous reader and holds no row of, each recorded with an overlay that shows nothing, as when a change of one is applied. A fill empties the tenant's overlays, and the first pass walks only the tenant's own rows, so after a fill a mirrored entity hidden by its own restriction, its set's, its namespace's or its graph's had no overlay, and the provider's next change to it went out in the tenant's stream. The fill of 0118 A11, which a namespace's or a graph's restriction queues, was the common way to it. `ops.tenant_epoch.fill_shared` says which pass a fill under way is in. The candidates are read from the reader's index of what is hidden, and each is decided by its chain; a tenant that hides no entity has no second pass. A review of the branch found the gap. Chapter text: 03 §4.11; 09 §9.7.

### A26. A hidden entity leaves the stream before the restriction is answered, with what held something of it

- **Date:** 2026-12-29
- **Source:** Direct: Claude, while building the fixes of the 2026-12-29 review of 0126, 2026-12-29; unconfirmed
- **Change:** amends §5
- **Summary:** A `read` restriction on an entity or on a set withdraws the entity from the stream in the unit of work that applies it, as an erasure does (A23), and with it each entity whose public form held something of it: in that unit of work, one an inverse rule had projected its statement onto; in the composition that follows its commit and precedes its answer (03 §6.2), the other members of its cluster. A20 had the consumer do it for the hidden entity, so `GET /updates` answered with what was hidden until the worker ran, and it was never done for the others: their next deltas took the statement out, and the stored ones went on naming the hidden entity, or holding what a hidden member of the cluster said, for the retention window. The consumer still runs afterwards and inserts what is public of each. A restriction that reaches more than 1,000 entities begins a new epoch in place of a delta for each. A tenant whose stream could hold such rows from an earlier restriction begins a new epoch when migration `0092_stream_hidden` runs. Decided in 0126 A49 and A51. Chapter text: 02 §6.3; 03 §4.11; 09 §9.7.

Replaced text: 02 §6.3; 03 §4.11.

### A27. The stream is read through a tenant's own list of hosts

- **Date:** 2027-01-01
- **Source:** Direct: Claude, while building the lists of SCA-271, 2027-01-01; unconfirmed
- **Change:** extends §2, §4, §6
- **Summary:** The lists of hosts that may be linked (0026 §3) hold in the stream as they do in a dump. (1) What is stored has the farm's list applied, which is one for every tenant; a tenant's own is applied as its stream is read, so the shared deltas stay one set for all. (2) The count of an entity's sitelinks, which a shared delta gives for every tenant, is left out for a tenant with a list of its own, in the dump as in the stream: it would be wrong there, and the stream could not say the right one without a delta for each tenant. (3) A change of a tenant's own list begins a new epoch of its stream, so its consumers load a dump again; the other choice is to render every entity the list concerns for that tenant. (4) A change of the farm's list queues the entities that link to a host it added or removed, and begins no epoch. (5) The stream of a source graph is not read through the lists. Chapter text: 02 §5.5, §6.2, §6.4.

Replaced text: none.

### A28. The stream is read through a tenant's own site aliases

- **Date:** 2027-01-01
- **Source:** Direct: Claude, while building the site aliases of SCA-271, 2027-01-01; unconfirmed
- **Change:** extends §2, §6
- **Summary:** A tenant's own site aliases (0026 A21) hold in the stream as they do in a dump, and are applied as its own list of hosts is (A27): what is stored is under the aliases every tenant has, and the title and the language of a page on a host that only the tenant has an alias for are given as its stream is read. Each line is read alone, so that a consumer is told to delete just what it was given. A change of the aliases begins a new epoch of the tenant's stream. Chapter text: 02 §5.5, §6.2.

Replaced text: none.

### A29. An epoch is numbered by the clock

- **Date:** 2027-01-01
- **Source:** Direct: Claude, while building what a restore leaves wrong in the numbers that others remember, 2027-01-01; unconfirmed
- **Change:** amends §3, §6
- **Summary:** A stream's epoch is the time it began, in microseconds since 1970, or one past the last where the clock is behind that. Epochs counted from 1, so a stream first turned on after a backup, on the original and on the restored database, had epoch 1 on both, and a cursor of the one passed as current on the other, which then sent deltas against a graph its reader did not hold. A tenant erased and made again under its slug began at 1 again as well. The L0 epoch has been numbered this way since 0014 A39. A random number was the other choice: it would do as well, but would say nothing to whoever reads a cursor. An epoch begins in one place, where a fill ends, so turning a stream on, a load, a restriction, a new rendering version and a restore (0103 A25) all follow the rule. An event stream that is open when its epoch ends is ended, or it would send the changes of the next epoch, which may be another tenant's, under the positions of the last. An epoch that stands when a server is upgraded keeps its number, so no reader is told to start over by the upgrade. Chapter text: 02 §6.4; 03 §4.11.

Replaced text: none; 02 §6.4 and 03 §4.11 gain the rule.
