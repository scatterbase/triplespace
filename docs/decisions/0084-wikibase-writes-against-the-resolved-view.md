# 0084. Wikibase writes against the resolved view

- **Status:** Proposed
- **Date:** 2026-10-09
- **Updated:** 2027-01-02 (A5)
- **Author:** James Hare / Claude Fable
- **Uses:** [Wikibase data model and ontology contract](../api/wikibase-compat.md), [MediaWiki compatibility contract](../api/mediawiki-compat.md), [0082](0082-source-form-and-the-shared-view.md), [0083](0083-write-path-in-three-tiers.md)

## Context

The milestone that validates the core use case is a Wikidata-scale mirror with local data and other providers, edited through the Action API that Pywikibot, WikibaseIntegrator and WikidataIntegrator use. Milestone 1 built that API for a single-source tenant and the three libraries pass their checks in CI. The review of 2026-10-09 ([docs/audits/architecture-review-2026-10-09.md](../audits/architecture-review-2026-10-09.md), F-16-1) found that nothing yet says what a Wikibase write *means* when the entity the client fetched is the resolved view of several graphs. [0012](0012-api-requirements.md) §4 listed the write modules as additive deltas over the compatibility contract; [0002](0002-source-graphs-and-mass-ingest.md) §8.2 defined the local-graph operations `add`, `remove` and `override`, the last of which changes a rank or a term or suppresses a statement, not a value; [0004](0004-identity-clusters-and-equivalence.md) §9 said API writes resolve through the statement UUID. Between them lay the cases a bot hits on its first run: WikidataIntegrator and Pywikibot's `editEntity` send the whole entity, the full `claims` list as fetched with GUIDs, plus their additions, and Wikibase merges that; a changed value on a GUID a mirror graph owns had no representable outcome; `clear=true`, `wbremoveclaims`, `wbsetaliases` with `remove` and `wbsetsitelink` on mirrored content each needed a sentence.

Revision identity had its own contradictions (F-16-2, F-04-10). [0006](0006-log-integrity-and-erasure.md) §8 checked `baserevid` for a write to a foreign entity "across the source partitions", so on a `full` mirror following Wikidata's stream every local write to an actively edited item was a spurious `editconflict`, on hub items at Wikidata's edit rate, and under weekly dump syncs on every item the sync touched since the bot's read. The compatibility contract the API builds on says Wikibase *patches* around a stale base and fails only when the patch cannot apply. [0015](0015-record-format-and-partition-registry.md) §2 defined `lastrevid` as the newest record in any source partition "chosen by append time", which is neither monotonic nor from one space, while [0013](0013-postgres-storage.md) §5's `local_revid` column said the opposite. And no inbound `maxlag` was defined, so a bot's `maxlag=5` had nothing to throttle on during a bulk load.

James asked how often a tenant's writes would overlap Wikidata's. The answer is that it depends on how the mirror is fed more than on Wikidata's edit rate — rare per edit under a stream, bursty under dump syncs — and that the conflict protects nothing either way: a mirror `put` lives in a different graph from the local assertion and cannot have been what the client was reasoning about. `baserevid` exists to catch the client's stale view of local state.

### Direction

James's direction, from the design review of 2026-10-09:

- **"Value change on a mirror owned GUID should be refused."**
- On the conflict rule: **"how often is a given tenant going to have a totally overlapping write path with Wikidata?"** — and, on the per-graph answer and the three tiers together, **"I think your proposed solution is sound."**

## Decision

### 1. Every write is diffed against the resolved view first (amends 0012 §4; extends 0002 §8.2)

*Current text: [00](../architecture/00-overview.md) §2.6; [18](../architecture/18-api.md) §2.5.*

### 2. What each module becomes (amends 0012 §4; uses 0002 §8.2)

*Current text: [05](../architecture/05-providers-and-ingest.md) §3.2; [12](../architecture/12-files-and-media.md) §8.4; [18](../architecture/18-api.md) §2.3, §2.5.*

### 3. A value change on a mirror-owned statement is refused (amends 0002 §7 and §8.2 and 0003 §8; extends 0012 §4)

*Current text: [05](../architecture/05-providers-and-ingest.md) §2.5, §3.2; [18](../architecture/18-api.md) §2.5; [19](../architecture/19-site-ui.md) §4.7.*

### 4. The response is the recomposed entity (extends 0012 §4; uses 0083 §2)

*Current text: [18](../architecture/18-api.md) §2.5.*

### 5. Revision identity: `lastrevid`, the base check, patching and `maxlag` (amends 0006 §8, 0012 §2.1 and §4, 0013 §5.1 and 0015 §2; extends 0012 §2)

*Current text: [00](../architecture/00-overview.md) §2.6; [01](../architecture/01-log-and-records.md) §2.5, §7; [03](../architecture/03-storage-caches-and-search.md) §4.2; [05](../architecture/05-providers-and-ingest.md) §3.2; [07](../architecture/07-actors-and-accounts.md) §6.3; [18](../architecture/18-api.md) §1.3, §1.5, §2.5; [19](../architecture/19-site-ui.md) §4.7.*

### 6. Crates (extends 0005 §2)

*Current text: [22](../architecture/22-crates-and-stack.md) §2.1.*

## Alternatives considered

- **Merge the submitted `claims` list as `add` operations.** Copies every mirrored statement into the local graph on every bot write: the stale-copy problem [0002](0002-source-graphs-and-mass-ingest.md) §7 and [0004](0004-identity-clusters-and-equivalence.md) §9 exist to prevent.
- **Suppress-and-add on a value change to a mirrored statement.** Works, but changes the GUID the client holds and bends the UUID-is-identity rule; left as a possible later `override{value}`.
- **Keep the cross-partition base check.** Protects nothing (a mirror record is not what a local client reasoned about) and conflicts at the mirror's sync rate.
- **Strict rejection without patching.** Simpler, but a behavioural difference from Wikibase that a client cannot discover, and the libraries do not retry on `editconflict`.

## Consequences

- **The three client libraries are the acceptance test.** `editEntity` with an echoed entity is a no-op; a run that adds statements to actively edited Wikidata items no longer fails on `editconflict`; a value change on a mirrored statement fails with a code the libraries surface.
- **`lastrevid` is monotonic per entity within the local sequence** and only jumps to a ranged value for an entity with no local history, which is what [0013](0013-postgres-storage.md) §5 already assumed.
- **`clear=true` is safe on a fused entity.** It cannot remove mirrored content.
- **A refused value change is a visible seam** between Wikibase and Triplespace; the statement UI turns it into one action, and the API error says what to do.

## Open questions

- **Q1. `override{value}`.** Whether a documented value override on a mirrored statement, keeping the UUID, should exist once the refusal of §3 has been observed in use.
- **Q2. `ignoreconflicts` on `wbmergeitems`** between two local items follows Wikibase; between a local and a mirrored item the merge is a `same-as`, and whether the parameter means anything there is open.

## References

- [MediaWiki compatibility contract](../api/mediawiki-compat.md): `baserevid` and conflict handling, `wikibase-conflict-patched`, `maxlag`
- [docs/audits/architecture-review-2026-10-09.md](../audits/architecture-review-2026-10-09.md): findings F-16-1, F-16-2, F-04-10; decisions G16–G17

## Amendment log

### A1. Current text relocated to the architecture chapters

- **Date:** 2026-10-30
- **Source:** 0050 §14
- **Change:** relocates §1–§6

### A2. The refusal of a value change names its statements and graphs in a `foreign` member, and a revert is not refused

- **Date:** 2026-12-05
- **Source:** Direct: Claude, while building the refusal of a value change on a mirror-owned statement (SCA-407), 2026-12-05; unconfirmed
- **Change:** extends §3
- **Summary:** The `ts-foreign-statement` error carries a `foreign` member: `statement`, the first mirror-owned statement whose value the submission changes; `graphs`, the graphs that assert it; and `statements`, every such statement. §3 said the refusal names the statement's graph and did not say how, and the site's editor and the client libraries need it as data, not as a sentence. The refusal is made by the Action API's write modules before the diff; a revert builds its change set with the same diff and is not refused, so a revert that takes a mirror-owned statement's value back suppresses it and adds the earlier state under a new local GUID, which is what the diff did for every caller before the refusal was built. A change to such a statement's rank alone is now written as `override{rank}`, as §2 says, where the diff had suppressed and re-added it. Text added to 18 §2.5.

### A3. A snak written without a data type is stored with its property's

- **Date:** 2026-12-16
- **Source:** Direct: Claude, while building the indexing of identifiers written without a data type (found with SCA-639), 2026-12-16; confirmed by James, 2026-12-16
- **Change:** extends §1
- **Summary:** Before the diff, every snak of a Wikibase write that names no `datatype` (main snak, qualifier or reference) is given its property's, read from the property's current state; a snak whose property has no state keeps none, and one that names a type keeps it. Wikibase clients leave `datatype` out, since Wikibase derives it from the property, and such snaks were stored untyped, so `view.identifier`, which indexes only `external-id` main snaks, inference and the RDF passed them over: an identifier written through `wbeditentity` or `wbsetclaim` was never found by `GET /identifiers`, a `create-or-add` match key or a resolver. `wbcreateclaim` and `wbsetqualifier` already typed their snak from the property. Filling at write time was chosen over deriving the type when projecting, which would make the identifier index of one entity depend on another's state; adoption already types its snaks this way (05 §7.1), and the page bundle's `datatypes` (0012 A92) stays for snaks stored untyped before. The diff compares Wikibase hashes, which leave the data type out, so an echoed statement stored untyped is not rewritten. No backfill is needed: an XML dump's snaks are typed on the way in (`DumpPropertyTypes` in `scatter-adapter-wikibase` for `triplespace sync`, and adoption's own typing), a JSON dump carries the type on every snak, and untyped snaks could reach only a native tenant through a client that leaves the type out, where no such data that matters is held. A snak stored untyped before this keeps no type until its statement is next written. A property's data type is treated as fixed, as in Wikibase: if one is changed anyway (by a maintenance script, as has happened on Wikibase), the snaks already stored keep their old type until rewritten, as Wikibase's JSON dumps would show; this is a known limitation, not handled. Text added to 18 §2.5.

### A4. What a merge of two items writes

- **Date:** 2027-01-02
- **Source:** Direct: Claude, while building `wbmergeitems` and `wbcreateredirect` (James: "Start on wbcreateredirect and wbmergeitems next"), 2027-01-02; unconfirmed
- **Change:** amends §2
- **Summary:** Two items of one namespace are merged as Wikibase merges them, and two of different namespaces are linked with a `same-as`. The calls made: (1) **Only the tenant's own content moves**, for two items of one mirror too: §2 had that merge as a `redirect` alone, which would leave what the tenant had added on an ID that no longer answers (0004 A30 (4)). (2) **A conflict is judged against the target as shown**, mirrored content included, since that is what its reader would see contradicted. (3) **A moved statement gets a new GUID**, as in Wikibase; one the target has already, by its value and qualifiers, gives the target its references. (4) **The records of both items are one unit of work**, and an edit to either since it was read is an `editconflict`: Wikibase saves the two one after the other. An edit read before a merge and committed after it is refused the same way, which a test of the two at once found missing: it was answered as saved and was on the redirect, unseen. (5) **Across namespaces the merge needs `ts-link` beside `item-merge`**, since it writes a link; `ignoreconflicts` is accepted there and has no effect, which leaves Q2 open; and a link that is held is a warning, not an error, since it is written and can be resolved. (6) **The source's `lastrevid`** is its last record's, the redirect's where there is one; Wikibase gives the revision before it. (7) **An item with a mirror's content of its own may be a source**: a merge within the mirror's namespace hides it on this wiki alone. Chapter text: 18 §2.3, §2.5. Replaced text: 18 §2.5.

### A5. A caller may ask `wbmergeitems` not to link

- **Date:** 2027-01-02
- **Source:** Direct: Claude, while building `Special:MergeItems`, 2027-01-02; unconfirmed
- **Change:** extends §2 (A4)
- **Summary:** `ts-nolink` makes `wbmergeitems` refuse two items of two namespaces with `ts-cross-namespace-merge` and write nothing, for a caller that wants a merge or to ask first. And an answer about two items that were linked says so: `ts-link` is `active`, or `held` where the link has no effect (04 §4.11). `redirected: 0` alone did not tell a link from a merge that `ignoreconflicts` left unfinished, and the held link was told by a warning in words only. Chapter text: 18 §2.5, §2.3 (`action-api.toml`).

Replaced text: none.
