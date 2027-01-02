# 0014. Cache layers and search

- **Status:** Proposed
- **Date:** 2026-09-26
- **Updated:** 2027-01-02 (A55)
- **Author:** James Hare / Claude Fable
- **Uses:** [0000](0000-init.md), [0003](0003-statement-ui.md), [0006](0006-log-integrity-and-erasure.md), [0007](0007-actor-identity.md), [0009](0009-keyed-entity-types-and-domain.md), [0011](0011-logs.md), [0013](0013-postgres-storage.md), [MediaWiki API contract](../api/mediawiki-compat.md)

## Context

[0013](0013-postgres-storage.md) makes Postgres the serving model. Two things stand between it and a site that holds up under Wikidata-scale read load and gives the search the UI asks for.

**Caching.** MediaWiki runs several layers: an in-process cache (APCu) for small hot data; a shared object cache (memcached, through `WANObjectCache`) with explicit purges and tombstones; a parser cache of rendered HTML keyed by revision and parser options; a CDN (Varnish, then ATS) in front of anonymous traffic, purged on every edit; and `ChronologyProtector` so that a user's reads follow their own writes across replicas. Wikibase adds caches for entity revisions and for terms. Most of this machinery exists because MediaWiki's cache keys name mutable things (a page title, an entity ID), so every write has to reach out and invalidate.

Triplespace's constraints differ in three ways:

1. **Everything derives from immutable log positions** ([0000](0000-init.md) §1). A cache key can name a version instead of a thing, and a versioned key never needs purging.
2. **Every response is redacted for its viewer** ([0012](0012-api-requirements.md) §8), and some graphs are private ([0007](0007-actor-identity.md) §8). A shared cache must never hold a form that one viewer may see and another may not.
3. **Erasure must reach every derived copy** ([0006](0006-log-integrity-and-erasure.md) §7 names search entries explicitly). Waiting for a TTL is not compliance.

**Search.** [0010](0010-site-ui.md) §3 asks for one box that searches entity labels, descriptions and aliases across every provider, domain keys and page titles, with suggestions grouped by kind, and a results page that also searches page text. [0012](0012-api-requirements.md) §5 gives it `GET /suggest` and `GET /resolve`. The MediaWiki contract needs `wbsearchentities`, `list=search` and `list=prefixsearch` ([mediawiki-compat.md](../api/mediawiki-compat.md) §3.3, §4.1). [0008](0008-namespaces-and-document-pages.md) leaves open whether one index covers entity terms and page text.

MediaWiki's search is CirrusSearch, which Wikimedia now runs on OpenSearch after its decision to replace Elasticsearch. Wikibase's is WikibaseCirrusSearch, which indexes per-language `labels` and `descriptions` fields with language analyzers, a cross-language `labels_all`, `statement_keywords` for `haswbstatement:` queries, and `sitelink_count`, `statement_count` and `incoming_links` for ranking. Its entity suggester, behind `wbsearchentities`, matches on `labels.{lang}.prefix` and `labels.{lang}.near_match` and rescores by those counts. Without it, Wikibase falls back to a prefix query on its SQL term store.

## Decision

### 1. Principles

*Current text: [03](../architecture/03-storage-caches-and-search.md) §9.1, §13.*

### 2. Layers

*Current text: [03](../architecture/03-storage-caches-and-search.md) §9.2, §12.2.*

### 3. Versions

*Current text: [03](../architecture/03-storage-caches-and-search.md) §9.3.*

### 4. What L1 holds

*Current text: [03](../architecture/03-storage-caches-and-search.md) §9.4, §9.7, §12.1, §12.3.*

### 5. Erasure and hiding reach every layer

*Current text: [03](../architecture/03-storage-caches-and-search.md) §9.6, §12.4.*

### 6. HTTP caching

*Current text: [03](../architecture/03-storage-caches-and-search.md) §10.1, §10.3.*

### 7. Search on OpenSearch

*Current text: [03](../architecture/03-storage-caches-and-search.md) §11.1, §11.2, §11.3, §11.5, §12.5.*

### 8. Postgres fallback

*Current text: [03](../architecture/03-storage-caches-and-search.md) §5, §11.6.*

### 9. Crates

*Current text: [22](../architecture/22-crates-and-stack.md) §2.1.*

### 10. Caches, indexes and stores added by later ADRs

*Current text: [03](../architecture/03-storage-caches-and-search.md) §9.4, §9.5, §9.6, §9.7, §11.4, §12.1, §12.2, §12.3, §12.4, §12.5, §13.*

## Consequences

- **Ordinary edits purge nothing.** Versioned keys turn MediaWiki's invalidation problem into an expiry problem. The only invalidation code path is the erasure path, which has to exist anyway.
- **Erasure has one more list to walk.** The projection that erases must also bump generations, delete L1 keys, purge L2 tags, delete index documents and, since [0021](0021-notifications.md), delete inbox rows. A test runs an erasure end to end and checks every layer.
- **The privacy test grows.** [0012](0012-api-requirements.md) §8's test now also asserts that no L1 key and no index document contains a hidden field or private data.
- **Two more services at scale.** Valkey and OpenSearch join Postgres. A small instance runs neither, with the fallback of §8 and no shared cache.
- **Search lags the truth.** The index is a projection with its own lag. The UI's suggestions and the page it lands on can disagree by that lag.
- **Wikidata-scale search is CirrusSearch-shaped by design.** The field names and analysis settings are borrowed so that Wikimedia's tuning carries over, and so that a query written for Wikidata's `wbsearchentities` behaves the same here. Where Triplespace adds fields, keyed types and providers, the borrowing stops.
- **Anonymous readers can see a minute of staleness** through a proxy that honours `s-maxage`, and none when they revalidate. This is the trade for not purging on every edit.

## Open questions

- **Q1. TTL ceilings and `s-maxage`** in §4 and §6 are starting values. They should be set once cache hit rates and erasure obligations are known.
- **Q2. Analysis configuration.** Whether to vendor CirrusSearch's per-language analyzer settings, which are extensive and depend on plugins, or start from OpenSearch's built-in language analyzers and grow.
- **Q3. `statement_keywords` scope.** Which properties are indexed for `haswbstatement:` at Wikidata scale; indexing all of them is what makes that field large.
- **Q4. Whether the pages index should hold entity pages' rendered text.** *Settled by A34.*
- **Q5. Session store.** *Settled by A14.*
- **Q6. Proxy support for tag purges.** Which reverse proxies and CDNs in the deployment stack honour `Cache-Tag`, and what `s-maxage` is safe where none does.
- **Q7. Suggest ranking for keyed types.** *Settled by A34.*
- **Q8. Label caching per language at scale.** Whether `t:` keys for hundreds of languages are worth holding, or whether label batches should be cached per request language only.
- **Q9. Which administrative reads are public.** `GET /jobs`, `/jobs/{id}`, `/provider/{code}/mirror`, `/acl/…` and `/group/{name}` answer every caller with no credential alike, but privately (A41). Jobs and mirrors carry live progress, which a proxy would hold a minute stale; an ACL and a group name their members, and no purge follows a change of membership. Whether each should be public, as 03 §10.1 makes every other such read, or stay private as a stated exception.
- **Q10. One version sequence, or a counter per row.** *Settled by [0119](0119-the-shared-cache-in-valkey.md) §5.*

## References

- [Help:Extension:WikibaseCirrusSearch](https://www.mediawiki.org/wiki/Help:Extension:WikibaseCirrusSearch) and [Extension:CirrusSearch](https://www.mediawiki.org/wiki/Extension:CirrusSearch)
- [Wikimedia Search Platform decision record: search backend replacement technology](https://www.mediawiki.org/wiki/Wikimedia_Search_Platform/Decision_Records/Search_backend_replacement_technology) and [Help:CirrusSearch OpenSearch replicas](https://wikitech.wikimedia.org/wiki/Help:CirrusSearch_OpenSearch_replicas)
- [T119066: Add sitelink count to search index for Wikidata](https://phabricator.wikimedia.org/T119066)
- [Manual:Caching](https://www.mediawiki.org/wiki/Manual:Caching), [WANObjectCache](https://doc.wikimedia.org/mediawiki-core/master/php/classWikimedia_1_1ObjectCache_1_1WANObjectCache.html), [Manual:ChronologyProtector](https://www.mediawiki.org/wiki/Manual:ChronologyProtector), [Manual:$wgCdnMaxAge](https://www.mediawiki.org/wiki/Manual:$wgCdnMaxAge)
- [OpenSearch: optimistic concurrency and external versioning](https://docs.opensearch.org/latest/api-reference/document-apis/index-document/), [index aliases](https://docs.opensearch.org/latest/im-plugin/index-alias/)
- [Valkey](https://valkey.io/)
- [RFC 9111 — HTTP Caching](https://www.rfc-editor.org/rfc/rfc9111), [RFC 5861 — `stale-while-revalidate`](https://www.rfc-editor.org/rfc/rfc5861)

## Amendment log

### A1. Crate table

- **Date:** 2026-09-26
- **Source:** 0005 §2, revision of 2026-09-26
- **Change:** supersedes §9
- **Summary:** 0005 §2 became the one crate table CI checks, and carries `triplespace-cache` and `triplespace-search` (0005 A9). The paragraph on mappings and pure document building, which followed the table, moved to §7 at conversion.

Replaced text: §9 of this ADR.

### A2. Prefixed IDs in search documents

- **Date:** 2026-09-27
- **Source:** 0017 §4
- **Change:** amends §7
- **Summary:** The `id` field of a search document carries the prefixed ID form; the `key` field keeps the bare key.

Replaced text: §7 of this ADR.

### A3. Additions gathered in §10

- **Date:** 2026-09-27
- **Source:** 0018 §6; 0019 §11; 0020 §5; 0021 §2; 0023 §2, §5, §10; 0024 §4–5; 0025 §5, §8; 0028 §9, §12; 0030 §11; 0031 §5; 0032 §5–6
- **Change:** amends §1, §5; extends §10
- **Summary:** The third-pass review of 2026-09-27 gathered into §10 what 0018 through 0032 add to the layers: tenant-aware keys and per-provider and per-tenant indexes (0018, which amends §4 and §7); thread keys and documents (0019); watchlists, inboxes and account routes never cached (0020, 0021, 0024, 0025); inbox and delta rows deleted on erasure (0021, 0032); deletion and hiding through the purge path, `view.acl` in L0, and statement and property read ACLs in the public form (0023); rate-limit classes and key-bearing sessions (0024); OAuth codes in Valkey and token-bearing sessions (0025); farm-wide search and the farm-account join (0028); filter rules and throttles (0030); parsed constraints (0031). Deletion and hiding by ACL falsified §1's claim that only erasure and upstream hiding reach caches; §1 and §5 were not corrected until this conversion.

Replaced text: §1 of this ADR; §5 of this ADR.

### A4. Page categories and statements in search

- **Date:** 2026-09-29
- **Source:** 0038 §12
- **Change:** extends §7
- **Summary:** `pages` gains `categories` (for `incategory:`) and `statement_keywords` over the page's statements (for `haswbstatement:`).

### A5. Files

- **Date:** 2026-09-30
- **Source:** 0039 §7, §19–20
- **Change:** extends §6, §7, §10
- **Summary:** Media serving with long `s-maxage` and tag purges; file fields in `pages`; file keys, `file_block` in L0, and file Cache-Tags. §10 had been given its Files paragraph in place.

### A6. Content model IDs

- **Date:** 2026-09-30
- **Source:** 0041 §10
- **Change:** amends §7
- **Summary:** `content_model` holds content model registry IDs; threads are `triplespace-thread`.

Replaced text: none in the body; `content_model` had no stated vocabulary.

### A7. The render epoch and rendered text

- **Date:** 2026-09-30
- **Source:** 0042 §10, §17
- **Change:** amends §3, §4; extends §5, §7, §10
- **Summary:** By section:
  - §3, §4: A rendered page's version also carries its **render epoch**, bumped when anything the render read changes, and its lifetime is capped by the render's `expires_at`. The `p:` key becomes `p:{pageid}:{gen}:{offset}:{epoch}:{renderer}:{lang}`.
  - §7: With expansion on, the `text` field of the `pages` index is the rendered text, and `source_text` keeps the source; `hastemplate:` reads `view.transclusion`. Recorded only in 0042 until this conversion.
  - §10: Erasing, deleting or hiding a dependency bumps the epoch of each page that read it and purges their tags. §10 had been given its Rendering paragraph in place.

Replaced text: §3 of this ADR; §4 of this ADR.

### A8. Data modules

- **Date:** 2026-09-30
- **Source:** 0043 §6
- **Change:** extends §10
- **Summary:** `ld:` keys for parsed data modules. §10 had been given them in place, in its Rendering paragraph.

### A9. Converted to the 0050 format

- **Date:** 2026-10-01
- **Source:** 0050 §13
- **Change:** consolidates §1–10
- **Summary:** A1–A8 were folded into the Decision. The open questions were numbered. §9's mappings paragraph moved to §7. No decision changed. Before this, A4, A6 and the §3 part of A7 were blockquotes; A5, A8 and A7's §10 paragraph had been written into §10 in place; A2, A3 and A7's §7 part were recorded only in other ADRs and, for A3, in §10. The file before conversion is commit `0b26a3a`.

### A10. Redirect titles in search

- **Date:** 2026-10-01
- **Source:** 0051 §5
- **Change:** extends §7
- **Summary:** A redirect's title is indexed on its target's document in `redirect_titles`; redirect pages are documents of their own only when broken or external.

### A11. Bundles and the mirrored-page indexes

- **Date:** 2026-10-01
- **Source:** 0053 §4, §7
- **Change:** extends §4, §7
- **Summary:** `fp:` keys hold a page repository's rewritten bundles; a repository in `mirror` mode has one shared `pages-{repo}` index, searched beside the tenant's `pages` index under `search.inherited`; in `proxy` mode foreign pages are not indexed and the suggester reads the title index.

### A12. Sanitized CSS and short descriptions

- **Date:** 2026-10-01
- **Source:** 0055 §2, §6
- **Change:** extends §4, §7
- **Summary:** `css:` keys hold the sanitized form of `sanitized-css` pages; the `pages` index gains `short_description`.

### A13. Caches and the index keyed by visibility

- **Date:** 2026-10-01
- **Source:** 0056 §7, §8
- **Change:** amends §1, §4, §7
- **Summary:** Shared caches hold the form for a visibility set, keyed by it, so that a private wiki caches as a public one does; the public form is the empty set's entry and the only one L2 may hold. The L1 keys gain a `{vis}` segment with the tenant's visibility epoch. The text is in git (`tools/adr.py log 0014 A13 --diff`).

Replaced text: §1 of this ADR; §4 of this ADR; §7 of this ADR.

### A14. Sessions fall back to Postgres

- **Date:** 2026-10-03
- **Source:** Direct: James, decision of 2026-10-03 (`triplespace-accounts`, `triplespace-api-action`, `triplespace-server`, `scatter-adapter-internetdomains`)
- **Change:** extends §2
- **Summary:** An instance without a shared cache keeps sessions in `private.session` (0013 §5.6, as amended) rather than requiring Valkey for login; the cookie is `triplespace_session` (`HttpOnly`, `SameSite=Lax`, `Secure` outside development mode), an anonymous session lives an hour and a logged-in one thirty days from its last use, and expired rows are swept on login. When Valkey is present it may hold the same rows as `s:{session}`; the shape is the same.

### A15. The web tier's cache and composed pages

- **Date:** 2026-10-03
- **Source:** 0057 §5, §6
- **Change:** extends §2, §6
- **Summary:** The web tier may cache public API responses to its credential-free requests, in memory or in a named Valkey. It cannot be purged, and it sits beneath a CDN that can, so it revalidates every use, keeping without revalidation only responses whose `max-age` the API sets because no purge, erasure or moderation can change them, for at most 60 seconds; it never honours `s-maxage`. A page it composes is public only if all its inputs were, with an `ETag` and `Cache-Tag` derived from theirs.

### A16. The fragment cache

- **Date:** 2026-10-04
- **Source:** 0058 §11
- **Change:** extends §10
- **Summary:** Packed storage adds an L0 fragment cache: immutable fragments by domain and ref, and the refs known to be shared in the domain's current epoch. Erasure gains a seventh step, the fragment sweep and the cache drop that follows it.

### A17. Lexemes, schemas and captions in search

- **Date:** 2026-10-05
- **Source:** 0066 §5; 0064 §7; 0065 §1
- **Change:** extends §7
- **Summary:** Lexeme documents and the three lexeme search types; schema terms and text; captions as File page terms.

### A18. Scope and sprint listing keys

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** extends §10
- **Summary:** The L1 key list of §10 gains the `sc:` rows of 0060 §10 and the `sp:` rows of 0061 §11, the scope and sprint listings. (PENDING A11)

### A19. Where session state lives

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** amends §2
- **Summary:** Session state lives in Valkey when a shared cache is configured and in `private` otherwise (0025 §8; A14), so §2 no longer states Valkey as the one home of sessions; 0013 §4's "sessions' secrets" means that fallback. (PENDING A12)

Replaced text: §2 of this ADR.

### A20. Listing keys carry a listing version

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** amends §10
- **Summary:** Listing keys (`tp:`, `sc:`, `sp:`) carry a **listing version**, the maximum activity ID over the listing's members, computed in Postgres at read time, in place of tag purges on ordinary writes and in place of the talk page's latest revision ID; §1's principles 1 and 4 hold unchanged. Tag purges remain for erasure and hiding. The same holds in 0049 §12, 0069 §10, 0060 §10 and 0061 §11. (PENDING B4)

Replaced text: §10 of this ADR.

### A21. Every viewer-dependent key carries `{vis}`

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** amends §10
- **Summary:** Rule: every key whose value depends on what the viewer may read carries `{vis}` (0056 §7), and §10's key list marks each key. Classification, to confirm: carry `{vis}`: `e:`, `t:`, `prov:`, `p:`, `d:`, `sug:`, `css:`, `post:`, `th:`, `tp:`, `fi:`, `rf:`, `ld:`, `sc:`, `sp:`; do not: `s:`, `rl:`, `up:`, `fp:` (a repository bundle is public upstream content). The thread keys of §10, which lacked the segment, gain it. (PENDING B5)

Replaced text: §10 of this ADR.

### A22. Rate-limit counter keys

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** corrects §4
- **Summary:** Rate-limit counters are `rl:{class}:{key}`, the class being a rate-limit class of 0024 §5 and the key the actor key or, for anonymous requests, the IP; 0024 §5 is corrected to the same form. (PENDING C4)

Replaced text: §4 of this ADR.

### A23. Current text relocated to the architecture chapters

- **Date:** 2026-10-09
- **Source:** 0050 §14
- **Change:** relocates §1–§10

### A24. Source form in the cache, the index and the fallback

- **Date:** 2026-10-09
- **Source:** 0082 §1, §2, §3, §5.1, §6
- **Change:** amends §3, §7, §8, §10; extends §4
- **Summary:** L1 holds the internal form once per entity version, and the layer that rewrites entity IDs to the consumer's preferred form runs after the cache, on a hit on the way out, so there is one `e:` entry per version and `ETag` is the version of the stored form; `resolved_version` is new on every composition, including one caused by another member of the entity's cluster, and never by a referrer's change. A tenant document replaces the shared one in the index: the overlay projection sets `tenant_overlaid` on the shared document and a tenant's query excludes shared documents that name it, so no post-query dedup is needed. Chapter text: 03 §9.3, §11.1, §11.3, §11.4, §11.6, §12.1, §12.5. (REVIEW G3, G4, G5, G2, G7)

Replaced text: 03 §9.3, §11.1, §11.3, §11.4, §11.6, §12.1, §12.5.

### A25. The composer writes L1; the indexer is a tier-3 consumer; the cache epoch

- **Date:** 2026-10-09
- **Source:** 0083 §1, §2, §3, §6
- **Change:** amends §3, §7; extends §4, §10
- **Summary:** Read-your-writes follows from the write path's after-commit slot: the composer composes the written entity after commit, takes its new version, writes the resolved JSON into L1 and returns the body, so L1 is written by the composer after commit and never by the write path before it, and a rolled-back transaction leaves nothing in the cache. Every L1 key begins with an instance-wide cache epoch, `c{epoch}:`, a counter in `ops` that every projection rebuild bumps, distinct from a tenant's visibility epoch and the stream epochs; §12.1 writes the keys without it. The `read` rate class is counted for authenticated principals only once a per-process count passes a fraction of the limit, and never for a response served from L0 or L1. Chapter text: 03 §9.3, §11.3. (REVIEW G9, G10, G13, G15)

Replaced text: 03 §9.3, §11.3.

### A26. The public `{vis}` form carries the tenant epoch; enclosures, not groups, are stored

- **Date:** 2026-10-09
- **Source:** Direct: James, design review of 2026-10-09
- **Change:** amends §4, §5, §7, §10
- **Summary:** The `{vis}` segment's empty-set form is `-{epoch}` on a tenant key, so that a public entry cached before a namespace restriction lapses with it, and plain `-` on a shared key, which carries no tenant epoch because a shared row is under no tenant's namespace. Only a `namespace` or `tenant` `read` ACL bumps the tenant's visibility epoch; a `set` change bumps the generation of the members it touched. A stored search document or feed row holds `read_enclosures`, a reference to the enclosures its target is under, never a group list, and the groups those enclosures require are evaluated at serve time from L0, so a change on an enclosure rewrites no document; the per-tenant indexes are where `read_enclosures` is non-empty. The required privacy test is that an entry cached under the empty set before a namespace restriction is not served after it. (REVIEW G38)

Replaced text: 03 §9.4, §9.6, §11.5, §12.1.

### A27. Cache tags are exact and bounded

- **Date:** 2026-10-09
- **Source:** Direct: James, design review of 2026-10-09
- **Change:** amends §5, §6, §10
- **Summary:** A composed page carries exact `Cache-Tag`s for its subjects and its render-manifest pages only; label dependencies are not tagged, since a large item draws labels from thousands of entities, and label staleness is accepted up to `s-maxage`. An anonymous API response is tagged for the entities and pages it is about, not every one it drew on. The About panel of an entity page has its own response and `max-age`, since its counters change without the entity's version changing; the page budget of four API calls to first byte, the bulk-labels route and the `GET /entity/{id}/page` bundle that meet it are in chapters 18 and 20. (REVIEW G41)

Replaced text: 03 §9.6, §10.3, §12.4.

### A28. Address keys, the `createaccount` class and challenge keys

- **Date:** 2026-10-17
- **Source:** 0087 §3, §4
- **Change:** extends §4
- **Summary:** Rate-limit counters key an anonymous request on its address key, the IPv4 address or the IPv6 /64 (0024 A19); the `createaccount` class joins the counters; `ch:{tenant}:{mac}` marks a challenge spent until it expires, and `ch:{tenant}:bad:{key}` and `ch:{tenant}:badu:{actor}` count failed `password` logins for the `badlogin` trigger. The chapter text is 03 §12.1 and §12.3.

Replaced text: 03 §12.1, §12.3.

### A29. Central sessions and login codes in L1

- **Date:** 2026-10-18
- **Source:** 0089 §5, §9
- **Change:** amends §4
- **Summary:** `s:{session}` also records the login a session holds and, for a tenant session, the central session it came from. `sc:{central session}` lists the tenant sessions a central session opened, so that logging out everywhere ends them; `authr:{handle hash}` holds a tenant's request at the auth host for ten minutes, and `authc:{code hash}` a login code for 60 seconds. The chapter text is 03 §12.1.

Replaced text: 03 §12.1.

### A30. The Postgres fallback as built: ranking, the page text index, and the suggest response

- **Date:** 2026-11-21
- **Source:** Direct: Claude, while building search on Postgres (SCA-274), 2026-11-21; confirmed by James, 2026-12-03
- **Change:** amends §8
- **Summary:** The fallback's open points are settled as built. (1) Entity results are ordered by an exact match, then by a count of references over `view.entity_ref`, then by the shorter text, among the 2,000 best-matching terms; there is no `ref_count` column to order by yet. (2) A result is its cluster's canonical member where the caller may read it, else the member that matched. (3) The fallbacks of a requested language are the shorter prefixes of its code, then `mul` and `en`. (4) `view.page_text` holds the title's words at weight A and the first 256 KiB of the latest text at weight D, in the `simple` configuration, written by the page projection. (5) `list=search` matches a page by its words or by a prefix of its title, leaves out redirects, and reads `srnamespace=*` as the document namespaces, listing entities only for an entity namespace it names; its snippet is cut from the stored text with the commonest markup removed, not from a rendering. (6) `list=prefixsearch` stays a search of document pages: the table's "`list=prefixsearch` for entities" is dropped in favour of 0010 A51, by which entities are found by their labels. (7) `GET /suggest` takes `q`, a `language` chain as `GET /labels` does, and `limit`, and answers `{q, language, goto?, groups}`, groups by kind in a fixed order, a foreign hit naming its `provider` rather than providers being groups of their own. (8) Special:Search's Pages group reads `list=search`, and the header's box reads `/suggest`. The chapter text is 03 §11.6 and 19 §2.1.

Replaced text: 03 §11.6; 19 §2.1.

### A31. Entity search ranks by the folded reference counter

- **Date:** 2026-11-21
- **Source:** Direct: Claude, while building the reference index and its counter (SCA-464), 2026-11-21; confirmed by James, 2026-12-03
- **Change:** amends §7, §8
- **Summary:** Entity results are ordered by the reference counter of 0013 A108, `view.entity_ref_count` for the tenant and for the shared rows, summed over the result's cluster, in place of a count over `view.entity_ref` at query time; `incoming_links` in the search document is the same number. This also corrects what A30 left unsaid: when A30 was written nothing wrote `view.entity_ref`, so its ordering by references had no references to order by on a real instance, and results fell to the exact match and the shorter text; the tests of A30 wrote the table directly. The ranking stays among the 2,000 best-matching terms. The counter makes each candidate's count one lookup, but ordering every entity that matches a short prefix by its count needs an index ordered by the count, which is the search index's job (§7) and not the fallback's. A count lags an edit by the worker. Chapter text: 03 §11.3, §11.6.

Replaced text: 03 §11.6 ("a count over `view.entity_ref`"); 03 §11.3 ("`view.entity.ref_count`").

### A32. A candidate's count costs index lookups only, and an abandoned search runs to its end

- **Date:** 2026-12-03
- **Source:** Direct: Claude, while fixing the Postgres search fallback's scan of `view.entity`, 2026-12-03; confirmed by James, 2026-12-03
- **Change:** extends §8
- **Summary:** The ranking of A31 now skips the cluster lookup for a candidate in no cluster and finds a clustered candidate's members through `entity_cluster` (0013 A111), so ranking 2,000 candidates reads no table whole. Before, each candidate read the whole of `view.entity`: on a tenant of 586,000 items, a common prefix (2,000 candidates) took about an hour, and the same searches take 0.3 to 0.4 seconds with the change. That cost showed a second gap, which is recorded and not closed: a search's query runs to its end in Postgres when its caller has gone, so a type-ahead box's superseded searches piled up, each holding a connection, until the instance slowed for every tenant. Open for James: whether the fallback should carry a statement timeout, or cancel its query when its request is dropped, or both. Chapter text: 03 §11.6.

Replaced text: none; 03 §11.6 gains two sentences.

### A33. A search is bounded by a timeout and cancelled with its request

- **Date:** 2026-12-03
- **Source:** Direct: James, 2026-12-03 ("both when browser drops the request and timeout", of A32's open point); the limit, the error and where the bound is applied are Claude's, while building it, confirmed by James, 2026-12-03
- **Change:** extends §8
- **Summary:** A search's queries run for at most 10 seconds and are cancelled in Postgres when that passes or when the request is dropped, settling the open point of A32. Dropping a request drops its future, which does not stop a query Postgres is running, so the cancel is a Postgres cancel request for the connection the search ran on, sent with the TLS mode of the server pool's URL; a search that finishes sends none. Claude's calls: the limit is 10 seconds and a constant, not a setting, since reading a setting would add a round trip to every keystroke's search and the fallback serves a common prefix on a tenant of 586,000 items in under half a second; a search stopped by it answers `ts-search-timeout`, an Action API error from `wbsearchentities`, `list=prefixsearch` and `list=search`, and status 503 from `/suggest`, rather than an empty result that would read as nothing found; the bound covers each route's lookups together, so `list=search` with an entity namespace is bounded as one search. A cancel sent as the query in flight finishes could reach the next query on that connection; the window is the cancel request's round trip, and is accepted. Chapter text: 03 §11.6; registry entries for `GET /suggest` and `wbsearchentities`.

Replaced text: 03 §11.6 (the sentence of A32 that nothing bounds a search).

### A34. "Go to" shows what was typed, entity pages' text is not indexed, and domains rank as items do

- **Date:** 2026-12-03
- **Source:** Direct: James, design discussion of 2026-12-03 (SCA-465)
- **Change:** extends §8
- **Summary:** Three things left by the search build are settled. (1) The header box's "Go to" option shows the text that was typed with the ID it resolves to beside it, where as built it shows the ID alone: for a text that names an entity by something other than its ID, a bare domain key for one, the typed text is how the person knows the target. Not built at this entry. (2) Q4: the pages index does not hold entity pages' rendered text, and on Postgres `view.page_text` has no rows for them; entities are found by their terms, and indexing their rendering would double the indexing for little. (3) Q7: in suggest, domains rank as items do, by the entities that refer to them, until use shows it wrong. (2) and (3) are as built and change no text. Chapter text: 19 §2.1.

Replaced text: none; 19 §2.1 gains what "Go to" shows.

### A35. When the typed text and the ID differ, and how "Go to" shows both

- **Date:** 2026-12-04
- **Source:** Direct: Claude, while building what "Go to" shows (A34, SCA-465), 2026-12-04; confirmed by James, 2026-12-04
- **Change:** extends §8
- **Summary:** A34 has the header box's "Go to" option show the typed text with the ID beside it where the two differ. As built: the option reads "Go to" and the text as it was typed, trimmed, and the ID follows in parentheses, as an entity suggestion's ID follows its label. A text that is the entity's ID or its title, however cased (`q42`, `item:q42`), does not differ: the option shows the ID alone, as before, since the typed text says nothing the ID does not. A "Go to" for a page shows the page's title, as before, and so does the "Go to" link on `Special:Search`, which A34 did not name. Chapter text: 19 §2.1.

Replaced text: 19 §2.1.

### A36. Every public answer carries its tenant's tag, and the pages it lists

- **Date:** 2026-12-08
- **Source:** Direct: Claude, while finishing HTTP caching (SCA-466), 2026-12-08; unconfirmed
- **Change:** amends §5, §6; extends §10
- **Summary:** Every public answer the API sends carries `tenant:{slug}` beside its own tags, added in the request's layer for every route, and a `read` ACL on a namespace, a graph or the tenant queues that tag beside its own (`ns:4`, `graph:{g}`) when it bumps the tenant's visibility epoch. The purge queue named `ns:`, `graph:` and `tenant:` tags that no answer carried, so a namespace restriction reached L1 through the epoch but nothing in a proxy or CDN, which kept the public form for `s-maxage`; the tenant's tag is the epoch's counterpart in L2, coarse as the epoch is, for the targets whose ACLs change rarely. An Action API answer is now tagged with the pages it lists in `query.pages` (`page:{id}`, and `entity:{id}` for an entity's page), as `prop=revisions` and `prop=info` were not; a thread's answer with the thread's page and a talk page's listing with the talk page and its threads; a record's with `record:{partition}:{offset}`, the tag a `read` ACL on it queues. Lists carry the tenant's tag alone. Composed pages carry the tenant's tag too, through their inputs (0057 A24). Chapter text: 03 §9.6, §10.3, §12.4. Replaced text: 03 §9.6, §10.3, §12.4.

### A37. What a hiding bumps, where the generation is not the target's own

- **Date:** 2026-12-08
- **Source:** Direct: James, confirmed 2026-12-08; Claude's call while building the generation bump (SCA-466)
- **Change:** amends §5
- **Summary:** Step 1 of §5 is built: a `read` ACL written, changed or retired bumps `generation` on `view.entity` and `view.page`, which nothing bumped before. Only entities and pages carry a generation, so a statement's ACL bumps its entity, a record's the page or entity it was written to, and each queues that subject's tag beside its own; a page's bumps the talk page whose deletion changed with it and queues its tag; an actor's bumps nothing. A property's bumps every entity that uses it, found through `view.entity_ref` (the property of a snak, or a value) rather than `view.statement_assertion`, and queues the tenant's tag instead of one tag per entity. A set's members joining or leaving bump only those members; a change to the set's restriction bumps every member. The bump is on the tenant's own rows, never on a shared row for one tenant's restriction, which would show every other tenant that something about the row was hidden. Chapter text: 03 §9.6. Replaced text: 03 §9.6.

### A38. How L0 learns of a change

- **Date:** 2026-12-08
- **Source:** Direct: James, 2026-12-08, choosing how a change reaches every process (the hybrid below); Claude's calls while building L0 (SCA-466), 2026-12-08; unconfirmed
- **Change:** amends §2; extends §10
- **Summary:** L0 is per process and a change may be applied in another, so §2's "invalidated by the record that changes them" needed a way across processes. Three were weighed: a per-tenant counter read once per request, exact but one query per request, and cold for a tenant whose clusters churn during a load; Postgres `NOTIFY`, free per request but stale for the milliseconds before the notice arrives; and the hybrid, chosen by James: notices for clusters and registries, where a moment's staleness harms nothing, and the tenant's L0 epoch for ACLs and sets, where it would show what was just hidden. Built so far: the notices (`ts_l0`, sent by the identity projection's cluster recomputation and by the registry projection), a listener in each server process, and L0 entries for partitions, cluster membership, canonical members and exact matches, and each tenant's table of names, which no longer asks for its frontier on every call; the L0 epoch and the ACL and set entries are not built yet. Claude's calls: entries that can go stale are served only while the listener is connected, and everything is dropped when it reconnects; an answer read while a change was handled is not stored; a registry notice also drops the tenant's clusters, which its reconcile policy decides; the read path reaches L0 through a connection that answers the existing `Partitions` lookups from it, whose cluster methods default to asking Postgres, so the write path's unit of work is unchanged; a write's own read of the entity it diffs against stays uncached; each cache holds at most 100,000 entries, a constant until an instance needs another. Measured on a fresh instance, `wbgetentities` for five items went from 89 statements to 56, an item's page on the site from 84 to 57. Chapter text: 03 §12.2. Replaced text: none.

### A39. The L0 epoch

- **Date:** 2026-12-08
- **Source:** Direct: Claude, while building the L0 epoch (SCA-466), 2026-12-08; unconfirmed
- **Change:** amends §2; extends §10
- **Summary:** The second half of A38's hybrid. The tenant's L0 epoch is a column beside its visibility epoch, `ops.visibility_epoch.l0_epoch`, so that a backup carries it, a restore sets it with the visibility epoch, and a dropped tenant's row goes with the rest. The ACL projection moves it on for every ACL record and on a reset. L0 holds, under it, the current ACL of each target and the sets each page or entity is in, as the read path asks for them through the `Partitions` lookups that the chain functions now take, and the principals for whom nothing on the tenant is hidden, which retires the per-request scan of `view.acl` for a frontier that the hidden-set cache was keyed by (its offset and row count). Claude's calls: an epoch is read once per request and kept for it; the new epoch is the clock in microseconds or one past the old, whichever is greater, so that a tenant made again under a dropped one's slug cannot meet entries the old one left; these entries do not wait on the listener; a request that changes an ACL reads its own changes through its own connection, which the ACL-writing modules already do; the reads wired so far are an entity's chain on every entity read (the Action API, the entity route, the page bundle), a page's for `prop=info` and `action=parse`, and the hidden set; the other chain reads keep asking Postgres until they are moved. The hidden set's non-empty answer is still computed per request. Measured on a fresh instance after A38's entries, leaving out the projection worker's polling: `wbgetentities` for five items went from 49 statements to 30, for one from 13 to 10, `action=parse` from 22 to 18, and a page on the site from 60 to 50; the epoch is one primary-key read per request. Chapter text: 03 §12.2. Replaced text: 03 §12.2's second bullet under *How an entry learns of a change*.

### A40. Version ETags

- **Date:** 2026-12-09
- **Source:** Direct: James, 2026-12-09, choosing where the version check reads current versions (L0 for requests without credentials, Postgres for those with); Claude's calls while building version `ETag`s (SCA-466), 2026-12-09; unconfirmed
- **Change:** amends §2, §3
- **Summary:** §3's `ETag: "Q42:<resolved_version>:<generation>"` named only the entity's own version, but an entity answer is drawn from more: the caller's reading of it, how its values are served, the request's parameters, the build. Built for `wbgetentities`: an `ETag` hashed from all of these and from each ID's versions, worked out before the answer is built, so that `If-None-Match` naming it is answered `304` without building it. James chose where the versions come from: L0, held for a few seconds, for a request without credentials, which a proxy already serves a minute stale; Postgres, one query for all the IDs, for a request with credentials, so that an editor is never told `304` about their own change made through another process. Claude's calls: the hash takes the build, the tenant and its base, every parameter, `Accept-Language`, the caller's groups, the tenant's L0 epoch (A39), the frontier of its table of names, and per ID the versions of its rows in `view.entity` (the tenant's and the shared view's) with the transaction that last wrote each row, since `resolved_version` starts again when an entity goes and comes back, its read decision and visibility from its chain as of the request, so that a restriction lapsing changes it, and the clusters of its value entities; versions are held for five seconds, an editor's exact read refreshes them, and the process that writes an entity drops its own; what a version's values and holding graphs are (every graph that contributes to it, which all decide its reading since 0118 A19) is filed in L0 under the version once built, so a version this process has not built answers in full the first time; an answer with an ID `view.entity` has no row for, or with `ts-badges`, keeps its body's hash; a projected statement reaches the target's `ETag` once the queued composition has run, as it reaches its version. `Special:EntityData` and the page bundle are not moved yet. Measured on a fresh instance: a `304` for five entities without credentials costs 5 statements (the tenant's epoch, and the four every request reads) where building costs 30. Chapter text: 03 §9.2, §9.3. Replaced text: 03 §9.3's sentence naming the `ETag` and its check.

### A41. Every route says how it is cached

- **Date:** 2026-12-11
- **Source:** Direct: Claude, while auditing HTTP caching across every route (SCA-466), 2026-12-11; unconfirmed
- **Change:** extends §6
- **Summary:** An audit of the caching headers of every operation the server serves, sent as the marker test sends them (09 §9.8), found answers that said nothing of their caching: an extractor's refusal of a malformed path (`/page/{id}/history`, `/thread/{id}`), the `404`s of the dump listings and `Special:EntityData`, the redirect of `/entity/{id}`, and `GET /updates` and `/updates/cursor`, which sent neither `Cache-Control` nor `ETag`. A layer under every route now makes a response that says nothing `private, no-cache`, so that what no handler built is never kept by a proxy; the update stream's three routes are `private, no-store`, as 03 §9.7 has them not cached; `/healthz` is `no-store`. Three reads their own modules call public were sent private and are now public to a caller with no credential: `/reports`, `/entity-sources` and `/backup-keys`. The instance's keys under `/.well-known/tlog/` had no `ETag` or `Vary` and could not answer `304`, being bytes; `http_cache::respond` now takes bytes. The marker test holds 03 §10.1's rules over every answer: none to a session is public, no error is public but the listed one (an absent entity's page, tagged with the entity), a public answer has an `ETag`, its tenant's `Cache-Tag` and `Vary: Accept-Language`, and an anonymous read that did not fail is public unless it is listed with its reason. Its anonymous reader now sends no cookie, as it did only after its first write; a session's answers are private, so before this the open tenant's anonymous answers were all private and proved nothing. The test also now probes the routes outside `rest.php` and `api.php`. Which of the administrative reads still private to an anonymous reader should be public is Q9.

### A42. An entity's `ETag` is not shared across preferences

- **Date:** 2026-12-12
- **Source:** Direct: Claude, while auditing §2, §3 and §5 against the code (SCA-466), 2026-12-12; unconfirmed
- **Change:** amends §3
- **Summary:** 03 §9.3 had two consumers with different ID preferences (`prefer`) share an entity's `ETag`, as they share its L1 entry. They are sent different bodies, so a shared `ETag` would let a client holding one form revalidate into believing it holds the other; A40's `ETag` already hashes every parameter, the preference included, and the text now says so. The L1 entry is still one per version. The same audit found that `resolved_version` is a counter on each row rather than one instance-wide sequence, which is Q10, and listed the rest of §2, §3 and §5 that is not yet built on SCA-466; it added a test of the statement, property, namespace and graph rules of 03 §9.6, which were built and untested. Replaced text: 03 §9.3's sentence that two consumers with different preferences share the `ETag`.

### A43. A configurable `s-maxage`

- **Date:** 2026-12-12
- **Source:** Direct: Claude, while making `s-maxage` configurable (SCA-466), 2026-12-12; unconfirmed
- **Change:** extends §5, §6
- **Summary:** §5's step 3 gives a proxy or CDN that cannot purge by tag a shorter `s-maxage` in configuration, but `s-maxage` was fixed at 60 seconds. It is now deployment configuration, `cache.s_maxage` (`--cache-s-maxage`, `TRIPLESPACE_CACHE_S_MAXAGE`; 23 §3.6), default 60. Claude's calls: it is a server setting beside `purge.*`, not a `site` setting, since it describes the cache in front of the server and not a wiki; it is applied once, by the layer under every route, to every public answer that carries the default `s-maxage=60`, so a handler keeps saying only whether an answer is public, and an answer with another `s-maxage` (media bytes' long one, 0039 §7) keeps it; `stale-while-revalidate` becomes five times `s-maxage`, at most the default 300 seconds, and is omitted at zero, so a shorter `s-maxage` is not undone by a proxy serving a stale copy for five minutes; `max-age` is unchanged, as `web.cache.max_ttl` (03 §9.8) bounds it whatever `s-maxage` is; the web tier's pages keep their own 60 seconds (0057). Q1 still holds: 60 is a starting value.

### A44. A configured Valkey that does not answer is treated as absent

- **Date:** 2026-12-13
- **Source:** 0119 §2
- **Change:** extends §1
- **Summary:** §1's fifth principle runs a small instance with no shared cache; a configured Valkey that stops answering is now treated the same way, and no request fails because of it. Caches miss, counters count in process, short-lived state goes to its `private` tables, L1's deletions wait in the purge queue, and the server marks Valkey down per process so an outage adds no latency. Chapter text: 03 §9.1, §9.8.

### A45. Sessions stay in Postgres

- **Date:** 2026-12-13
- **Source:** 0119 §3
- **Change:** amends §2, §4
- **Summary:** A14 let Valkey hold sessions as `s:{session}` when it was present. Sessions now live in `private.session` whether or not Valkey is configured, so adding or removing Valkey moves nothing and an outage or a flush logs no one out; `s:` and `sc:{central session}` leave the L1 keys. Chapter text: 03 §9.2, §12.1, §12.3; 07 §2.4.

Replaced text: 03 §9.2, the sentence on where session state lives; 03 §9.4, `s:` in the list of keys without `{vis}`; 03 §12.1, the rows for `s:` and `sc:{central session}`; 03 §12.3, the sentence on sessions; 07 §2.4, the sentences on session state and the central session's Valkey set.

### A46. L1's deletions are driven by the purge queue

- **Date:** 2026-12-13
- **Source:** 0119 §4
- **Change:** amends §5
- **Summary:** §5's step 2 had the projection that erases delete L1 keys by prefix. L1 is now a consumer of the purge queue the projection already writes, keeping its own position in `ops.purge_hook`; it maps each tag to its key prefixes, scans once per batch, and advances only once the scan finishes, so an outage delays a deletion and loses none. Chapter text: 03 §9.6.

Replaced text: 03 §9.6, step 2.

### A47. Key layout and values

- **Date:** 2026-12-13
- **Source:** 0119 §6
- **Change:** extends §4
- **Summary:** A key is `c{epoch}:{tenant}:{key}`, the tenant segment empty for a shared value. A value is a one-byte format and a body, zstd-compressed over 1 KiB; an unknown format is a miss, a body over 4 MiB compressed is not kept, and every key is written with its TTL ceiling. Chapter text: 03 §9.4.

### A48. The site's pages take the deployment's `s-maxage`

- **Date:** 2026-12-16
- **Source:** Direct: Claude, while fixing the review's cache finding D5, 2026-12-16; confirmed by James, 2026-12-16, who asked that the standalone web tier be configurable too
- **Change:** extends §5, §6
- **Summary:** The embedded site's pages (`server.ui = embedded`) are given the deployment's `cache.s_maxage` by the site's own layer, by the same rule as the API's answers. A43 had kept the site's pages at 60 seconds, so a deployment whose CDN cannot purge by tag, which lowers `s-maxage` so that a restriction reaches the CDN sooner, still had the site's HTML, most of what such a CDN holds, linger for up to six minutes. The standalone web tier, which is configured apart from the server, takes its own setting, `web.cache.s_maxage` (`--cache-s-maxage`, `TRIPLESPACE_WEB_CACHE_S_MAXAGE`), default 60, applied by the same rule to every public page it serves, so the API, the embedded site and the standalone web tier each take one. The two settings are separate, since a web tier may sit behind another CDN than the server's. Chapter text: 03 §9.6, §10.1; 20 §1.2; 23 §3.6.

### A49. One cache policy type and one tag vocabulary

- **Date:** 2026-12-20
- **Source:** 0127 §1, §2
- **Change:** extends §5, §6
- **Summary:** A response's caching is a value of `CachePolicy`, built from typed subjects, private when unset, and the only writer of `Cache-Control` and `Cache-Tag`; a tag is a value of `Tag`, and a subject's response tags and its purge tags come from one function. Chapter text: 03 §10.1, §10.4, §10.5, §12.4.

Replaced text: none.

### A50. A hide of an account queues its tenant's tag

- **Date:** 2026-12-25
- **Source:** Direct: James, confirmed 2026-12-26; Claude's call while fixing what a review of the branch found, 2026-12-25
- **Change:** amends §5
- **Summary:** An `actor` read ACL, written or retired, queues its tenant's tag beside the account's own, as a property's does, and still bumps nothing. A37 had it queue the account's tag alone, on the ground that what shows an account's name is served uncached. That no longer holds: a history, a thread (`GET /thread/{id}`), a diff and the account's own pages are public answers that show the account, a proxy keeps them under their subjects' tags and the tenant's, and no answer carries `actor:{key}`, so a proxy's copies showed a hidden account until `s-maxage`. Found while fixing the thread body, which wrote a hidden account's key (0128 A12); James asked for the gap to be closed on 2026-12-25, having been shown this as the recommended way, and the particulars are Claude's. The purge is coarse, every public answer of the tenant, for an action that is rare, which is the trade A36 makes for a namespace. L1 needs nothing more: a thread's entry, which holds its posts' authors as a reader is shown them, is keyed by the tenant's L0 epoch, which every ACL moves (A39), and a diff's holds the key and takes the shown form per request. Not reached, and left to `s-maxage`: another tenant's kept answers that show the account through a shared record (0128 A9), since one tenant's restriction would otherwise drop every tenant's answers, which A37 refuses for a shared row; and an ACL in the instance's own partition queues the instance's tag as every other target there does, which no tenant's answer carries. Chapter text: 03 §9.6.

Replaced text: 03 §9.6, the clause that an actor's ACL bumps nothing since what shows an actor's name is served uncached.

### A51. A hiding purges what derived from its target, and one for privacy the tenant's answers

- **Date:** 2026-12-29
- **Source:** Direct: Claude, while building the fixes of the 2026-12-29 review of 0126, 2026-12-29; unconfirmed
- **Change:** amends §5
- **Summary:** A `read` restriction bumps and tags, beside its target, the entities whose public form held something of it, the target of an inverse rule and the members of its cluster; and a confidential restriction, or a suppression, queues the tenant's tag beside the target's. A37 had a restriction on an entity bump and tag that entity alone, and gave the tenant's tag to the targets whose answers carry no narrower one. An ordinary deletion or hiding still leaves the tenant's tag alone, and so leaves another subject's answer that shows the hidden label to its `s-maxage`, and a list to its own. Decided in 0126 A49 and A53. Chapter text: 03 §9.6; 03 §12.4.

Replaced text: 03 §12.4.

### A52. An erasure moves the L0 epoch

- **Date:** 2026-12-29
- **Source:** Direct: Claude, while building the fixes of the 2026-12-29 review of 0126, 2026-12-29; unconfirmed
- **Change:** amends §2; extends §10
- **Summary:** An erasure moves the tenant's L0 epoch in its own unit of work, and a mirror's takedown every tenant's, where A39 had only an ACL record and a reset move it. What L0 holds under the epoch says nothing an erasure takes. Two other things name the epoch, and both could answer with what was erased: the version `ETag` of A40, which a process answered `304` for five seconds after an erasure, from the versions it held; and the L1 keys of values that hold more than their key names, to which the suggestion lists now belong (0119 A16, A17). An erasure in a partition no export reads (a login, a sign-in method) moves nothing, as it moves no export epoch (0126 A30). The cost is that the tenant's ACLs and sets are read again, its kept threads, listings and suggestions are made again, and each `ETag` of its entities is answered in full once; an erasure is rare. The epoch's row is written after the rows of the erased subjects, the order in which an ACL's record writes the same rows. The column, its backup and its restore are as they were. Decided for 0126 Q10 and Q17 (0126 A55, A56). Chapter text: 03 §9.3, §9.6 step 1, §12.2.

Replaced text: 03 §12.2.

### A53. A change of the lists of hosts moves the L0 epoch and queues the tenant's tag

- **Date:** 2027-01-01
- **Source:** Direct: Claude, while building the lists of SCA-271, 2027-01-01; unconfirmed
- **Change:** extends §5, §10
- **Summary:** A change of the hosts an item may link to (0026 §3) is a setting that changes what every answer about an entity says, and no record names the entities. Each tenant whose lists changed has its L0 epoch moved, which the version `ETag`s hash and under which the lists themselves are held, and its tag queued with a new reason, `setting`. Every public answer of the tenant leaves the proxies, and is fetched again when next asked for; the other choice was to queue a tag for each entity that links to the host, which may be millions. A change of the farm's list does this to every tenant. L1 keeps an entity before the lists are applied, so nothing in it is dropped. Chapter text: 03 §9.6, §12.2.

Replaced text: none.

### A54. A change of a tenant's site aliases moves its L0 epoch and queues its tag

- **Date:** 2027-01-01
- **Source:** Direct: Claude, while building the site aliases of SCA-271, 2027-01-01; unconfirmed
- **Change:** extends §5, §10
- **Summary:** A tenant's own site aliases (0026 A21) are applied when an entity is read, with the lists of hosts and after L1, so a change of them is a change of what every answer about an entity says, and is treated as a change of the lists is (A53): the tenant's L0 epoch moves and its tag is queued with the reason `setting`. L0 holds the aliases beside the lists. Chapter text: 03 §9.6, §12.2.

Replaced text: none.

### A55. `wbsearchentities` finds an entity by its ID

- **Date:** 2027-01-02
- **Source:** Direct: Claude, while building the search for a merged ID, 2027-01-02; unconfirmed
- **Change:** extends §7, §8
- **Summary:** A text that is an entity's ID, or whose last word is, finds that entity of the `type` asked for, as Wikibase's does, before the entities whose label or alias begins with the text. §7 left an ID to the title resolver, which serves the site's search box; a client of `wbsearchentities` has no other call, and one of Wikibase's documented examples is a search for an ID. The hit has `match.type` `entityId` and no language. Any member of a cluster finds it, as at every entry point (0004 A27). Two differences from Wikibase, which reads the last word of any text: the last word of an address is not read, because the `Q42` of a Wikidata address is not this wiki's; and a Domain's bare key is not an ID here (0017 §1). `list=search` is as it was. Chapter text: 03 §11.2, §11.6. Replaced text: 03 §11.2.
