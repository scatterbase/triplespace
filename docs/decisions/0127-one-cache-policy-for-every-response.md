# 0127. One cache policy for every response

- **Status:** Accepted
- **Date:** 2026-12-18
- **Updated:** 2026-12-26 (A10)
- **Author:** James Hare / Claude Opus
- **Uses:** [0039](0039-files-and-media.md), [0056](0056-security-model.md), [0057](0057-web-tier.md), [0118](0118-enforcement-below-the-handler.md)

## Context

03 §10 and §12.4 state the rules a cached response follows: only a response with empty visibility is public; every anonymous response carries a tag for each entity and page it is about and its tenant's; a page's tags are the union of its inputs'; every L1 key whose value turns on what the reader may read carries a `{vis}` segment. Nothing in the code holds those rules. Each route decides its own caching:

- **Six places decide public or private, and build `Cache-Control`:** the `Class` of `triplespace-api-action`'s `http_cache.rs`, about 25 REST handlers that call `Class::Public.permitted` themselves, the site's `caching()` in `triplespace-ui-kit`'s `pages.rs`, and literal strings in `media.rs`, `dumps.rs`, `credential.rs` and the site's static files. About 60 literal `Cache-Control` values are in `src`.
- **The Action API's context starts public** (`cache_class: Class::Public` in `api.rs`), and a module that should be private has to say so.
- **A public response may carry no tag at all.** `respond_tagged` accepts `Class::Public` with an empty list, about ten REST reads do so, and a site page with no inputs is public with no tag. `tenant:` is added afterwards by a layer that inspects the header's text; `page:` is added by no layer.
- **Tags are strings.** Three helpers exist (`page_tag`, `tenant_tag`, `listed_page_tags`); the rest are about twenty `format!` calls across the response side and the purge side, which do not agree. Media responses carry `blob:{scope}:{h}` and `file:{tenant}:{page}`; no purge producer queues either, and the moderation path queues `blob:{takedown id}`, another format. The L1 consumer maps a `blob:` tag to nothing, where 03 §9.6 maps it to `fi:`.
- **L1 keys are strings,** composed by hand in seven builders; the generation and the `{vis}` segment are fetched by each caller and passed in.

The daily reviews found the result several times:

- The `d:` key did not name its entity, so a diff was served under another entity's address (D1, PR 491; 0119 A10).
- `meta=userinfo` was cached public, because the context started public (D3, PR 491).
- The embedded site's pages ignored `cache.s_maxage`, because the site built its own string (D5, PR 494; 0014 A48), and the rule that applies it was then copied into the site (review of 2026-12-16, PR 498).
- A promised escaping of key segments was not done, and two hashes were used for them (D7, D8, PR 494; 0119 A11).
- Media responses were cached for 30 days with tags no purge names, so a hidden, deleted or restricted file stays at the proxy (review of 2026-12-18; fixed by hand in PR 530; 0039 A24).

### Direction

James's question, after the daily review of 2026-12-18: **"Are there architectural changes you would make that would prevent these kinds of leaks and gaps?"** To the four changes proposed in reply, of which this is the second: **"Draft the ADRs"**.

## Decision

### 1. A response's caching is a value built from its subjects (extends 0014 §6)

*Current text: [03](../architecture/03-storage-caches-and-search.md) §10.1, §10.4.*

### 2. One tag vocabulary for responses and purges (extends 0014 §5)

*Current text: [03](../architecture/03-storage-caches-and-search.md) §10.5, §12.4.*

### 3. L1 keys are built by type (extends 0119 §6)

*Current text: [03](../architecture/03-storage-caches-and-search.md) §9.4, §9.12.*

## Alternatives considered

- **A test that every public response carries `page:` or `entity:` and `tenant:`.** Catches the media case at run time, for the routes a test requests, and not D1, D3, D7 or D8, which are about keys and defaults. The type makes each of those unwritable rather than untested.
- **Private by default, with no type.** Changing the Action API's starting class would have prevented D3 alone; the tags and keys would still be strings.

## Consequences

- **A public response without a purgeable subject cannot be written,** except through the one constructor that says why, held to the default `s-maxage`.
- **A response's tags and its subject's purge are the same function,** so a format drift such as `blob:{scope}:{h}` against `blob:{takedown id}` does not compile, and a tag no purge produces is a test failure.
- **A key that turns on the reader cannot be built without the reader's `{vis}`,** and an entity's key without its ID.
- **Each finding listed above becomes a compile error or a failing test.** A purge that an erasure never queues for a subject it did not know it touched (D9, the talk pages of 2026-12-18) is not a misbuilt tag, and is [0126](0126-every-store-says-how-erasure-and-hiding-reach-it.md)'s to find.
- **Cost.** Mechanical but wide: about 25 REST handlers, the six places that build a header, about twenty `format!` tags and seven key builders move onto the types. No route changes what it serves. The check's list of remaining literal sites, like `sql-remaining.toml`, lets the move land in pieces.
- **PR 530, now merged, fits without change.** Its tags for media (`record:`, `page:`, `tenant:`) become what `CachePolicy::immutable` derives from a file version's subject, and its `bump_record_subject` fallback becomes that subject's purge.

## Open questions

- **Q1. Whether an answer about no one target stays public.** Lists, the settings, the version and the registries carry the tenant's tag alone today (03 §12.4). The draft keeps them public through `tenant_wide`, held to the default `s-maxage` whatever `cache.s_maxage` says, since no purge of one target reaches them. The alternative makes them private, which costs every anonymous list a trip to the API.

## References

- The daily reviews of 2026-12-16 to 2026-12-18; findings D1 to D9 of the first pass; PRs 491, 494, 498, 530.

## Amendment log

### A1. The policy and tag types and the check, before any route uses them

- **Date:** 2026-12-22
- **Source:** Direct: Claude, while building 0127 §1 and §2, 2026-12-22; unconfirmed
- **Change:** extends §1, §2
- **Summary:** `CachePolicy`, `Cacheable`, `Tag` and `Subject` are built in `triplespace-cache-control`, `cargo xtask cache` holds hand-written caching headers to a list that only shrinks, and the erasure and moderation projections write their tags through `Tag`. Five calls were made. `triplespace-projections` now depends on `triplespace-cache-control`, which the section's rule that every producer of the purge queue queues `Tag` values needs and the ADR had no Crates section for. A subject's tags leave out its tenant's, which the policy adds to a response, so that a purge of one page does not lapse every answer of its tenant. The check also counts a literal beginning `private, no-cache` or `private, no-store`, and skips a file's unit tests. `Cacheable::test` takes the five facts of 03 §10.1 as a value, since the crate is pure and knows no request type. And `public` returns nothing for an empty set of subjects rather than taking a non-empty type. Left open for the change that moves the routes: three header forms with no constructor (the Action API's stable answer, a credential document's `public, no-cache`, a dump listing's five minutes), and three kinds of purge tag with no variant (`statement:`, `property:`, a takedown's `blob:{id}`). Chapter text: 03 §10.4, §10.5; 22 §2.1.

Replaced text: 03 §10.4, §10.5.

### A2. The L1 purge reads a tag by its type

- **Date:** 2026-12-22
- **Source:** Direct: Claude, while building 0127 §3, 2026-12-22; unconfirmed
- **Change:** extends §3
- **Summary:** The mapping from a purge tag to the L1 keys it deletes is a match on every variant of `Tag`, with no catch-all arm, in `triplespace-cache`; the key builders it is to be derived from are not built, so the match still writes the prefixes. Two calls were made. `triplespace-cache` now depends on `triplespace-cache-control`, an edge the ADR's rule needs and does not list. And a row of the purge queue that does not read as a `Tag` deletes nothing, which is what the match on its text did for a prefix it did not know, but is now also true of a known prefix with a malformed rest, such as a page's tag whose ID is not a number. Chapter text: 03 §9.12; 22 §2.1.

Replaced text: 03 §9.12.

### A3. The one writer, with the private and unstorable answers on it

- **Date:** 2026-12-22
- **Source:** Direct: Claude, while building 0127 §1, 2026-12-22; unconfirmed
- **Change:** extends §1
- **Summary:** `CachePolicy::write` writes a policy on a response's headers, and every answer that was written `private, no-cache` or `private, no-store` by hand is written by it; no public answer is yet, and the check's list falls from 47 literals in 23 files to 22 in 9. Four calls were made. The writer takes a header map, so `triplespace-cache-control`, which had no dependency, takes the `http` crate for its header types; the alternative, a list of names and values that each stack inserts, leaves a writing function in the API crates and another in the site's. `Vary` is the policy's only for an answer a shared cache keeps for a short time, and only where the response has none: A1 gave it to a private answer too, but the answers moved here wrote none, or one on a `404` alone, and a site's page varies by `Cookie, Accept-Language` where the policy holds the API's `Accept, Accept-Language`, so the writer leaves a `Vary` that is there. Which `Vary` a surface's public answer carries is therefore still said by the surface, and is for the change that moves the public answers to settle. The writer is given the default `s-maxage` and the layers that put a deployment's in its place are left, since only a public answer has one. And a bare `no-store` is not moved: twelve places write it with the header's constant, where the check does not see it, and `no_store` would make each `private, no-store`, which 03 §10.1 already gives the health check that writes the bare form. Left open: which of the two forms an unstorable answer takes, and the site's own files, which have two forms and no constructor. Chapter text: 03 §10.1, §10.4; 22 §2.1.

Replaced text: 03 §10.1, §10.4.

### A4. Responses name subjects, and the purge queue has one writer

- **Date:** 2026-12-23
- **Source:** Direct: Claude, while building 0127 §2, 2026-12-23; unconfirmed
- **Change:** extends §2
- **Summary:** A response names typed subjects and carries their tags, the purge queue has one writer that takes `Tag` values, and a test over a page, an entity, a record and a file version checks that hiding and erasing each queue every tag its public answers carry. Five calls were made. The three kinds of tag the queue held and no variant named (`statement:{GUID}`, `property:{ID}` and a takedown's `blob:{takedown ID}`) get variants and stay, since 03 §9.6 has a restriction queue its target's own tag and a hook may match on it; no response carries them and L1 deletes nothing by them. A subject is a page, an entity, a record or a file version, and any other target of a restriction queues its own tag beside those of the subjects it changes. Hiding or erasing a file version queues all four of its tags, where the hash's was queued only by an erasure that took the last reference and the file's by nothing, so the file's other versions and other files of the same bytes are fetched again, and the hash reaches the purge queue whenever a version that names it is hidden or erased (0126 Q4). A feed's public answer loses the tag `activity`, which no variant named and nothing purged: a history, a talk page's feed and a title's log name their page or entity, a page's now too, and a feed of no one subject carries its tenant's tag alone, as 03 §12.4 had a list do. And the site's client reads a response's `Cache-Tag` by the type, for which `triplespace-client` depends on `triplespace-cache-control`, a new edge of the crate map to a pure crate that `triplespace-ui-kit` already used; an answer with a tag of no known kind counts as not public, so that a page drawn from it is kept by no proxy, since dropping the tag would leave a kept page that its purge never reaches. Chapter text: 03 §10.5, §12.4; 12 §4.4, §5.3.

Replaced text: 03 §10.5, §12.4.

### A5. Every answer is written by the one writer

- **Date:** 2026-12-24
- **Source:** Direct: James, design discussion of 2026-12-24
- **Change:** extends §1
- **Summary:** Every caching header is written from a `CachePolicy`, the public answers included, and the list of headers written by hand is empty. Six constructors were added for answers with a keeping of their own, which A3 left for this change to decide: `stable`, a tenant-wide answer clients keep for a minute; `revalidated`, a credential document; `dump`, a dump's file; `asset`, one of the site's own files, which takes no proof; `kept`, bytes the caller's identity opened; and `drawn`, a page of the site, which holds the tags of the answers it is drawn from and no subjects. The API's writer takes the tenant and `cache.s_maxage` from the request, so the layer that added the tenant's tag and replaced the `s-maxage` afterwards is gone; the site's pages are still given the deployment's value by a layer. Four things change for a reader of the headers, each confirmed: an answer about no one target keeps the default `s-maxage` whatever `cache.s_maxage` says, as §1 had it, where the layer used to replace it; the tags are in the order of their text; an answer for no tenant has no tenant's tag; and an answer that said a bare `no-store` says `private, no-store`. Two things are looser than §1 and confirmed as they stand: a route that names no subject is given the reason `Unsaid` by the central writer until it names one, and the proof is attested by the handler's class having passed `Class::permitted`, not derived by the writer from the request. Claude built it and proposed each of these; James confirmed them on the day. Chapter text: 03 §10.1, §10.4.

Replaced text: 03 §10.4, the paragraph As built; 03 §10.1, the sentences on a public answer's `s-maxage` and on how a route says it is cached.

### A6. The store takes a key and nothing else

- **Date:** 2026-12-24
- **Source:** Direct: Claude, while building 0127 §3, 2026-12-24; unconfirmed
- **Change:** extends §3
- **Summary:** An L1 key is a `Key`, built by its family's builder from typed parts, and the store's reads, writes and deletions take a `Key`, so a key composed as a string by its caller does not compile. Six calls were made. A builder exists for each of the seven families that are written (`e:`, `t:`, `prov:`, `d:`, `sug:`, `th:`, `tp:`); the other ten are named in `Family` with what deletes them and get a builder when first written, since a builder nothing calls could not be checked against a use. The purge's mapping is derived by having each family name the kind of tag that deletes it, so a family that has not said does not compile; that a tag finds at least one family, and that every built key matches its tag's pattern, are held by tests. `Vis` and `Generation` have public constructors, because `triplespace-cache` sits below the viewer and the read of versions, so that only they make one rests on the two modules that do and not on the type. A `Ver` type stands beside `Generation` for the version read with it. The keys of 03 §12.3 stay strings, with a deletion of their own. And `triplespace-cache` now depends on `scatter-wikibase-model`, for `EntityId`, and on `sha2`, for `Hashed`. Chapter text: 03 §9.4, §9.12.

Replaced text: 03 §9.12, the paragraph As built; 03 §9.4, the sentence that the builders are not built.

### A7. Hiding a post purges the talk pages that list its thread; the check reads a header's value in any order

- **Date:** 2026-12-24
- **Source:** Direct: Claude, while building 0127 §1 and §2, 2026-12-24; unconfirmed
- **Change:** extends §1, §2
- **Summary:** Four findings of a code review are closed. Hiding a part of a post bumps and tags the talk pages that list or ever listed its thread, as erasing it does, since their listings and histories draw the post; before, only the thread's own tag was queued. `cargo xtask cache` also finds a bare `no-store` or `no-cache`, a value whose directives come in another order (`max-age=60, public`) and one that begins `private,`; a cookie's `Max-Age` is left out, and the two directives the site's client reads from a response are constants of `triplespace-cache-control`. The text that said the deployment's `s-maxage` covers every public answer is corrected to what A5 decided: an answer about no one target is held to 60 seconds whatever is set. And a dump's listing is no longer said to be written by the dump policy, which writes a dump's files alone. Chapter text: 03 §10.4, §10.5, §9.6.

Replaced text: 03 §9.6 step 3, the clause on the API's answers; 03 §10.4, the listing in the dump constructor's bullet.

### A8. An answer about no one target takes the lower of the default and the deployment's `s-maxage`

- **Date:** 2026-12-24
- **Source:** Direct: James, design discussion of 2026-12-24
- **Change:** amends §1
- **Summary:** A list, a feed or another answer about no one target is written with the lower of the default `s-maxage`, 60 seconds, and `cache.s_maxage`, and its `stale-while-revalidate` follows it down. A5 held such an answer to the default whatever was set, so that a deployment that raised the setting for a proxy that purges by tag did not lengthen an answer no purge reaches; that still holds. But a deployment lowers the setting because its proxy cannot purge at all, and for that proxy a list is as stale as any other answer, so the lower value reaches it. A stable answer's `s-maxage` follows the same rule; what clients keep of it is unchanged. Chapter text: 03 §9.6, §10.1, §10.4; 23 §3.6.

Replaced text: 03 §9.6 step 3, §10.1 and §10.4, the clauses that held such an answer to 60 seconds whatever is set; 23 §3.6, the same clause of the `cache.s_maxage` row.

### A9. A tag is written in ASCII, and an answer whose tags cannot be carried or read is not public

- **Date:** 2026-12-25
- **Source:** Direct: Claude, while fixing what a review of the branch found, 2026-12-25; unconfirmed
- **Change:** extends §2
- **Summary:** A tag is written in ASCII: of the text it is made of, every byte outside printable ASCII, and a space, a comma and a percent sign, is written `%XX`, and `Tag::parse` decodes it. The site's client counts an answer as not public where a `Cache-Tag` line is not text, and reads every line of the header. A review of the branch found that a tag of a keyed ID with a letter outside ASCII, such as `entity:keyword:café`, was written raw: the client could not read the header as text, read it as an answer with no tags, and left the page public with none of its inputs' tags, against A4; and a tag whose ID held a comma or a space was split by every reader of the list, so its purge matched nothing. James agreed to both changes as proposed on 2026-12-25; the particulars are Claude's. Which bytes are escaped: those three and everything outside printable ASCII, so that every minted ID, and every tag written until now that could be read, keeps its spelling. A percent sign that begins no escape names no tag. Any other byte that would have been escaped and is not reads as itself, so a row the purge queue has held since before the change is read as it was written, unless its ID holds a percent sign, which only a notation's text can: L1's reader then reads another ID or none, and deletes nothing of that entity's for the row. A proxy's copy made before the change under a raw tag of an ID with any of these bytes is not reached by a purge queued after it, and lapses with its `s-maxage`. And the writer makes an answer private where its `Cache-Tag` is no header value, where it left the answer public with no tags; no tag of the type is such a value now. The alternative, the client's change alone, was not taken: a page about such an entity would never be kept by a proxy, and the comma and the space would still split. Chapter text: 03 §10.5.

### A10. A life that rests on a purge is given only where a purge address is set

- **Date:** 2026-12-26
- **Source:** Direct: James, design discussion of 2026-12-25
- **Change:** amends §1
- **Summary:** Media bytes, and a dump's file asked for by its dump's name, are kept long by a proxy only where the deployment sets a purge address (`purge.url`); without one a proxy keeps them the deployment's `s-maxage`, as it does any other answer. A browser keeps either a day, which no purge reaches and is accepted. James decided this on 2026-12-25 (recorded in 0126 A20) and it is built here. Before it media was sent with thirty days at a proxy whether or not anything purged it, and a named dump file as immutable for a year at proxy and browser alike, so a withdrawn dump or erased bytes could be served long after. As built: the policy's writer takes a `Proxy`, the `s-maxage` and whether purges are sent, which the server sets from `purge.url`; a dump's policy takes the dump's name, for its tag (0118 A28); and the site's own files with a hash in their name keep their year, since nothing withdraws them. A deployment whose proxy is purged by an operator's script reading `GET /purges`, with no `purge.url`, gets the short life: the server cannot know of the script. Chapter text: 03 §9.6, §9.9, §10.4; 12 §4.4.

Replaced text: 03 §10.4, the bullets for `immutable` and `dump`; 12 §4.4, the first sentence on a public version's `Cache-Control`.
