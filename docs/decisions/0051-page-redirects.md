# 0051. Page redirects

- **Status:** Proposed
- **Date:** 2026-10-01
- **Updated:** 2026-12-06 (A11)
- **Author:** James Hare / Claude Fable
- **Uses:** [0004](0004-identity-clusters-and-equivalence.md), [0011](0011-logs.md), [0023](0023-moderation.md), [0041](0041-content-models.md), [0042](0042-template-expansion-and-parsoid.md), [MediaWiki API contract](../api/mediawiki-compat.md)

## Context

[0008](0008-namespaces-and-document-pages.md) Q8 left page redirects open: whether document pages may be redirects, and whether a move leaves one. Nothing on the roadmap needed them until now. Librarybase's project pages are few and rarely renamed, and an entity has aliases instead: a `redirect` record in the local or a mirror graph retires an ID in favour of another, and the title resolver follows it to the canonical ID ([0002](0002-source-graphs-and-mass-ingest.md) §8.2, [0004](0004-identity-clusters-and-equivalence.md) §4). That machinery is for IDs, not titles, and it is not what MediaWiki means by a redirect.

Mirroring and forking Wikipedia articles ([0052](0052-page-repositories-and-title-inheritance.md), [0053](0053-mirrored-pages.md), [0054](0054-forking-a-mirrored-page.md)) needs MediaWiki's redirects. An English Wikipedia article has on average more than one redirect to it, and a popular one has dozens: alternative spellings, former titles, the names of sections that were once articles. Links in article text go through them as a matter of course. A reader who follows a link from a mirrored page to `Heart attack` has to arrive at `Myocardial infarction`, on the local fork if there is one. Without redirects a mirror is full of dead ends, and a fork of a page cannot keep the links that point at its old names.

MediaWiki's design is simple and clients depend on its details: a redirect is a page whose text begins with `#REDIRECT [[Target]]`, the `redirect` table caches the target, page views follow one hop and say so, `action=query&redirects` resolves them, moves leave one behind, and three maintenance reports list them. [0047](0047-special-pages.md) §10 deferred those reports on this question.

James's direction, from the design discussion of 2026-10-01, was for the mirroring and forking goal as a whole; redirects are the first thing it needs that no ADR had settled.

## Decision

### 1. A redirect is a wikitext page whose text says so (settles 0008 Q8)

*Current text: [10](../architecture/10-pages-and-content-models.md) §2.3.*

### 2. Following a redirect (extends 0008 §3)

*Current text: [10](../architecture/10-pages-and-content-models.md) §2.4.*

### 3. Moves leave a redirect (amends 0008 §4)

*Current text: [10](../architecture/10-pages-and-content-models.md) §2.5, §3.2.*

### 4. Category, File and entity redirects (settles 0038 Q5; extends 0039 §1)

*Current text: [10](../architecture/10-pages-and-content-models.md) §2.6.*

### 5. Projection, caches and search (extends 0013 §5.4, 0008 §10 and 0014 §7)

*Current text: [03](../architecture/03-storage-caches-and-search.md) §4.5, §4.7, §5, §6.1, §11.1, §12.1; [16](../architecture/16-logs-feeds-and-notifications.md) §2.3.*

### 6. Reports (extends 0047 §4.4; amends 0047 §10)

*Current text: [21](../architecture/21-special-pages.md) §2.4, §7, §8.*

### 7. API (extends 0012 §4)

*Current text: [18](../architecture/18-api.md) §2.3, §3.1, §3.2, §3.3, §3.4.*

### 8. Permissions (extends 0016 §2)

*Current text: [09](../architecture/09-security-and-moderation.md) §2.2, §8.7.*

### 9. Filters and feeds (extends 0030 §2)

*Current text: [09](../architecture/09-security-and-moderation.md) §7.2; [16](../architecture/16-logs-feeds-and-notifications.md) §4.2.*

## Alternatives considered

- **A `redirect` page operation**, a record of its own as entities have. Rejected: MediaWiki clients write redirects by saving text, and a bot that saves `#REDIRECT [[X]]` through `action=edit` must produce one. Reading it from the text keeps that contract with nothing to reconcile, which is the rule [0038](0038-page-metadata-and-categories.md) §3 gives categories.
- **An HTTP 301 for a followed view**, as forwarding namespaces answer. Rejected: MediaWiki answers 200 with the notice, readers expect the notice, and a redirect page is editable content that a 301 would hide.
- **Following redirect chains to their end.** Rejected: MediaWiki follows one hop, its reports assume one hop, and a chain of hops is a loop risk for no benefit over fixing double redirects.
- **Redirects in markdown** (a first line `→ [[Target]]`, say). Rejected: it would invent a convention, and markdown pages that want to point elsewhere can link.

## Consequences

- **Wikipedia's link graph works here.** Links through redirects land where they should, on local pages and on inherited ones alike, and a fork keeps the names that point at it.
- **Moves are two records, not one.** The moved page's history is unchanged; the redirect is a separate page that can be edited, deleted or pointed elsewhere, as on MediaWiki.
- **Clients that handle redirects on MediaWiki handle them here.** `redirects`, `prop=info`'s flag, `allredirects`, `apfilterredir` and `noredirect` all have MediaWiki's meaning.
- **The title resolver does one more read** for every `pages` title it resolves, against an indexed table.
- **Category redirects do not move members.** That is MediaWiki's behaviour, and a mapping's make-it-real job is the native way to retire a category.
- **User renames still break old links.** 0008 §6 stands; nothing here changes the erasability argument.

## Open questions

- **Q1. `$wgFixDoubleRedirects`.** Whether a move should offer to retarget the redirects that pointed at the old title, as MediaWiki's job does when that setting is on.
- **Q2. Soft redirects as data.** Whether `{{R from …}}` categorisation on Wikipedia redirects should map to page statements through category mappings, so a fork can query its redirect types.
- **Q3. Section redirects and anchors.** Whether a redirect whose fragment names a section that no longer exists should be reported, which needs section anchors in a projection.
- **Q4. Redirect pages in search as documents.** Whether a tenant may choose to index redirect pages themselves, for wikis that put content on them.

## References

- [Help:Redirects](https://www.mediawiki.org/wiki/Help:Redirects) and [Manual:Redirect table](https://www.mediawiki.org/wiki/Manual:Redirect_table)
- [API:Redirects](https://www.mediawiki.org/wiki/API:Redirects), [API:Allredirects](https://www.mediawiki.org/wiki/API:Allredirects) and [API:Move](https://www.mediawiki.org/wiki/API:Move)
- MediaWiki core 1.43: `MovePage` (`delete-redirect`, `move-subpages`, `suppressredirect`), `RedirectLookup`, `WikitextContentHandler::getRedirectTarget`
- [Wikipedia:Redirect](https://en.wikipedia.org/wiki/Wikipedia:Redirect) and [Wikipedia:Categorizing redirects](https://en.wikipedia.org/wiki/Wikipedia:Categorizing_redirects) (`{{R from …}}`)
- CirrusSearch's `redirect` field, for §5

## Amendment log

### A1. A redirect is followed only to a readable target

- **Date:** 2026-10-01
- **Source:** 0056 §6
- **Change:** extends §2
- **Summary:** Following requires `read` on the target; otherwise the redirect page is served as itself, with the target a red link.

### A2. Redirect-capable namespaces come from the namespace catalogue

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** corrects §1
- **Summary:** §1's own list of the namespaces that may hold redirects is replaced by a reference to the namespace catalogue ([chapter 10 §1.4](../architecture/10-pages-and-content-models.md)): any namespace the catalogue lists with `wikitext` among its models may hold redirects, which includes the `/doc` pages of Module, Table, Scope and Query. The list ended with Table and omitted Scope and Query. (PENDING E15)

Replaced text: §1 of this ADR.

### A3. A move without a redirect is `move/move` with `noredirect`

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** corrects §3
- **Summary:** A move that leaves no redirect is logged as `move/move` with `noredirect: true` in its parameters (MediaWiki's `suppressredirect`); `move/move_redir` keeps MediaWiki's meaning, a move onto an existing redirect. The ledger row names §5, but the text it corrects is in §3, which is the section this entry names; §5 says nothing about the event. (PENDING E28)

Replaced text: §3 of this ADR.

### A4. The redirect reports are index-backed

- **Date:** 2026-10-09
- **Source:** Direct: James, design discussion of 2026-10-09
- **Change:** corrects §6
- **Summary:** The four redirect reports are index-backed and live: their backing is the `index` row of 0047 §4.3, a keyset-paged query over `view.redirect` and its indexes, with no rows of their own, not a `projection` report. (PENDING F22)

Replaced text: §6 of this ADR.

### A5. Current text relocated to the architecture chapters

- **Date:** 2026-10-09
- **Source:** 0050 §14
- **Change:** relocates §1–§9

### A6. A redirect is left only where the old title may hold `wikitext`

- **Date:** 2026-10-09
- **Source:** Direct: James, design review of 2026-10-09
- **Change:** corrects §3
- **Summary:** A move leaves a redirect only where the old title may hold `wikitext`, since only a `wikitext` page can be a redirect (§1): in namespace 0, User, Project, File, Template and Category, and at the `/doc` titles of Module, Table, Query and Scope. Where the old title cannot hold `wikitext` (a Table page moved to another Table title, a Scope, a Query, a Module's code page, a sprint subpage) the move behaves as `noredirect` without needing `suppressredirect`, and the `move/move` event says so with `noredirect: true`. The ledger names §2, but the text it corrects is §3's, which this entry names; §2 says nothing about moves. Chapter text: 10 §2.5. (REVIEW G43)

Replaced text: 10 §2.5.

### A7. The move record names the redirect it left

- **Date:** 2026-10-24
- **Source:** Direct: James, design discussion of 2026-10-24
- **Change:** amends §3
- **Summary:** A `move` record carries, beside the new title, the page ID of the redirect the move left at the old title, when it left one; the ID is minted before the move record is appended, and the redirect's `create` that follows in the same transaction takes it. The move's `move/move` event is projected from the move record alone, so without the field it could not say whether a redirect was left or which page it is (16 §2.3 asks for both): the alternatives were a projection that patches the move's row when the redirect's `create` arrives next, or a per-row lookup at read time, and both make a fact of the log recoverable only by reconstructing the transaction, and lose it if the `create` is erased. A `move` record without the field, every one written before this entry included, left no redirect. The old title in the event is read from the page's own history, the latest `create` or `move` before the record, rather than stored. Folded into 10 §2.5 and the record table of 10 §3.2.

Replaced text: 10 §2.5.

Replaced text: 10 §3.2.

### A8. `action=move`: the calls made building it

- **Date:** 2026-10-30
- **Source:** Direct: Claude, while building `action=move`, 2026-10-24; unconfirmed
- **Change:** extends §3
- **Summary:** Logged from the working notes on their retirement (0099 §5, 24 §15); each call stands as decided until James confirms or overturns it, and the chapter text that states it is folded on confirmation where it is not already there. The calls:
  - The old title in the event is read from the page's own history, not stored in the record; it is `ts-from-ns`/`ts-from-title` beside MediaWiki's `target_ns`/`target_title`, and the event's `title` is the old title; `noredirect: true` and `suppressredirect: true` are both set when no redirect is left.
  - `move/move_redir` is not emitted: a move over a one-revision redirect deletes the redirect (its own `delete/delete`) and logs the move as `move/move`.
  - Rights checked: `move` and `edit` at the source, `createpage` and `edit` at the destination, plus `movefile`, `move-rootuserpages`, `move-categorypages`, `suppressredirect`, `move-subpages`, `delete-redirect`; the redirect's `create` at the old title is not separately checked for `createpage`.
  - Where a redirect may be left: the namespace's default model is `wikitext`, or it allows `wikitext` and the title ends in `/doc` (the `/doc` rule is hard-coded until `scatter-titles` parses `default_model_rules`).
  - Which pages move: any page whose model is a directly edited text model, to a namespace that allows that model; entities, threads, boards and talk pages are `immobilenamespace`.
  - `movetalk` answers `talkmove-error-code: ts-talk-follows` rather than silently.
  - `GET /activity?kind=log` includes the records that are also log events, as `list=logevents` already did.
  - `Special:MovePage/{title}` is the form; the redirect checkbox appears only to `suppressredirect` holders, the subpages box only to `move-subpages` holders.

### A9. A destination the mover may not read answers as a reserved title

- **Date:** 2026-12-06
- **Source:** Direct: James, 2026-12-06, choosing the first of the options set out for SCA-673
- **Change:** extends §3
- **Summary:** `action=move` answered `articleexists` for any occupied destination, which told a mover that a page confidential to others exists at that title. Where the occupant is a page the mover may not read, the refusal is `ts-restricted-title`, as `action=edit` gives at such a title and as a reservation gives (09 §4.8, §5.3); those who may read the occupant are still told `articleexists`. Chapter text: 10 §2.5.

### A10. A move over a redirect is logged as `move/move_redir`, and its record names what it displaced

- **Date:** 2026-12-06
- **Source:** Direct: Claude, while building `move/move_redir` (SCA-674), 2026-12-06; unconfirmed
- **Change:** extends §3, §5
- **Summary:** The log-event catalogue lists `move/move_redir` (16 §2.3), and A8 recorded that it was not emitted: a move over a one-revision redirect was logged as `move/move`. It is now emitted, which overturns that call of A8. The calls: the `move` record carries `displaced`, the page ID of the redirect it displaced, beside `redirect` (A7), because the projection sees one record at a time and the deletion is a record of another partition; the event's parameters carry it as `ts-displaced`; the redirect's own deletion stays a `delete/delete` event, not MediaWiki's `delete/delete_redir`; records written before the field existed stay `move/move`; and a job revert that moves a page back over the redirect its move left writes no `displaced`, since the revert deletes that redirect as a step of its own. Chapter text: 10 §2.5.

### A11. A move is found in the log under the title it left, too

- **Date:** 2026-12-06
- **Source:** Direct: James, 2026-12-06, on finding that `list=logevents&letitle=` with a moved page's old title found no move
- **Change:** extends §5
- **Summary:** The move's event is a row of the moved page, so `letitle` found it only under the page's new title, where MediaWiki files it under the old one and Pywikibot looks there. `letitle` now answers, beside the rows of the page that has the title (or the newest deleted one that had it), every move whose old title it is, matched on the event's `ts-from-title`; a title no page has and nothing was moved from still finds nothing. Nothing stored changes, and the site's own log pages are as they were. Chapter text: 10 §2.5.

