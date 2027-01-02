# 0119. The shared cache in Valkey

- **Status:** Accepted with proposed amendment (A19)
- **Date:** 2026-12-13
- **Updated:** 2027-01-02 (A19)
- **Author:** James Hare / Claude Opus
- **Uses:** [0014](0014-caches-and-search.md), [0033](0033-backend-stack.md), [0056](0056-security-model.md), [0057](0057-web-tier.md)

## Context

[0014](0014-caches-and-search.md) set out the cache layers: L0 in each process, L1 in Valkey, L2 in HTTP. It said what L1 holds and how its keys are versioned, and [0033](0033-backend-stack.md) §5 chose its client, `redis` with the tokio connection manager. Later ADRs added keys to it. None of them said how the server reaches a Valkey, what happens when one is configured and stops answering, or how an erasure's prefix deletion is driven.

By 2026-12-13 no L1 had been built. The server ran on the fallbacks an instance without Valkey uses: sessions in `private.session` (0014 A14), spent challenges and the OAuth flows' handles and codes in their `private` tables, and rate-limit counters in each process. L0 lived in `triplespace-api-action`. Erasure, hiding and visibility changes bumped generations and queued cache tags in `ops.purge` for the purge hook (0056 A30, A32), but nothing deleted L1 keys, because there were none. `triplespace-web` could already keep its response cache in a Valkey (0057 §5, A16). The planned crate `triplespace-cache` did not exist.

0014 Q10 was open. 03 §9.3 draws `resolved_version` from one instance-wide sequence, but the code kept a counter on each row of `view.entity`. That counter starts again when an entity goes and comes back, and it cannot version a label batch. L1 keys carry the version, so the question had to be settled before L1 could be built.

Two parts of the design pulled against [22](../architecture/22-crates-and-stack.md) §6 rule 1, "one binary, one required service". Sessions moved into Valkey once one was configured, so adding or removing Valkey moved state. And nothing said whether an unreachable Valkey stops logins.

### Direction

James's direction, starting the work, 2026-12-13:

- **"Start on the L1 ADR"**

His choices among the options put to him the same day:

- **Where sessions live once Valkey is configured: "Always Postgres."** One store whether or not Valkey is configured. This amends 0014 A14 and the chapters that follow it.
- **What happens when a configured Valkey does not answer: "Degrade, never fail."**
  - Cache reads miss and cache writes are skipped.
  - Counters fall back to counting in process, and short-lived state falls back to its Postgres tables.
  - Deletions wait. Requests keep working, and the outage is reported.
- **What the first build covers: "Everything in 12.1."** The foundation, and with it every key of 03 §12.1 rather than a first slice.
- **0014 Q10: "One sequence."** Build what 03 §9.3 already says.

His answers to the draft, reviewing it the same day:

- **"I confirm your choices"**, to the seven calls the draft made: the settings `cache.valkey_url`, `cache.valkey_password_file`, `cache.valkey_ca_file` and `cache.valkey_timeout`; one endpoint and no cluster mode; L1's deletions as a consumer of the purge queue; the key layout; the value format; the reads that fall back to `private` after an outage; and the crate.
- **"An instance's public status can show a Valkey that isn't answering if the site is configured to use one; I am not aware that that API is meant to be an availability tool"**, to Q1 (A1).

## Decision

### 1. Connecting to Valkey (extends 0033 §12; uses 0033 §5 and 0056 §10)

*Current text: [03](../architecture/03-storage-caches-and-search.md) §9.2; [23](../architecture/23-configuration-and-registry.md) §3.6.*

### 2. When Valkey is absent or does not answer (extends 0014 §1)

*Current text: [03](../architecture/03-storage-caches-and-search.md) §9.1, §9.8.*

### 3. Sessions stay in Postgres (amends 0014 §2 and §4; amends 0025 §8; amends 0089 §9)

*Current text: [03](../architecture/03-storage-caches-and-search.md) §9.2, §9.4, §12.1, §12.3; [07](../architecture/07-actors-and-accounts.md) §2.4.*

### 4. Deleting keys is driven by the purge queue (amends 0014 §5)

*Current text: [03](../architecture/03-storage-caches-and-search.md) §9.6.*

### 5. One version sequence (settles 0014 Q10)

*Current text: [03](../architecture/03-storage-caches-and-search.md) §9.3.*

### 6. Key layout and values (extends 0014 §4)

*Current text: [03](../architecture/03-storage-caches-and-search.md) §9.4, §12.1.*

### 7. Crates (extends 0005 §2)

*Current text: [22](../architecture/22-crates-and-stack.md) §2.1.*

## Alternatives considered

- **Sessions in Valkey when it is configured, as 0014 A14 had it.** This saves a Postgres read per request, but it costs the following:
  - A flush, a replacement or an outage logs everyone out.
  - Adding or removing Valkey means migrating the sessions.
  - Revocation has two stores to reach.
- **Refusing requests that need a counter, a challenge mark or a code while Valkey is down.** This is stricter, but an outage of an optional service would stop logins and sign-ups. Counting in process loosens a limit by the number of processes, and only for the outage.
- **Refusing to start without a Valkey that answers,** as the web tier does (0057 A16). This catches a mistyped address at once. But a running server has to handle an outage anyway, and a restart during one would then fail. Configuration that cannot be right still stops the start (§1).
- **Deleting keys inline, in the projection that erases.** This was 0014 §5's step 2 as written. A projection would then wait on Valkey inside its work, and a deletion missed during an outage would be lost. Driving it from the purge queue costs a short delay and loses nothing.
- **Cluster mode.** A cluster spreads keys over slots by hash. A prefix deletion would then scan every node, and an entity's keys would scatter, unless every key carried a hash tag that put all of a tenant's keys on one node. One primary, with replicas for failover, holds what an instance needs.
- **Keeping the counter on each row and versioning label batches another way.** Every key that carries a version would still need the row's last transaction to tell a restarted counter apart, as the `ETag` does (0014 A40).

## Consequences

- **The first build is the whole of 03 §12.1.** It covers:
  - the crate, the connection, the fallbacks, the purge-queue consumer, the sequence and the key layout;
  - every key whose value the server computes.
  - A key whose feature is not built yet (page repositories' `fp:`, upstream fetches' `up:`, foreign files' `rf:`, scopes' and sprints' listings, data modules' `ld:`) arrives with that feature, through the same layer.
- **`sc:` is no longer two things.** 03 §12.1 had `sc:{central session}` for sessions and `sc:{page id}:…` for scopes. With sessions in Postgres, `sc:` is the scope's alone.
- **Versions jump.** `resolved_version` grows by any amount, not by one. Any reader that counted on consecutive values compares instead.
- **A Valkey outage loosens limits.** For its duration, a rate limit holds per process rather than across the pool. A challenge spent in Valkey just before the outage could be spent once more during it, within its ten minutes.
- **Nothing in Valkey needs persistence.** Sessions and every other durable thing are in Postgres. A flushed Valkey costs what an outage costs.
- **CI needs a Valkey.** The tests of L1 run against a Valkey service, and the existing suite keeps running without one, so both paths are tested.

## Open questions

- **Q1. A configured Valkey's health in `siprop=triplespace`.** *Settled by A1.*

## References

- [03](../architecture/03-storage-caches-and-search.md) §9, §12
- [07](../architecture/07-actors-and-accounts.md) §2.4
- [20](../architecture/20-web-tier.md) §5.3
- [23](../architecture/23-configuration-and-registry.md) §3.6

## Amendment log

### A1. The public status says whether a configured Valkey answers

- **Date:** 2026-12-13
- **Source:** Direct: James, 2026-12-13, settling Q1
- **Change:** extends §2
- **Summary:** Where a Valkey is configured, `siprop=triplespace` reports `cache: {backend: "valkey", answering}`, `answering` being what the serving process last saw of it; without one, `cache: {backend: "none"}`. It is not an availability tool: the answer sends nothing to Valkey and only says how the response was served. Chapter text: 03 §9.8.

### A2. A composition draws one version, however many records it folds

- **Date:** 2026-12-13
- **Source:** Direct: Claude, while building the version sequence, 2026-12-13; unconfirmed
- **Change:** extends §5
- **Summary:** A block of records that composes a key once draws one value from `view.resolved_version_seq`, not one per record, which retires 0013 A93's rule that a block moves `resolved_version` by the number of records it folds: a version only needs to be new. The `ETag` still hashes the transaction that last wrote the row (0014 A40), no longer because the counter starts again. Existing rows keep their values, and the sequence starts past the largest. Chapter text: 03 §7, §9.3.

### A3. How the counters and spent challenges fall back, and how they are keyed

- **Date:** 2026-12-13
- **Source:** Direct: Claude, while building the shared counters, 2026-12-13; unconfirmed
- **Change:** extends §2
- **Summary:** While a configured Valkey does not answer, the `createaccount` and `badlogin` counters fall back to `private.rate_event`, as on an instance without Valkey (07 §6.3), not to per-process counts, so an outage resets none of the counters that guard account creation and logins; the `rl:` counters fall back to per-process counts as §2 says. Counts made in `private` during an outage are not added to Valkey's once it answers. A challenge Valkey has not seen is looked for in `private.challenge_spent` before it is accepted. Each Valkey counter's window starts at its first act and is its TTL, where `private.rate_event` counts a sliding window. `read` and `createaccount` keys carry the tenant (`rl:read:{tenant}:{key}`), and `ch:{tenant}:badu:` is keyed by the account's lower-cased name, since the account named may not exist. An authenticated caller's reads reach Valkey once the process has counted a quarter of the limit. Chapter text: 03 §9.8, §12.3.

### A4. How an external-login flow is kept in Valkey

- **Date:** 2026-12-13
- **Source:** Direct: Claude, while building the external-login flows in Valkey, 2026-12-13; unconfirmed
- **Change:** extends §2
- **Summary:** A flow is the JSON of its `private.oauth_flow` row under `oauthc:{state hash}`, the ten minutes as its TTL. It is read from Valkey and, on a miss or while Valkey does not answer, from `private`, and an outcome or a pending identity is written where the flow is kept, over the Valkey key with its TTL kept. A session's pending identity is found in Valkey through `oauthc:pending:{tenant}:{session}`, whose value is the flow's state hash; keeping a new one drops the flow the key named before, as `private` drops the session's other pending flows. Finishing a flow deletes it from both; one Valkey could not delete lasts until its TTL with its outcome set, so its callback is refused. Chapter text: 03 §4.16.

### A5. The entity key, its epoch, and L1's place in the purge queue

- **Date:** 2026-12-13
- **Source:** Direct: Claude, while building the `e:` key and L1's purge consumer, 2026-12-13; confirmed by James, 2026-12-13
- **Change:** extends §4, §6
- **Summary:** `e:` keeps the entity's composition rather than its served JSON: the resolved entity in source form with its derived terms, its page fields, its cluster's canonical member and how it is held. Who may read it, the rewrite to the consumer's preferred form and the filtering by `props` and `languages` run on every read, so one entry serves every reader and is keyed as the public form, `-{visibility epoch}`. Its key always carries the tenant, and its `{gen}` and `{ver}` name the tenant's row and the shared view's (`{tenant}.{shared}`, either empty where there is no row), since what is served is composed from both and a tenant's composition can differ from the shared view's; a mirrored entity is therefore kept once per tenant that reads it, not once for all (03 §9.4's sharing waits on knowing which reads are tenant-independent). It is written on a miss by the read that composed it, not by the composer, which does not reach L1. The cache epoch starts from the clock, in microseconds since 1970 when the database is made, since a database made afresh beside a Valkey that kept running draws its versions from 1 again and would otherwise meet the old keys (migration 0069). L1's position in the purge queue is the row `valkey:l1` of `ops.purge_hook`, starting at the queue's end; a `blob:` tag deletes nothing yet, since no `fi:` key is written. Single flight and the lock key between servers (03 §9.4) are not built. Chapter text: 03 §9.4, §9.6, §12.1.

### A6. Single flight and the lock key

- **Date:** 2026-12-13
- **Source:** Direct: Claude, while building single flight and the lock key for `e:`, 2026-12-13; confirmed by James, 2026-12-14
- **Change:** extends §6
- **Summary:** Single flight is per process and per key: the first request to miss computes, the rest wait for its answer, and the key is forgotten once answered, so a later request looks in L1 again. A computation that fails, or whose request is cancelled, is not handed on: the next waiter computes. The lock key between servers is `lock:{key}`, a key of 03 §12.3 without the epoch or tenant prefix, so no purge pattern finds it; its value is a token of its holder, and it is released by a compare-and-delete, so a holder whose lock lapsed does not release another's. It lasts five seconds. The holder looks for the entry once more after taking it, then composes and writes it; a server that finds it held looks for the entry at intervals doubling from 10 to 250 milliseconds while the lock lasts, then composes itself. It is taken on every `e:` miss rather than only a large entity's, since the size is not known before composing and one round trip is small beside a composition. Single flight applies where L1 is configured, whether or not it answers; with no Valkey configured a read composes as before, with neither. Chapter text: 03 §9.4, §12.3.

### A7. The fallbacks of features not yet built go with those features

- **Date:** 2026-12-14
- **Source:** Direct: James, 2026-12-14, choosing how to close §2 once everything L1 itself owns was built
- **Change:** amends §2
- **Summary:** §2's fallbacks are built for everything that exists: reads miss and writes drop, single flight holds and the lock is skipped, the `rl:`, `createaccount` and `badlogin` counters and spent challenges and external-login flows fall back, deletions wait, calls fail at once while Valkey is marked down, and the outage is logged and reported in `siprop=triplespace`. Four lines name features not built: the OAuth server's request handles and authorization and device codes, the auth host's requests and login codes, the edit-filter throttles, and `instance check`'s report of a Valkey that does not answer. Each is now part of its own feature's text and is built with it, as 0025 §8, 0089 §5, 0030 §11 and 0056 §10 hold it, rather than holding §2 open. Chapter text: 03 §4.13, §4.16; 20 §5.3.

Replaced text: §2 of this ADR, as 03 §4.13, §4.16 and 20 §5.3 stood.

### A8. Shared entity entries, and the `t:` and `prov:` keys

- **Date:** 2026-12-14
- **Source:** Direct: Claude, while building the shared `e:` key and the `t:` and `prov:` keys, 2026-12-14; unconfirmed
- **Change:** extends §6
- **Summary:** A tenant with no row of its own for an entity reads the shared row (03 §7), so its `e:` entry is kept once for every such tenant under the shared key, `c{epoch}::e:{id}:{gen}:-:{ver}`, of the shared row alone; it is composed under the shared view, with tenant `''`, never under the tenant that missed first, since that tenant's clusters can change how the statements of graphs are fused even where it has no row. A read with Valkey is therefore served the shared view's composition where one without is served the tenant's; the two differ only there. `t:` is a shared key of the shared row's generation and version, holding the label and description in one language, either absent; on a miss the entity comes through its `e:` entry, and every language the read asked of it is written at once; one request's entries are read in one round trip. `prov:` is always the tenant's key, since what minted the entity, what is projected onto it and the tenant's providers are the tenant's, and carries a last segment hashing each graph's sync time, upstream version and job and the frontier of the tenant's table of names, which change with no new version. Every family goes through the one path of 03 §9.4: a look, single flight, the lock key, and the entry kept for its TTL. The rest of 03 §12.1 is not built: `d:`, `sug:`, `post:`, `th:` and `tp:` depend on the viewer or have no version to key by yet, `p:` waits on the render epoch and the dependencies of 0042 §10, and `css:` and `fi:` on the features they cache. Chapter text: 03 §9.4, §12.1.

### A9. The `d:`, `th:`, `tp:` and `sug:` keys, and what a `{vis}` segment is computed for

- **Date:** 2026-12-14
- **Source:** Direct: Claude, while building the `d:` key and the visibility-set key, 2026-12-14; unconfirmed
- **Change:** extends §6
- **Summary:** `d:` holds the part of a change's answer that is the same for every reader: the body with the revision's comment and actor as stored. Whether the revision's content is hidden, its hidden parts and an author an `actor` ACL hides are worked out on every read, after the entry, so the key is the public form's, as `e:`'s is (A5): `d:{partition}:{offset}:{gen}:-{epoch}`, `{gen}` the tenant's row and the shared view's as `e:`'s, and no version, since a record never changes. An entry about one target with a `{vis}` segment is computed for the target's visibility set *V* by **the set's reader**: a principal holding `read` and reading in `*` and *V*'s groups and no other, the least of *V*'s readers. It is kept only where that reader was refused nothing within the target (a post's text, author or editor, a listing, a thread, an imported post's names); otherwise a reader satisfying *V* could see more than it holds, so the entry holds JSON `null`, which tells each reader to be answered for itself without asking the set's reader again, and a target restricted to nobody is not kept. A group set's segment is `v` and 16 hex digits of the SHA-256 of the sorted names with the epoch. `th:` and `tp:` take the tenant's L0 epoch in place of its visibility epoch, since a listing's talk page and an imported post's author are hidden by ACLs that bump nothing the key names, and the L0 epoch moves on every ACL written on the tenant. `tp:`'s listing version is a digest of every thread attached to the page with its latest record, generation, deletion, home and pin, not the maximum activity ID, since a thread detached would otherwise let the maximum fall back to a version already kept. `sug:` is a list across many targets with no one visibility set, so its `{vis}` is the reader's index: `-{epoch}` where nothing is hidden from the reader, else `h` and a hash of the index, and readers with one index share an entry; `{kinds}` is every kind at the route's limit. `th:` holds the thread without its rendering, which `html=1` adds on every read. `post:` is not built: a post's rendering depends on the pages and entities it links and the templates it expands, which move no key it names, so it waits with `p:` on the render manifest and epoch of 0042 §10. `th:`, `tp:` and `d:` keep for 24 hours, `sug:` for 60 seconds. Chapter text: 03 §9.4, §12.1.

### A10. The `d:` key names the entity it is asked about

- **Date:** 2026-12-16
- **Source:** Direct: Claude, while building the fix of the `d:` key, 2026-12-16; confirmed by James, 2026-12-16
- **Change:** corrects §6
- **Summary:** A record's `d:` key names the entity the change is asked about, after the record and before the generations: `d:{partition}:{offset}:{id}:{gen}:-{epoch}`. An entry found under it is served only as a change of that entity, whatever wrote it. The key A9 gave named the generations of the entity in the URL but not the entity, and most entities share their generations (`0.` for a local entity never hidden), so `/entity/{Q2}/changes/{P}/{O}`, with `(P, O)` a record of Q1, found the entry Q1's read had kept and served Q1's change, publicly and tagged as Q2's, even after Q1 was restricted: what a shared layer serves must pass the check for the target asked about (0118 §1; 0056 §7). Putting the record first keeps the purge of `record:{partition}:{offset}` (03 §9.6 step 2) unchanged. Chapter text: 03 §12.1. Replaced text: 03 §12.1.

### A11. Key segments, and an erasure's suggestion lists

- **Date:** 2026-12-16
- **Source:** Direct: Claude, while fixing the review's smaller cache findings (D7, D8, D9), 2026-12-16; confirmed by James, 2026-12-16, who chose the second purge after the recomposition
- **Change:** extends §4, §6
- **Summary:** An erasure that reaches an entity queues `suggest:{tenant}` beside the entity's tag, and L1's purge consumer maps it to the tenant's `sug:` keys, so that an erased label or alias is not suggested from L1 for the rest of the list's 60 seconds. A suggestion list's key names the reader's index and no entity, generation or epoch that an erasure moves, so nothing made it unreachable (03 §9.1 principle 4 says an erasure purges). The tag goes once per erasure however many entities it reached, and only for an entity, since a page's erasure changes no title a list holds; a list read between the erasure and the entity's recomposition still finds the erased label and can keep it again, so the erasure queues the entity's composition under a key that names the erasure (`!erased:{partition}:{offset}:{id}` in the entity projection's queue), and the composition, once it has rewritten the entity's terms, queues `suggest:{tenant}` once more, as the same erasure's. The alternatives were bumping the tenant's L0 epoch into the `sug:` key, which would cold every list of the tenant on every ACL as well; an index of the entities each list names, a write on every suggestion read; and leaving lists kept in that window for up to 60 seconds. Two rules of the key layout are also made explicit: a segment of free text is written with `%` and `:` percent-encoded, so that it stays one segment wherever it stands, and a hashed segment is SHA-256's, as `{vis}`'s already was, so that `prov:`'s last segment no longer depends on `DefaultHasher`, whose algorithm Rust may change between releases. Chapter text: 03 §9.6, §12.1.

### A12. L1 keys are built by type

- **Date:** 2026-12-20
- **Source:** 0127 §3
- **Change:** extends §6
- **Summary:** Each key family has a builder that takes typed parts: the subject's own ID type, a percent-encoded `Segment`, a SHA-256 `Hashed`, and the reader's `Vis` and the subject's `Generation`, which only the viewer and the read of versions make; the L1 purge's tag mapping is derived from the same builders. Chapter text: 03 §9.4, §9.12.

Replaced text: none.

### A13. One purge of the suggestion lists is enough

- **Date:** 2026-12-23
- **Source:** Direct: James, design discussion of 2026-12-23 (0126 A4)
- **Change:** amends §6
- **Summary:** An erasure that reaches an entity queues `suggest:{tenant}` once, and the second purge of A11, queued by the entity's composition, is gone. It existed because the composition ran later, in the worker, and a list read in between could keep the erased label again; 0126 A4 has the erasure compose the entity in its own unit of work, so the terms are rewritten before any consumer reads the purge. Nothing queues a composition under `!erased:{partition}:{offset}:{id}` now; the worker still composes the entity of such a key it finds queued. Chapter text: 03 §9.6.

Replaced text: 03 §9.6.

### A14. An entity's tag deletes the diffs of its changes

- **Date:** 2026-12-29
- **Source:** Direct: Claude, while building the completion of 0126, 2026-12-29; unconfirmed
- **Change:** amends §4
- **Summary:** L1's consumer of the purge queue maps `entity:{id}` to the `d:` keys of the entity's changes as well as to its `e:`, `t:` and `prov:` keys, by the pattern `d:*:*:{id}:*`, since a `d:` key names its entity after the record (A10). A record's tag deleted the record's own entries and nothing deleted the others: but the diff of a change holds the state before it as well as the state after, so the entry of the change that follows an erased one holds what the erased one said. The first run of 0126's battery with L1 on found it: after the content of an item's first change set was erased, the diff of the second still held the first label and description in Valkey, under a key the generation had made unreachable, where it would have stayed to its ceiling of 24 hours. An erasure, and a restriction on an entity or on one of its records, already queue the entity's tag, so nothing new is queued. The pattern has two free segments before the ID, so a tag can also delete the entries of an entity of a source whose ID ends in the same number (`lb:Q4` for `Q4`), as `t:`'s pattern can; that only empties a cache. Built in `triplespace-cache` (`key::purge_patterns_of`), with its unit tests, and held by 0126's battery. Chapter text: 03 §9.6 step 2; 03 §12.1.

Replaced text: 03 §9.6; 03 §12.1.

### A15. An erasure that reaches a page queues the suggestion lists' tag too

- **Date:** 2026-12-29
- **Source:** Direct: Claude, while building the completion of 0126, 2026-12-29; unconfirmed
- **Change:** amends §4
- **Summary:** An erasure queues `suggest:{tenant}` when it reaches an entity or a page, once however many it reached, where A11 had it queue the tag for an entity alone. A11 gave as its reason that a page's erasure changes no title a list holds; an erasure of a page whole takes its title, and a suggestion list holds the titles of the pages that begin with what was typed. 0126's battery, run with L1 on, erased a page that a job had imported and found its title still in a kept list, which nothing queued would delete and which a reader would have been answered with for the rest of its 60 seconds. The tag is queued for every erasure that reaches a page, a comment's or a revision's text included, and not only for one that takes a title: the erasure's list of subjects does not say which it was, and the cost is one more pattern in a scan that deletes lists a minute old at most. Built in `triplespace-projections` (`erasure`), and held by the battery's test of a job's records. Chapter text: 03 §9.6 step 2.

Replaced text: 03 §9.6.

### A16. A read restriction reaches the suggestion lists, by the L0 epoch and their tag

- **Date:** 2026-12-29
- **Source:** Direct: Claude, while building the fixes of the 2026-12-29 review of 0126, 2026-12-29; unconfirmed
- **Change:** extends §4; amends §6
- **Summary:** A `read` restriction on a page, an entity, a set, a namespace, a graph or the tenant queues `suggest:{tenant}`, where A11 and A15 had only an erasure queue it. The restriction makes every list kept before it unreachable, and L1 kept the list with the hidden title or terms until its 60 seconds passed. The deletion of one page or entity did not make them unreachable, since it is in no reader's index (A9), so a list's `{vis}` takes the tenant's L0 epoch, as `th:` and `tp:` do, in place of its visibility epoch. Decided in 0126 A52. Chapter text: 03 §9.4; 03 §9.6 step 2.

Replaced text: 03 §9.4.

### A17. An erasure moves the epoch in a suggestion list's key

- **Date:** 2026-12-29
- **Source:** Direct: Claude, while building the fixes of the 2026-12-29 review of 0126, 2026-12-29; unconfirmed
- **Change:** amends §6
- **Summary:** An erasure makes every suggestion list of its tenant unreachable in its own unit of work, since it moves the tenant's L0 epoch (0014 A52), which A16 put in the lists' keys. Until now nothing an erasure moved was in such a key, so a list kept before one still answered with what was erased until L1's consumer had read the `suggest:` tag of A11 and A15 (0126 Q17); the tag is still queued, so that the bytes leave memory. The epoch in the key is the one the reader's index was read under, which the request reads before it looks in L1, so a list computed after an erasure is never kept under a key from before it that is still asked for, and the route sends no query for the epoch. The form of the key and the pattern the tag deletes by are unchanged: `-{epoch}`, or `h` and the hash of the index with the epoch. Lists kept with the visibility epoch when a server is upgraded lapse within their 60 seconds. Decided in 0126 A56. Chapter text: 03 §9.4, §9.6 step 2, §12.1.

Replaced text: 03 §9.6.

### A18. The cache epoch moves to the clock at every rebuild

- **Date:** 2027-01-01
- **Source:** Direct: Claude, while building what a restore leaves wrong in the numbers that others remember, 2027-01-01; unconfirmed
- **Change:** amends §6
- **Summary:** Every rebuild, a restore's among them, moves the cache epoch to the time in microseconds, or to one past the last where the clock is behind that. A5 started it from the clock and a rebuild added one. A backup carries the epoch, so the original, rebuilt after the backup, and the restored instance both came to the same next number, and a Valkey that had served the first could answer the second from its entries. One rule for every rebuild was chosen over one for a restore alone, since a copy of the database can be rebuilt without a restore. The epoch is compared for equality only, so nothing that reads it changes. Chapter text: 03 §9.4.

Replaced text: 03 §9.4.

### A19. A file's page tag deletes its `fi:` keys, and the key names the newest version

- **Date:** 2027-01-02
- **Source:** Direct: James, 2027-01-02, on SCA-712: the page's tag deletes the keys, the key gains a version, and it stays unwritten until a measurement shows it is worth having; that the version is the offset of the newest upload's record is Claude's, while building it, 2027-01-02; confirmed by James, 2027-01-02
- **Change:** amends §4, §6 (A5)
- **Summary:** L1's consumer of the purge queue maps `page:{id}` to a file's `fi:` keys, and `file:` and `blob:` to nothing. A5 left open how a `blob:` tag would find the keys, which name no hash. It need not: hiding or erasing a version queues its page's tag with its own three (0039 A28), and deleting or restricting the page queues the page's alone, so that `file:` would have missed those two. Both tags stay for the proxy. The key loses the tenant, which the layout already writes before every key, and gains `{offset}`, the record of the file's newest version: uploading a version or reverting to one moves no generation, so the key as 0039 §20 had it would have gone on answering with the version before. Nothing writes the key yet, since what it would save has not been measured. Whoever writes it also decides what becomes of the uploaders' names, which a rename or an `actor` restriction changes and neither segment follows; `d:` keeps the actor's key and works out the name on every read. A takedown and an expunge, neither built, have to report each version they reach as a file version, in every tenant, for the page's tag to follow. Built in `triplespace-cache` (`key::purge_patterns_of`), with its unit test. Chapter text: 03 §9.6, §12.1.

Replaced text: 03 §9.6; 03 §12.1.
