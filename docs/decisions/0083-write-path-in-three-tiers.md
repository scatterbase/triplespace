# 0083. The write path in three tiers: recording, composition, consumers

- **Status:** Proposed
- **Date:** 2026-10-09
- **Updated:** 2026-12-08 (A12)
- **Author:** James Hare / Claude Fable
- **Uses:** [0082](0082-source-form-and-the-shared-view.md), [0084](0084-wikibase-writes-against-the-resolved-view.md)

## Context

[0013](0013-postgres-storage.md) §7 made an interactive write one transaction: append, ID allocation, the base check and "projections 1–5 for the affected keys" commit together, under the partition's row lock, with a budget (1,000 rows or 250 ms) after which fan-out is queued. That was right for one tenant and a few projections. Every later ADR then attached its own work to the same point: constraint checks ([0031](0031-property-constraints.md) §2), the RDF delta ([0032](0032-sparql-update-stream.md) §2), scope membership ([0060](0060-scopes.md) §5), tasks ([0061](0061-sprints-and-tasks.md) §6), schema validation ([0064](0064-entityschema-and-validation.md) §5), entity-usage classification ([0043](0043-lua-modules.md) §10), report entries ([0047](0047-special-pages.md) §4.3), per-resolution ACL lookups ([0056](0056-security-model.md) §14), and the overlay recomputation of every tenant on every shared record ([0013](0013-postgres-storage.md) §5). The chapters ([03](../architecture/03-storage-caches-and-search.md) §6) put the whole chain in one place, and the review of 2026-10-09 ([docs/audits/architecture-review-2026-10-09.md](../audits/architecture-review-2026-10-09.md)) read it against the core use case, a Wikidata `full` mirror re-synced weekly beside local editing and OpenAlex.

What it found: a budget bounds one editor's latency, not the chain; the lock is held through every synchronous projection, so one tenant's interactive edits serialize behind each other's projections at single digits per second under load (F-01-8); the only bulk mode is bootstrap into an empty partition, so the paths the next phase will actually walk — `linked` → `all`, weekly re-syncs of millions of entities, adding a provider to a live instance — go through the interactive path one record at a time (F-04-2, F-01-6); the current state of a delta graph is stored nowhere, so re-resolution and the delta replay a key's history inside the transaction (F-01-2); concurrency between the inline path and the worker, and the L1 write before commit, are unspecified (F-01-9); and "a rebuild truncates and replays from offset 0" is unaffordable for a mirror, unsafe for the two projections that have side effects, and silent about replay order across partitions (F-19-2, F-10-4, F-13-4, F-10-5, F-07-7, F-13-7). The stream's cursor is not commit-ordered, the activity stream's cursor is ordered by source time, and the delta table is both "rebuilt from the log" and "stored, not recomputed" (F-02-2, F-02-3, F-16-4).

James named the genre: "writes where Wikidata items are nearby have big downstream consequences", and asked for ways to uncouple the write path from the graph composition path. This ADR is that uncoupling. [0082](0082-source-form-and-the-shared-view.md) removed the worst link of the chain (referrers never need recomposition for identity); this ADR removes composition from the transaction and makes it a pure function, then hangs everything else off composition instead of off writes.

### Direction

James's direction, from the design review of 2026-10-09:

- **"I think one genre of problem you're describing is 'writes where Wikidata items are nearby have big downstream consequences'. Let's talk about that issue more, including ways we can uncouple the write path from the graph composition path."**
- On the three tiers as proposed: **"I think your proposed solution is sound."**

## Decision

### 1. Tier 1: the appending transaction records (amends 0002 §8, 0005 §4.2, 0013 §2 and §7 and 0030 §7; extends 0006 §8, 0014 §4, 0015 §2, 0024 §5 and 0030 §1, §2 and §5)

*Current text: [00](../architecture/00-overview.md) §2.1, §5; [01](../architecture/01-log-and-records.md) §1.3, §7; [03](../architecture/03-storage-caches-and-search.md) §2.1, §4.6, §4.13, §6.2, §12.3; [05](../architecture/05-providers-and-ingest.md) §3.6; [07](../architecture/07-actors-and-accounts.md) §6.2, §6.3; [09](../architecture/09-security-and-moderation.md) §7.1, §7.2, §7.5; [11](../architecture/11-rendering-templates-and-modules.md) §4.1; [22](../architecture/22-crates-and-stack.md) §4.3.*

### 2. Tier 2: composition is a pure function (amends 0013 §5 and §7, 0014 §3 and 0071 §7 and §12; extends 0004 §4 and 0014 §4)

*Current text: [00](../architecture/00-overview.md) §2.1, §5; [03](../architecture/03-storage-caches-and-search.md) §4.2, §5, §6.1, §6.2, §9.3, §12.1; [13](../architecture/13-mirrored-pages.md) §6.6; [18](../architecture/18-api.md) §2.5.*

### 3. Tier 3: consumers of composition (amends 0013 §7, 0014 §7, 0031 §2, 0032 §2, 0042 §10, 0043 §10, 0047 §4.2 and §4.3, 0056 §14, 0060 §5 and §10, 0061 §6 and 0064 §5; extends 0014 §5, 0060 §4 and 0061 §11)

*Current text: [00](../architecture/00-overview.md) §2.1, §2.2, §5; [02](../architecture/02-graphs-rdf-and-query.md) §6.2; [03](../architecture/03-storage-caches-and-search.md) §4.4, §4.6, §4.10, §4.11, §4.14, §4.15, §5, §6.1, §6.2, §11.3; [06](../architecture/06-statements-and-properties.md) §2.2; [08](../architecture/08-tenants-and-instances.md) §2.5; [09](../architecture/09-security-and-moderation.md) §4.2, §4.4; [11](../architecture/11-rendering-templates-and-modules.md) §4.4, §7.9; [15](../architecture/15-structured-pages.md) §1.3, §1.4, §3.5, §6.4; [21](../architecture/21-special-pages.md) §2.2, §2.3; [23](../architecture/23-configuration-and-registry.md) §3.2.*

### 4. Graph state and revision state (extends 0002 §7, 0008 §4, 0012 §2.1 and §4, 0013 §5 and 0015 §2; amends 0012 §7)

*Current text: [00](../architecture/00-overview.md) §5; [01](../architecture/01-log-and-records.md) §2.5; [03](../architecture/03-storage-caches-and-search.md) §4.2, §5; [05](../architecture/05-providers-and-ingest.md) §2.5; [10](../architecture/10-pages-and-content-models.md) §3.2; [18](../architecture/18-api.md) §1.3, §2.3, §3.2, §5.1, §5.2.*

### 5. Bulk append into a live partition, and catch-up (amends 0013 §2 and §9; extends 0002 §8 and 0070 §7)

*Current text: [03](../architecture/03-storage-caches-and-search.md) §2.1, §6.2; [05](../architecture/05-providers-and-ingest.md) §3.10.*

### 6. Projections: classes, replay and rebuild (amends 0008 §10, 0013 §7, 0023 §6, 0038 §3, 0039 §9, 0042 §9 and §10, 0047 §4.3, 0055 §6, 0060 §5, 0061 §6, 0064 §5 and 0067 §5; extends 0006 §3, 0014 §4 and §10 and 0039 §20)

*Current text: [01](../architecture/01-log-and-records.md) §2.4; [03](../architecture/03-storage-caches-and-search.md) §4.5, §4.6, §4.7, §4.10, §5, §6.1, §9.4, §12.1; [09](../architecture/09-security-and-moderation.md) §6.4; [10](../architecture/10-pages-and-content-models.md) §5.2, §5.3, §5.5; [11](../architecture/11-rendering-templates-and-modules.md) §4.1, §4.3; [12](../architecture/12-files-and-media.md) §5.3; [14](../architecture/14-discussions.md) §5.4; [15](../architecture/15-structured-pages.md) §1.4, §3.5, §3.6, §6.4; [21](../architecture/21-special-pages.md) §2.3.*

### 7. Stream mechanics (amends 0020 §4 and 0032 §2, §3 and §5; extends 0012 §2.3, 0020 §1, 0022 §2, 0032 §6 and 0059 §3)

*Current text: [02](../architecture/02-graphs-rdf-and-query.md) §6.2, §6.3, §6.4, §7.3; [03](../architecture/03-storage-caches-and-search.md) §4.6, §4.11, §5; [16](../architecture/16-logs-feeds-and-notifications.md) §4.4; [17](../architecture/17-federation-and-publication.md) §1.2.*

### 8. Crates (extends 0005 §2)

*Current text: [22](../architecture/22-crates-and-stack.md) §2.1, §3.1.*

## Alternatives considered

- **Keep composition in the transaction and raise the budget.** The budget bounds latency, not throughput; the lock would still be held through composition; and every later consumer would attach to the same point again.
- **Compose inline for the written entity only, before commit.** Read-your-writes without the fan-out, but the lock is still held through one composition, and the L1 write before commit stays a correctness bug on rollback.
- **A per-tenant commit sequence for replay order.** Exact; it needs a sequence taken at commit, which Postgres does not give, or a sequencer in front of every append. `appended_at` per transaction with partition and offset as tie-breaks is deterministic and causal for the cases that matter.
- **Serve rows below the oldest in-flight transaction as the stream cursor.** The outbox pattern; works with concurrent writers and needs a `txid` column, but with the delta already a single consumer, a single sequencer is simpler and also lets the stream be served from a replica.

## Consequences

- **An interactive write holds the partition lock for the append alone.** The ceiling becomes the append rate; MediaWiki-shaped bot batches no longer wait behind projections.
- **A cold read may compose.** Immediately after a sync, or after a write to another member of the same cluster, a read can pay one entity's composition rather than finding a row; the worker racing ahead makes this rare.
- **Markers appear within tier-3 lag, not on reload.** Constraint markers, scope membership and report entries follow composition by milliseconds for one entity and honestly for a sync; [0031](0031-property-constraints.md) §3's "on reload" is withdrawn.
- **Bootstrap and bulk modes are simply "tier 1 in blocks, tier 2 set-based, tier 3 off"**, which is what `adoption-results-and-wikidata-projection.md` asked for in other words.
- **Every projection must be classified** when it is written, and a view-derived one must name the tables it reads.
- **Milestone 1's code moves composition out of the transaction** at stage 3; nothing in the log changes, since `graph_state` and `entity_revision` are projections.

## Open questions

- **Q1. Compose-on-miss under load.** Whether a read that finds a stale row should compose synchronously, serve the stale row with a header and enqueue, or do either by a threshold on how far behind the row is.
- **Q2. `entity_revision` retention.** Whether revision states of erased or very old revisions are compacted into periodic snapshots once packed storage ([0058](0058-packed-record-storage.md)) exists.

## References

- [docs/audits/architecture-review-2026-10-09.md](../audits/architecture-review-2026-10-09.md): findings F-01-2, F-01-5 to F-01-9, F-02-2, F-02-3, F-02-5, F-02-8, F-02-9, F-04-2, F-06-1, F-07-3, F-07-7 to F-07-10, F-10-2 to F-10-5, F-13-4, F-13-5, F-13-7, F-13-8, F-16-3, F-16-4, F-19-2; decisions G8–G15
- `adoption-results-and-wikidata-projection.md` (project notes, 2026-10-06): the measured per-entity path and the four things a Wikidata-in-a-night load needs
- MediaWiki's `text` table and parser cache: the precedents for `view.entity_revision` and compose-on-miss

## Amendment log

### A1. The fold as the stepping stone to `view.entity_revision`

- **Date:** 2026-10-16
- **Source:** Direct: James, review of the activity-feeds pull requests, 2026-10-15
- **Change:** extends §4
- **Summary:** `oldid=`, `prop=revisions` with content, `GET /entity/{id}/changes/{partition}/{offset}` and `GET /entity/{id}/compare` are served before the tier-1 state of §4 is written. Until `view.entity_revision` exists, they read a past local state by folding the subject's local change-set records up to the revision (`triplespace_projections::revisions`): the fold `read::current` already performs for the latest state, bounded by the subject's own local record count, which on a mirror-dominated instance is small. The readers hold the signatures §4 gives them — a revision in, a `LocalState` out — so that the table, when it lands with the rest of the tier-1 state, replaces their backing and changes nothing they serve. §4's rule stands as the design: a past state is one row, never a replay; this entry records the stepping stone and when it ends.

### A2. `view.graph_state` and `view.entity_revision` land; the fold becomes the fallback

- **Date:** 2026-10-16
- **Source:** Direct: James, review of the activity-feeds pull requests, 2026-10-15
- **Change:** amends §4
- **Summary:** Migration `0010_revision_state` creates both tables and the `revision_state` projection (step 1, `Step::Registry`) writes them in the appending transaction for the `local` partition: the key's `graph_state` row is read, the record's operation applied, the row written back with `version` bumped and the record's offset as the graph's latest, and the state after the revision inserted into `entity_revision` under the record's revision ID. `entity_revision` carries `entity_id`, `partition` and `"offset"` beyond §4's `(tenant, revid, state)`: the record is the row's natural second key (a diff page resolves a revision through its `{partition, offset}`, 0012 A74), and the state before a revision is the row at the previous offset the stored state's `offsets` list names, so a partially filled table never pairs a revision with a stale "before". The stored form is `LocalState`'s storage JSON — the local assertions, corrections, retention, redirect, conversion and the offsets folded — as bytes, uncompressed for now; it is a serving table's cell, re-derived by a rebuild, and nothing hashes it. `read::current` reads the `graph_state` row and the one record at its offset where the state is one whole record, else folds. A1's fold ends as the primary path and stays as the fallback: a database migrated to the tables keeps answering for revisions appended before the migration, and a key with no `graph_state` row is seeded from its earlier records on its next write rather than started at that write, so a rebuild is an optimization, not a prerequisite. The `pages` partition joins when the pages stack writes to it; `derived/*` and `source/*` join with their writers; compression of `state` is open until the rows are measured.

Replaced text: §4 of this ADR.

### A3. Expansion has no setting

- **Date:** 2026-10-20
- **Source:** 0042 A19
- **Change:** amends §3, §6
- **Summary:** `wikitext.expansion` is withdrawn, so entity usage is idle while no page uses an entity rather than while no tenant has expansion on, and the one-writer-per-row-class rule loses its clause about turning expansion off. The row classes and their writers are unchanged.

Replaced text: §3 of this ADR; §6 of this ADR.

### A4. One generic worker over the work queue

- **Date:** 2026-10-29
- **Source:** Direct: James, design discussion of 2026-10-29
- **Change:** extends §3, §6
- **Summary:** The review of what runs synchronously found that no projection emitted fan-out, that nothing in a running instance consumed `ops.projection_work`, and that the first tier-3 consumer built (reports, 0047 §4.3) had a worker of its own that removed items before applying them and ran rebuilds inside a reader's request. James asked for a reusable worker as the first step of taking inessential work off the write path. §6 now states it: one queue and one generic worker for every projection's fan-out and every tier-3 consumer; a tenant's work for a consumer leased and applied by one worker at a time, in order; items removed in the unit of work that applied them; failed attempts recorded and bounded, the failed items reported rather than retried forever; several workers as tasks of the serving process, or a process of their own; reads that show lag and never do the work; lag reported per consumer and tenant in `GET /version`. The report consumer is the first on it; the projections' fan-out is on it the day one of them emits any. Open: a bulk mode that turns consumers off (§5) and the division of the synchronous steps themselves, which this worker is the prerequisite for.

### A5. Current text relocated to the architecture chapters

- **Date:** 2026-10-30
- **Source:** 0050 §14
- **Change:** relocates §1–§8

### A6. Bulk append's blocks are bootstrap's blocks, not an `ops.bootstrap_block` table

- **Date:** 2026-11-08
- **Source:** Direct: James, review of bootstrap mode's concurrent blocks, 2026-11-08
- **Change:** corrects §5
- **Summary:** §5 pointed at `ops.bootstrap_block` as the shape of a bulk-append block. That table was 0013 §9's coordinator hand-out of offset blocks; it was never built, and 0013 A82 replaced it with a coordinator that assigns each block its offsets in memory and commits blocks in order. A bulk-append block is the same unit, a run of records written together, so §5 now names bootstrap's blocks (05 §3.8) instead of the table. Nothing in bulk append changes, and bulk append itself is still unbuilt.

Replaced text: 03 §6.2; 05 §3.10.

### A7. The runner is background tasks of the server

- **Date:** 2026-11-08
- **Source:** 0104 §4
- **Change:** extends §5
- **Summary:** The worker §5 names is built as background tasks of `triplespace-server`, one per partition a job writes, claiming `ops.job_queue` under the database's row lock, running the job as the command line would, a block at a time, and writing its finish or fail record; a job whose process died is found by the next claim and marked interrupted, and queued again when resumable. Chapter text: 16 §2.2.

### A8. The worker's commands, and the first fan-out on the queue

- **Date:** 2026-11-23
- **Source:** Direct: James, 2026-11-23 ("Let's now work on finishing up SCA-286, SCA-291, and SCA-292"). How it is built, Claude, while building SCA-292 and the third step of SCA-291, 2026-11-23; unconfirmed
- **Change:** extends §2, §3, §6
- **Summary:** The worker runs as a process of its own and its failed items have commands, and overlay recomposition is the first fan-out a projection emits. The calls made: (1) **`triplespace worker run`** is the standalone worker: the server's loop over the same consumers, built from one list (`triplespace_api_ingest::worker::worker`) so that neither leaves a queue unserved, with `--workers` tasks, `--until-idle` to stop when the queues are empty, and `--idle-ms`. The position-based addressing step and the update stream's housekeeping stay with the server, whatever its `--workers`. (2) **`worker status`** prints the lag `GET /version` reports; **`worker parked`** lists the items that have failed the attempt limit, with their last error; **`worker retry`** sets their attempts to zero, which is all it takes to lease them again, and keeps the last error until the next attempt; **`worker discard`** deletes them, after which the key is computed only when something queues it again or the projection is rebuilt. `retry` and `discard` take `--consumer`, `--tenant` and `--key`, and refuse to act on every parked item without `--all`. They connect with the database URL given, as the other operator commands do, and write no log event. (3) **A shared partition's record composes the shared row and the shared rows of its cluster's members with the record, and emits each overlaying tenant as fan-out**, where the entity projection composed every overlay inline. The fan-out composes the tenant's row and those of the other members of its cluster there. An interactive write to a shared partition still composes overlays inside its budget; a sync, an adoption and a rebuild have no budget, so their overlays are the worker's, and a tenant reads its overlay of a mirrored entity as it was until the worker has run. The identity projection still composes what a link change reaches inline (0004 A28, A29). Not built, and needing decisions before it is: the write in two transactions with the after-commit slot (§1, §2), page links on the worker, bulk append with consumers off (§5), and `Step::is_synchronous` as the three tiers. Chapter text: 03 §6.1.

Replaced text: none; 03 §6.1 gains the sentences above.

### A9. The write in two transactions, as built

- **Date:** 2026-11-23
- **Source:** Direct: James, 2026-11-23 ("Split the write"), for SCA-291's second step. How it is built, Claude, while building it, 2026-11-23; unconfirmed
- **Change:** extends §1, §2
- **Summary:** An interactive write through the server is two transactions: the appending one applies the in-lock projections, and the store composes the rest when it commits, before it answers. The calls made: (1) **Which projections are in the lock** is a property of the projection (`Projection::in_lock`), by default its step: steps 1 and 2 are (registry, surrogates, actors, groups, memberships, blocks, ACLs, graph and revision state; entity cursors, keyed maps, jobs, pages, threads, moderation), and steps 3 to 5 are composed (identity, entity, activity, the fetch queue). This is not yet §1's list: the activity row is composed where §1 has it in tier 1, because the activity projection has not been checked against reading composed rows, and the page projection, link extraction included, is in the lock where §2 has the page's rows after commit. (2) **The store composes at commit.** A store given a pipeline (`PgIngest::compose_after_commit`, which the server gives its three stores) notes each partition a deferring write appended to, and its `commit` composes them after the database commit and before returning. No handler changed: each reads what it wrote once its commit returns. Inside the appending transaction the composed rows are those of before the write. (3) **One unit of work composes a partition at a time**, under a transaction-scoped advisory lock keyed by the partition, from the composed projections' positions to the head, 200 records a unit: so two writers' compositions never interleave, and a record whose writer has not composed it yet is composed by whoever takes the lock first. (4) **A write that composes inline takes the same lock** and composes what is behind before its own records (`Pipeline::apply_inline`, `apply_inline_many`), so that a job or a `triplespace` command running beside the server never moves the composed projections past a record. A bootstrap load's parallel block writers do not take it (`apply_loaded_many`): the partition is empty and theirs. A catch-up takes it too. (5) **A composition that fails does not fail the write**: the record is committed; the error goes to standard error, and the next write to the partition or the server's sweep (`App::compose_behind`, every second, one query when nothing is behind) composes it. (6) Fan-out from composition is applied within the default budget and queued past it. (7) Only the server composes after commit; the CLI's stores compose inline. **Measured** (`lock_time_of_an_edit_inline_and_split`, release build, a local item of 300 statements, 200 edits, a scratch Postgres 18 with `fsync` off on an Apple-silicon Mac): the appending transaction's median fell from 9.75 ms to 2.42 ms, and composition after commit took 8.05 ms, so the request as a whole is about 0.7 ms slower. Not built: the page's links and the activity row where §1 and §2 put them, composition on a read's miss, `composed_from`, bulk append (§5), and `Step::is_synchronous` as three tiers. Chapter text: 03 §6.2.

Replaced text: none; 03 §6.2 gains a paragraph.

### A10. Composition queues the entities a projection reaches

- **Date:** 2026-12-02
- **Source:** 0116 §5
- **Change:** extends §2
- **Summary:** Composing an entity writes the statements its own graphs project and queues, as coalesced tier-2 work, the targets of those projected onto other entities and the entities that reach it through a transitive property; the cases in which one entity's change recomposes another, bounded by declared properties in a tenant's own graphs and by `entities.closure_depth`. Chapter text: 03 §6.2; 06 §7.5, §7.8.

### A11. A composition that fails stops its partition, and is reported

- **Date:** 2026-12-08
- **Source:** Direct: James, 2026-12-08, for SCA-685: a record a projection cannot apply holds up the rest of its partition, in log order, and is reported rather than skipped ("Hold, report it"); the write's answer does not report it in this change. How it is built, Claude, while building SCA-685, 2026-12-08; confirmed by James, 2026-12-08
- **Change:** extends A9
- **Summary:** A9 (5) left a failed composition to standard error and the sweep, which printed it every second and composed nothing past it, unseen: on SCA-286's real-dump run a tenant's local partition stood still for hours behind one record (SCA-684's page-ID collision) while every read of the edit looked right. The decision: **composition holds at the record** and is never skipped, so the views stay what a rebuild of the log makes of them, and the failure is reported; the cure is to fix the cause. The calls made: (1) **`ops.composition_failure`**, one row per partition: the projection, the record's offset, the latest error, the attempts that failed on the record, the first failure's time and the next attempt's. A failure is the same while its projection and offset are, not its error text, since a projection that pipelines its statements reports the refusal on one attempt and the aborted transaction on the next. Only a projection's failure on a record is noted; the store's other errors name no record and are printed as before. The table's backup class is *left*. (2) **Printed once**, when a failure is first met on its record, by the store, whichever path composed. (3) **The sweep backs off and goes on**: it skips a stopped partition until its next attempt, which is 1 s after the first failure and doubles to at most 300 s; a partition that fails again no longer stops the sweep's pass over the others (A9's sweep returned at the first error), which takes the partitions in order; and it deletes the rows of partitions whose composition has passed their record. A write to the stopped partition still tries it after its commit, and still succeeds; a write that composes inline (a job, a `triplespace` command) fails while the partition is stopped, as it did, and a rebuild stops at the same record and names it. (4) **Reported**: `GET /version` lists the stopped partitions as `stalled` (tenant, partition name, projection, offset, records behind, attempts, seconds since the first), for the tenants whose `queues` it lists, and adds the error for a holder of `ts-config` alone, since an error can quote what a tenant holds; `triplespace worker status` prints them with the error. Not built: a warning in the write's answer (a follow-up), a command to retry a stopped partition at once (fixing the cause and waiting at most the backoff does it), and a metric or alert beyond `GET /version`. Chapter text: 03 §6.2, §6.1, §5.

Replaced text: 03 §6.2 ("A composition that fails is reported and left to the sweep; the record is committed either way."); 03 §6.1 ("An operator reads the queues with `triplespace worker status`,").

### A12. Tier 1's ACL step is one function, and the append needs it

- **Date:** 2026-12-08
- **Source:** 0118 §5
- **Change:** extends §1
- **Summary:** The ACL step of tier 1 is the one `authorize` of 09 §9.4, run on the appending transaction's connection, and an append under a principal to a key it did not admit is refused. §1 already placed the step inside the transaction; as built it ran in each handler, on a pooled connection, before the transaction opened. No lock orders ACL writes against content writes: a write that began before a restriction committed may land (James, 2026-12-08). Chapter text: 03 §6.2; 09 §9.4.

Replaced text: none.
