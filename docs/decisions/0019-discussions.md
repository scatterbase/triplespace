# 0019. Discussions

- **Status:** Proposed
- **Date:** 2026-09-27
- **Updated:** 2027-01-01 (A46)
- **Author:** James Hare / Claude Fable
- **Uses:** [0006](0006-log-integrity-and-erasure.md), [0007](0007-actor-identity.md), [0018](0018-tenants.md), [0022](0022-federation.md)

## Context

[0008](0008-namespaces-and-document-pages.md) §2 reserved a talk namespace beside every subject namespace and left discussions to their own ADR. This is that ADR.

The design principle of 0008 is that a namespace's kind says what a page is made of. `Item:` and `Property:` are composite views over the resolved graph; `Project:` and `User:` are blobs of stored text. A talk page is a third thing: **a composite view over threads**. Each thread is its own page with its own history. A post refers to the post it answers. A thread is attached to one talk page and can be moved to another. The talk page's history is the histories of its threads, presented as one.

MediaWiki has tried this shape twice. **LiquidThreads** put each thread in a `Thread:` namespace and moved threads between talk pages. **Flow** (Structured Discussions) put each topic on a `Topic:` page, made the talk page a board of topics, and let topics move between boards. Both are gone, and the reasons are design inputs here: topics had opaque UUID titles and URLs nobody could cite; the board's history was hard to read; watching a board and watching a topic did not compose; and because the content was not text, the rest of the wiki's tooling (history, diffs, contributions, backlinks, search) treated it as foreign. **DiscussionTools**, which is what Wikimedia wikis use now, keeps talk pages as wikitext and overlays structure by parsing signatures and indentation. That is not available here: Triplespace has no wikitext parser beyond the subset of 0008 §8, and it does not want its discussions to depend on `~~~~`.

Two goals from the earlier ADRs constrain the design. Every unit of contribution has to be a record with a global revision ID ([0015](0015-record-format-and-partition-registry.md) §2), so that history, contributions, recent changes, diffs, permalinks, hiding and erasure all work without anything new. And the instance loads *data*, not the discussion behind it: foreign talk pages are never mirrored.

[0011](0011-logs.md) §8 already types local log events with Activity Streams 2.0. Posts and threads are described with the same vocabulary.

## Decision

### 1. A thread is a page; a post is a record

*Current text: [14](../architecture/14-discussions.md) §1.1, §1.2, §3.6.*

### 2. Talk pages are composite; attachment is by identifier (amends 0008 §2)

*Current text: [14](../architecture/14-discussions.md) §1.3, §3.5.*

### 3. The `Thread` namespace and thread titles (extends 0008 §1 and §3)

*Current text: [14](../architecture/14-discussions.md) §1.4.*

### 4. The record: four parts (amends 0015 §1)

*Current text: [14](../architecture/14-discussions.md) §1.5, §3.6, §4.2.*

### 5. Text: markdown, mentions and links (extends 0008 §5, §8 and §10)

*Current text: [14](../architecture/14-discussions.md) §1.6.*

### 6. Status and visibility

*Current text: [14](../architecture/14-discussions.md) §2.1, §2.2, §2.3, §2.4.*

### 7. History, activity, logs and RDF (extends 0001 §1 and §6, 0011 §6.1 and §8)

*Current text: [16](../architecture/16-logs-feeds-and-notifications.md) §2.3, §6.1, §6.3.*

### 8. Rendering and the UI (extends 0010)

*Current text: [19](../architecture/19-site-ui.md) §6.1.*

### 9. API (extends 0012 §4 and §5)

*Current text: [18](../architecture/18-api.md) §2.1, §2.3, §2.4, §3.2.*

### 10. The Activity Streams profile

*Current text: [16](../architecture/16-logs-feeds-and-notifications.md) §6.2.*

### 11. Storage, caches and search (extends 0013 §5 and 0014)

*Current text: [03](../architecture/03-storage-caches-and-search.md) §4.8, §5, §6.1, §11.1, §12.1.*

### 12. Permissions (extends 0016 §2; amends 0016 §4)

*Current text: [09](../architecture/09-security-and-moderation.md) §2.2, §4.4, §8.1.*

### 13. Crates (amends 0005 §2)

*Current text: [22](../architecture/22-crates-and-stack.md) §2.1.*

## Consequences

- **A post is a revision, so everything that works on revisions works on posts.** History, diffs, contributions, recent changes, permalinks, hiding, erasure, inclusion proofs and export bundles need no discussion-specific code. This is the property Flow and LiquidThreads lacked.
- **Talk pages are not text.** Bots that edit, archive or template talk pages do not work; `action=edit` tells them so. Existing wikitext talk pages cannot be imported as they are (Q5).
- **The three-part uniformity of 0015 is loosened.** One payload type has four parts. Verification, erasure and the storage schema were already written for *n* parts, so the cost is one sentence and one more `parts` value.
- **Thread names are readable and stable across moves, and renames do not redirect.** A link to a renamed thread breaks, as a link to a renamed user page does. Permalinks by revision or page ID do not.
- **Status is social.** Anyone may mark a thread resolved, and anyone may reopen it, in public, with attribution. The instance decides only what the marks are called and how the UI folds them.
- **No archives, no `/Archive N` subpages, no lost history.** Old threads are collapsed, not moved.
- **Discussion stays local.** A mirrored entity's talk page is this wiki's; it is never fed upstream or to another tenant, and no upstream discussion is fetched.
- **The AS2 vocabulary costs nothing now and keeps federation possible later.**

## Open questions

- **Q1. Namespace numbers.** *Settled by `docs/registry/namespaces.toml`, under the numbering policy of 0008 A6.*
- **Q2. Temporary accounts.** Whether a `temp` account gets a `User talk` page for messages, as MediaWiki gives one. [0021](0021-notifications.md) asks the same of their notifications.
- **Q3. Notifications.** *Settled by [0021](0021-notifications.md) §2.*
- **Q4. DiscussionTools compatibility.** Whether to implement `discussiontoolsedit` and `discussiontoolspageinfo` on these records, and how far Convenient Discussions and similar scripts can be made to work.
- **Q5. Importing existing talk pages.** *Settled by [0054](0054-forking-a-mirrored-page.md) §5.*
- **Q6. Cross-tenant discussion.** *Settled by [0028](0028-tenancy-policy.md) §6.*
- **Q7. Federation.** *Settled by [0022](0022-federation.md) Part B.*
- **Q8. Limits.** *Settled by [0024](0024-subsidiary-accounts.md) §5, as to where they live.*

## References

- [Extension:LiquidThreads](https://www.mediawiki.org/wiki/Extension:LiquidThreads) and [Extension:StructuredDiscussions](https://www.mediawiki.org/wiki/Extension:StructuredDiscussions) (Flow)
- [Extension:DiscussionTools](https://www.mediawiki.org/wiki/Extension:DiscussionTools) and [API:Discussiontoolsedit](https://www.mediawiki.org/wiki/Extension:DiscussionTools/API)
- [Extension default namespaces](https://www.mediawiki.org/wiki/Extension_default_namespaces)
- [Activity Streams 2.0](https://www.w3.org/TR/activitystreams-core/) and the [Activity Vocabulary](https://www.w3.org/TR/activitystreams-vocabulary/)
- [ActivityPub](https://www.w3.org/TR/activitypub/)
- [CommonMark](https://commonmark.org/)

## Amendment log

### A1. Crate table

- **Date:** 2026-09-27
- **Source:** 0005 §2
- **Change:** supersedes §13
- **Summary:** 0005 §2 is the one crate table CI checks, and carries `scatter-threads` and every change this section listed (0005 A15).

Replaced text: §13 of this ADR.

### A2. Watching

- **Date:** 2026-09-27
- **Source:** 0020 §3
- **Change:** extends §8
- **Summary:** Watching a subject watches its talk page and the threads attached to it; a thread can be watched on its own. §8 had been given the sentence in place.

### A3. Notifications

- **Date:** 2026-09-27
- **Source:** 0021 §2
- **Change:** extends §6
- **Summary:** `mention`, `reply`, `talk` and `thread-status` reasons; the `thread-status` notification fires when a thread moves from an open to a closed status. This settled Q3.

### A4. Deletion is an ACL; posts are patrollable

- **Date:** 2026-09-27
- **Source:** 0023 §4, §6
- **Change:** amends §1, §7, §12; extends §9
- **Summary:** `delete` and `undelete` are no longer thread operations. Deleting a thread is a `read` ACL on its page ID, written to the tenant `log` partition, and undeletion retires it; hiding one post is a `record` ACL on that post's record with `parts: [text]`. The `thread` payload type carries `create`, `post`, `edit`, `rename` and `move`, and the sentence below about "any operation on a deleted thread other than `undelete`" reads as "any operation on a deleted thread". Posts and thread operations are patrollable.

Replaced text: §1 of this ADR; §7 of this ADR; §12 of this ADR.

### A5. Visibility as a preference

- **Date:** 2026-09-27
- **Source:** 0027 §1
- **Change:** amends §6
- **Summary:** The visibility rule of §6 is the `threads.visibility` preference.

Replaced text: §6 of this ADR.

### A6. Cross-tenant discussion

- **Date:** 2026-09-27
- **Source:** 0028 §6
- **Change:** extends §2
- **Summary:** A tenant may show, read-only and by policy, a provider tenant's threads about an entity it mirrors. This settled Q6.

### A7. Thread statuses are configuration

- **Date:** 2026-09-27
- **Source:** Direct: James, review of 2026-09-27 (third pass)
- **Change:** amends §6
- **Summary:** Statuses are `config` records of kind `thread-status` in the tenant `config` (0015 §3), each with a label, a **category** (`open` or `closed`) and a display order; the defaults ship in `docs/registry/thread-statuses.toml` and follow the labels of bug trackers and project tools: **Open**, **In progress** and **Blocked** (open), and **Resolved**, **Won't fix**, **Declined** and **Stale** (closed). `rejected` is renamed `declined`. The category, not the name, drives the default visibility rule below (closed threads collapse) and the `thread-status` notification of 0021 §2, which fires when a thread moves from an open to a closed status. `open` is required and cannot be retired.

Replaced text: §6 of this ADR.

### A8. Articles and thread statements

- **Date:** 2026-09-29
- **Source:** 0038 §8–9, §11
- **Change:** amends §5, §7; extends §6
- **Summary:** By section:
  - §5: With articles in the main namespace, `[[Q42]]` links to the main-namespace page titled `Q42`, in markdown as in wikitext. An entity is mentioned with its namespace: `[[Item:Q42]]`, which still renders with the entity's label.
  - §6: Threads carry statements, as document pages do. When the `thread-status` role is bound, a thread's status is also a projected, read-only statement, derived from the latest status-bearing post; this section stays the one place a status is set, and asserting that property on a thread is refused.
  - §7: Except thread statements, which are output in the main graph as page statements are.

Replaced text: §5 of this ADR; §7 of this ADR.

### A9. Content models

- **Date:** 2026-09-30
- **Source:** 0041 §4, §8, §10
- **Change:** amends §2, §3, §9, §11
- **Summary:** By section:
  - §2: The kind `composite` is gone: a talk namespace is a `pages` namespace whose model is `triplespace-talk`, a model whose source is *composite* (no records of its own).
  - §3: The kind `thread` is gone: `Thread` is a `pages` namespace whose model is `triplespace-thread`.
  - §9: `action=edit` on a `Thread:` or talk title is refused with MediaWiki's own `no-direct-editing` (`apierror-no-direct-editing`), because neither model supports direct editing. `ts-structured` is retired.
  - §11: The `content_model` values are the registry IDs `triplespace-thread` and `triplespace-talk`, not `thread` and `talk`.

Replaced text: §2 of this ADR; §3 of this ADR; §9 of this ADR.

### A10. Boards: one home, any number of listings

- **Date:** 2026-10-01
- **Source:** 0049 §2, §5–9, §11–13
- **Change:** amends §1, §2, §3, §7, §8, §12; extends §4, §9, §11
- **Summary:** By section:
  - §1: Two operations join the table: `attach` lists the thread on a further talk page or board, and `detach` removes a listing. Both need a base offset. `create` may carry `also`, further targets listed at creation, and `move` may carry `keep`, which keeps the old home as a listing.
  - §2: A thread has exactly one **home**, the attachment this section describes, and may have **listings** on further talk pages and boards, up to `thread.max_attachments`. "A thread cannot be attached to two pages; cross-posting is a link" is replaced. Only the home encloses the thread, is its `as:context`, and may be a user talk page; listing, composite history and watches treat every attachment alike. A board (0049 §1) is a `page` target whose talk page is itself.
  - §3: `Thread talk` (215) is a `virtual` namespace that forwards to `Thread`: `Thread talk:X` resolves to `Thread:X`. A thread is its own talk page.
  - §4: `also` on `create`; `target` and `talk` on `attach` and `detach`; `keep` on `move`.
  - §7: A talk page's or board's history includes every thread attached to it, home or listing, and the `thread/attach` and `thread/detach` events. A thread's `as:context` is its home, and it carries `scatter:listedOn` for each listing.
  - §8: A talk page lists its threads in the order they were attached to it, which is creation order unless a thread was moved or listed there. A thread shows its home and its listings.
  - §9: `POST /thread/{page ID}/attach` and `/detach`; `also` on `POST /thread` and `keep` on `/move`; `home` and `listings` in `GET /thread/{page ID}`; `home` on each thread of `GET /page/{id}/threads`.
  - §11: `view.thread_attachment` holds every attachment, home or listing, and serves the listing query in place of the `thread_talk` index; `view.thread.talk_page_id` is the home. Boards have `view.talk_page` rows.
  - §12: A talk page encloses the threads whose *home* it is, not those listed on it. `attach` and `detach` need `move` on the thread and `edit` on the target.

Replaced text: §1 of this ADR; §2 of this ADR; §7 of this ADR; §8 of this ADR; §9 of this ADR; §11 of this ADR; §12 of this ADR.

### A11. Converted to the 0050 format

- **Date:** 2026-10-01
- **Source:** 0050 §13
- **Change:** consolidates §1–13
- **Summary:** A1–A10 were folded into the Decision. The open questions were numbered. No decision changed. Before this, A4 (in part), A7, A8, A9 and A10 were eighteen blockquotes, and A2, A3, A5 and A6 were recorded in the header or in other ADRs. The file before conversion is commit `0b26a3a`.

### A12. Talk pages of inherited pages

- **Date:** 2026-10-01
- **Source:** 0052 §7
- **Change:** extends §2
- **Summary:** A page a repository serves has a local talk page on its provider-ranged page ID, as a mirrored entity has one; the fork job moves those threads to the fork's talk page.

### A13. Imported threads: wikitext posts, closed on creation, dated by the import

- **Date:** 2026-10-01
- **Source:** 0054 §5
- **Change:** amends §3, §4, §5, §6
- **Summary:** `status` may appear on `create`; the content part gains `mediaType` (`text/markdown` or `text/x-wiki`, the latter written only by imports and rendered by the wikitext pipeline) and `imported_from`; a thread an import creates takes the date the import supplies for its title; the default statuses gain **Archived** (closed). Q5 settled.

Replaced text: §3 of this ADR; §4 of this ADR; §5 of this ADR; §6 of this ADR.

### A14. Proposal operations

- **Date:** 2026-10-05
- **Source:** 0067 §3
- **Change:** extends §1
- **Summary:** `propose`, `submit` and `withdraw` join the operation table; a `create` may carry `propose`'s fields.

### A15. Followed talk pages and pinned threads

- **Date:** 2026-10-06
- **Source:** 0069 §3, §4, §7
- **Change:** amends §2; extends §1, §4, §8
- **Summary:** "Foreign talk pages are never loaded" is narrowed to mirrored entities: a page repository with `talk = sync` has its talk pages followed, and their sections are shown as foreign threads beside local ones, as are those of a fork that follows upstream. `pin` and `unpin` join the operations; `create` may carry `pinned`; `imported_from` may carry a section's name hash. Talk pages list pinned threads first and merge foreign threads by time.

Replaced text: §2 of this ADR.

### A16. `GET /page/{id}/history` is defined in 0012 §5

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** extends §9
- **Summary:** `GET /page/{id}/history` is defined in 0012 §5's page table, which took it from §7; §9's route table cites that definition and no longer calls the route "Unchanged", since it is this ADR that gave the route its composite behaviour for a talk page ID. (PENDING E36)

### A17. The Comment part on every operation that carries a summary

- **Date:** 2026-10-09
- **Source:** Direct: James, design discussion of 2026-10-09
- **Change:** corrects §4
- **Summary:** The Comment row of §4's parts table lists every operation that carries a summary: `edit`, `rename`, `move`, `attach`, `detach`, `pin`, `unpin`, `propose`, `submit` and `withdraw`; it stays null for `create` and `post`, whose text is the contribution. The row had not been extended when A10, A14 and A15 added the operations. (PENDING F5)

Replaced text: §4 of this ADR.

### A18. `pin` and `unpin` name any attachment

- **Date:** 2026-10-09
- **Source:** Direct: James, design discussion of 2026-10-09
- **Change:** corrects §4
- **Summary:** In §4's content-part table, `target` is a `page` target only for `attach` and `detach`; `pin` and `unpin` name any attachment of the thread, an `actor` target included (0049 §6, 0069 §4). (PENDING F6)

Replaced text: §4 of this ADR.

### A19. A proposal's fields are page metadata set by `propose`

- **Date:** 2026-10-09
- **Source:** Direct: James, design discussion of 2026-10-09
- **Change:** extends §4
- **Summary:** A proposal's kind, destination, base, payload, omitted and flags are **page metadata of the thread page**, set by the `propose` operation's content part and projected to `view.proposal` (0067 §3, 0038 §1); they are not fields of `create`, whose `target` stays the thread's home. The ledger verb is amends, but §4's table never listed those fields on `create` (only A14's Summary said a `create` may carry them), so this entry extends §4 with the `propose` row and contradicts no text of it. (PENDING F7)

### A20. Who may set `declined` on a proposal thread

- **Date:** 2026-10-09
- **Source:** Direct: James, design discussion of 2026-10-09
- **Change:** amends §6
- **Summary:** On a proposal thread the `declined` status may be set only by the proposer or by a holder of `edit` on the subject's talk page; any other post carrying `declined` is refused with `ts-proposal-status` (0067 §5). §6's rule that anyone who may post may set a status holds for every other status and every other thread, and notes this exception. (PENDING F8)

Replaced text: §6 of this ADR.

### A21. `thread-statuses.toml` holds the shipped statuses

- **Date:** 2026-10-09
- **Source:** Direct: James, design discussion of 2026-10-09
- **Change:** extends §6
- **Summary:** `docs/registry/thread-statuses.toml` is the registry file of the default statuses §6 names, with name, label, category and order per status and `required = true` on `open`: **Open**, **In progress** and **Blocked** (open), and **Resolved**, **Won't fix**, **Declined**, **Stale** and **Archived** (closed). The consolidation audit had recorded the file as missing because the chapter writers were given a partial copy of the registry; it existed. Nothing is created. (PENDING F29)

### A22. Current text relocated to the architecture chapters

- **Date:** 2026-10-09
- **Source:** 0050 §14
- **Change:** relocates §1–§13

### A23. Server-minted values move to the attestation map

- **Date:** 2026-10-09
- **Source:** Direct: James, design review of 2026-10-09
- **Change:** amends §2, §3, §4
- **Summary:** A value the server mints into a thread record while appending it never enters a client-signed part. The talk page ID a `create`, `move`, `attach`, `detach`, `pin` or `unpin` carries for its target, the talk page IDs of each `also` entry, and the minted title of a `create` or `rename`, suffix included, are carried in the record's attestation map rather than its content part, so that the content and comment parts stay the bytes the client submitted and a client signature over them verifies; the client submits the subject, the server mints the title; a rebuild reads the IDs and titles from the attestation maps; the content part carries `target` alone. A page `move`, by contrast, carries its new title in the content part, because the mover chose it. The ledger names §2; the title rule is §3's and the parts table is §4's, so all three are changed. (REVIEW G23)

Replaced text: 14 §1.3, §1.4, §1.5, §3.6, §4.2.

### A24. Heading posts, wrapper posts and imported posts' provenance

- **Date:** 2026-10-20
- **Source:** 0090 §3, §8
- **Change:** extends §4, §5
- **Summary:** The thread payload gains `heading` and `wrap` on `post`, for the heading posts and wrapper posts a talk-page conversion writes; `imported_from` may appear on `post` as well as `create`, carrying each imported post's DiscussionTools name and ID, `signed_as`, `added_by`, original timestamp and fallback reason; `inReplyTo` may name a heading post. Heading posts render as headings and wrapper posts around the posts they enclose. Chapter text: 14 §1.5, §1.6.

Replaced text: 14 §1.5.

Replaced text (14 §1.6): none; a paragraph on heading and wrapper posts is added before the one on `~~~~`.

### A25. The `closed` status, and collapsing a range of posts

- **Date:** 2026-10-21
- **Source:** Direct: James, design discussion of 2026-10-21
- **Change:** amends §4, §5; extends §6
- **Summary:** A default thread status `closed` (category `closed`) is added to `thread-statuses.toml`, for a discussion someone formally closed with a statement; a talk-page conversion writes it for a closing template (0090 A1). A post may carry `collapse: {first, last}`, the revision IDs of two posts of the same thread, and the range is shown collapsed beneath the post's text, its posts keeping their places and parents; a later post carrying `uncollapse` with the collapsing post's revision ID undoes it. Collapsing is native, a claim in public like a status: anyone who may post may collapse, and imports write collapsing posts for wrapper templates. The wrapper posts and `wrap` field of A24 are withdrawn. Chapter text: 14 §1.5, §1.6, §2.1, §2.4.

Replaced text: 14 §1.5, §1.6.

### A26. Rules settled while building `scatter-threads`

- **Date:** 2026-10-22
- **Source:** Direct: James, design discussion of 2026-10-22
- **Change:** extends §3, §4, §6
- **Summary:** Calls the pure crate made where the text was silent, each confirmed by James. **Subjects** (§3): underscores and runs of whitespace become one space, the ends are trimmed and the first letter is upper-cased; control characters are refused beside MediaWiki's forbidden ones, and a subject must leave room for the date and a ` (n)` suffix within the 255-byte title limit. **`imported_from` keys** (§4): `repository`, `page`, `revision`, `archive` and `section_hash` for a thread's source; `name`, `id`, `signed_as`, `added_by` (`revision`, `actor`), `timestamp`, `fallback` and `wrapper` for an imported comment; any other key is refused (James: "reasonable"). **Import-only fields** (§4): `imported_from`, `heading` and the wikitext media type are refused on an original `create` or `post` and accepted on an imported one (James: "If a field is only applicable for an import it should not be allowed for an original post, but if it genuinely is an imported post it should be fine"). **Media type** (§4): an `edit` carries its post's own media type, so a post keeps its markup for good. **Pins** (§4): `pinned: true` on `create` counts against `thread.max_pinned` on the home, as a `pin` does. **Statuses** (§6): a retired status can no longer be set, threads that carry it keep it, and a status the registry no longer lists reads as open; `closed` (A25) is a current default, not a retired one (James: "it was a gap in the original model"). **Collapses** (§6): ranges may nest but not cross; a partly overlapping range is refused. Chapter text: 14 §1.4, §1.5, §2.1, §2.4, §4.2.

### A27. A thread record that is a log event carries a log ID

- **Date:** 2026-10-22
- **Source:** Direct: James, "proceed to what you feel the best next step is", 2026-10-22; implementation calls for his review
- **Change:** extends §7
- **Summary:** Made while projecting thread records as activity rows. A thread record that is also a log event (`create`, `rename`, `move`, `attach`, `detach`, `pin`, `unpin`) takes a log ID from the tenant's sequence beside its revision ID, as a MediaWiki page creation has both a revision and a log entry; `post` and `edit` take none. Chapter text: 16 §6.1.

### A28. Post markup is a tenant setting; a trailing signature is removed on save

- **Date:** 2026-10-25
- **Source:** Direct: James, design discussion of 2026-10-24
- **Change:** amends §4, §5; extends §8
- **Summary:** James: "I like the idea of quietly removing the tildes upon save. There isn't really a need to scold the user. Whether posts use markdown or wikitext can be an instance or tenant setting." With his choices of 2026-10-25 on the details: **Markup.** The tenant `site` setting `thread.markup` (`markdown` or `wikitext`, default `markdown`; a tenant sets it or inherits its instance's default, 0085 §2.1) names the media type of every original `create` and `post` written while it holds. A request that omits `mediaType` takes it; one that names the other is refused with `ts-bad-media-type` (James chose refusal over accepting either). `text/x-wiki` is therefore no longer import-only, which amends A26's list of import-only fields; `heading` and `imported_from` stay import-only. **Signatures.** When an original `create`, `post` or `edit` is written, a signature at the very end of its text (`~~~`, `~~~~` or `~~~~~`, with any whitespace and one `--`, `—` or `–` before it) is removed silently; tildes elsewhere are kept (James chose the trailing signature only). A wikitext post then receives the rest of the pre-save transform as a wikitext page does: `subst:`, `safesubst:` and signatures elsewhere in the text expand (James chose this over no transform). A markdown post receives nothing else. An original `create` or `edit` whose text is empty once its signature is removed is refused with `ts-empty-post`, and so is a `post` unless it sets a status or collapses or uncollapses a range (an implementation call for James's review). Imports keep their text verbatim. **UI** (§8): the composer shows the markup in use beneath its text area and removes the signature without comment. Chapter text: 14 §1.5, §1.6; 11 §1.2, §1.5; 13 §5.13 (0054 A7); 19 §6.1; 23 §3.2, §6 (`siprop=triplespace` reports it).

Replaced text: 14 §1.5, §1.6; 11 §1.2 and §1.5.

### A29. A talk page's revisions have content: its threads as wikitext

- **Date:** 2026-10-25
- **Source:** Direct: James, design discussion of 2026-10-25
- **Change:** extends §7
- **Summary:** James chose, of three forms, a talk page's revision content as wikitext ("Talk page as wikitext"), and of two memberships, "attached now, as they stood". `rvprop=content` on a talk title gives the threads attached to it now, in the talk page's order, each as it stood after the revision (a thread not yet started is left out), written as a MediaWiki talk page: `== Subject ==` sections, posts indented with `:` by depth and ending in the signature `~~~~` would have written, posts in the markup they were written in, imported posts with their own signatures, heading posts as headings, `(comment removed)` and `(username removed)` for what the viewer may not see. Model `triplespace-talk`, format `text/x-wiki`, read-only. A thread that leaves takes its revisions with it, consistent with the composite history. Chapter text: 16 §6.1; 10 §4.3, §4.4 (0041 A17); `docs/registry/content-models.toml`.

### A30. A topic on a user talk page, by the user's name

- **Date:** 2026-10-25
- **Source:** Direct: James, design discussion of 2026-10-25
- **Change:** extends §8, §9
- **Summary:** James asked for new topics on user talk pages in the site, with thread notifications (0021 A20). `POST /thread` takes an actor target by its account's name, `{kind: "actor", name}`, besides its key, resolved to a registered account or a bot on the tenant; a name none holds is `ts-no-target`, a 404. Chapter text: 18 §3.2; 19 §6.1.

### A31. A thread's actions from the page: the calls made building them

- **Date:** 2026-11-05
- **Source:** Direct: Claude, while building the thread actions (SCA-168), 2026-11-05; unconfirmed
- **Change:** amends §8; extends §9
- **Summary:** Folded into 19 §6.1 and 18 §3.2. The calls:
  - Every operation the records support besides posting is reached from the thread page's overflow menu, as `?action=thread&op={rename|move|attach|detach|pin|unpin|close|reopen}`: a form with a confirm button, which posts to the same address. The menu offers an item where the viewer's tenant-wide rights allow it (`move`, or `edit` for Close and Reopen) and the thread gives it something to do; the API decides the rest, page protection included, and a refusal comes back on the form.
  - Pin, Unpin and Remove a listing choose the attachment from a select, rather than a control beside each attachment on the thread page; a talk page's thread heads carry **Pin here** and **Unpin here**, which open the pin form with that page chosen and return to the talk page.
  - Move and List on take any title that leads to a talk page: the talk page, a board, or the subject itself. A title that cannot hold a thread is refused on the form.
  - **Close…** posts a status of the closed category (Resolved by default), with an optional closing statement; **Reopen…** posts `open`, with an optional comment. Both are posts, so a status remains a claim in the thread by a named actor.
  - The change routes (`rename`, `move`, `attach`, `detach`, `pin`, `unpin`) name a user talk page by its account, `{kind: "actor", name}`, as `POST /thread` does (A30), which is how the site's forms name one.

  Replaced text (19 §6.1, as it stood):

  > A thread page has **Pin here** and **Unpin** beside each attachment, for those who hold the rights ([0049](../decisions/0049-boards.md) §13).
  >
  > A thread page has **List on…** and, beside each listing, **Remove from here**, for those who hold the rights ([0049](../decisions/0049-boards.md) §13). Moving a thread offers "Keep listed on the old page".

### A32. What a listing is tested against before the talk page exists, and for an actor

- **Date:** 2026-12-06
- **Source:** Direct: Claude, while fixing the listing checks of SCA-673, 2026-12-06; unconfirmed
- **Change:** extends §12
- **Summary:** A thread write that names a target needs `edit` on the page the target lists it on (09 §4.4). Two cases were not tested: a target with no talk page yet was held only to the `pages` graph and the tenant, so the first thread on a page passed a talk namespace restricted for `edit`; and an actor target was not tested at all, so user talk pages and namespace 3 restrictions did not apply. James asked for both to be fixed. The calls made in doing so: while a target has no talk page, the test is against the chain of the title the talk page will take, which is the talk namespace, the title's restricted ancestors and a reservation of it, or the page already at that title; an actor's listing is their user talk page, or that title's chain in namespace 3 before it exists; a page that is its own talk page is tested as itself; and for a scoped group the talk page's enclosing namespaces and sets count beside the target's. The read test on a target is unchanged and still covers page targets only. Chapter text: 09 §4.4.

### A33. The site's diff of a talk page is its wikitext, in one view

- **Date:** 2026-12-06
- **Source:** Direct: Claude, while testing the site's diff pages for talk pages and threads (SCA-672), 2026-12-06; unconfirmed
- **Change:** extends §7
- **Summary:** The site's `?diff=` on a talk title asks `action=compare` with the talk page named on each side, so the page shows the talk page as wikitext (A29) under the talk page's title. Before, it asked by revision ID alone and showed the thread's JSON under the thread's title, whichever title the reader came by. A talk page's diff offers the source view only: more context, the text-only and side-by-side views and the rendering below the table each read one revision's text or rendering by its ID, which for a shared revision is the thread's, and `action=parse` does not render a talk page yet (SCA-670). They can be offered once a talk page's text and rendering as of a revision can be asked for. A thread's own title still shows the thread's JSON. Chapter text: 16 §6.1.

### A34. A post's links: rows from the thread, labels and missing pages in markdown

- **Date:** 2026-12-06
- **Source:** Direct: Claude, while building links and mentions in thread posts (SCA-669), 2026-12-06; unconfirmed
- **Change:** extends §5
- **Summary:** The thread projection writes the `page_link` rows §5 calls for, and a markdown post's wiki links are shown as a wikitext post's are. The calls made in building them: the rows belong to the thread's page, with no record of which post wrote each, so a `create` or `post` adds its links and an `edit` rewrites the thread's rows from the current text of every post; a wikitext post's links are read from its text with templates unexpanded, as the mention rule of 16 §5.2 reads them; an entity mentioned in markdown shows what the wikitext renderer shows for the same link, the label with the ID; a page the viewer may not read is a red link, as on a page. No API erases a post's text yet; when one does, it rewrites the thread's rows as an edit does. Chapter text: 14 §1.6.

### A35. A talk page's log is composite, as its history is

- **Date:** 2026-12-06
- **Source:** Direct: Claude, while building threads in logs and feeds (SCA-671), 2026-12-06; unconfirmed
- **Change:** extends §7
- **Summary:** `list=logevents&letitle=` on a talk page or board reads the set its composite history reads: the log events of every thread attached to it, a `thread/detach` naming it and a `move/move` that took a thread away from it. Before, it read only rows whose target was the talk page itself, of which there are none, so a talk page's log was empty and a departure showed in its history but not in its log. Any other page's log is unchanged. Chapter text: 16 §6.1.

### A36. The "edited by" note says when

- **Date:** 2026-12-06
- **Source:** Direct: James, 2026-12-06, on SCA-669
- **Change:** extends §8
- **Summary:** The note after the signature of a post others edited gives the time of the post's latest edit beside their names: "(edited by Bob; last edited 14:02, 6 December 2026 (UTC))". James decided it when asked whether the time belongs in the note. The time is the thread read's `updated`, the latest `edit` of the post by anyone, its author included, since the note already says who else edited it and the reader's question is how recent the text is. Where a read gives no time the note is as before. Chapter text: 19 §6.1.

### A37. A `create`'s listings and pin are records of their own

- **Date:** 2026-12-06
- **Source:** Direct: James, 2026-12-06, on SCA-671
- **Change:** extends §4, §7
- **Summary:** `POST /thread` with `also` or `pinned` appends the `create` with its home alone, then an `attach` record for each `also` target and a `pin` record on the home, in one unit of work. James chose this over projecting extra rows from the one record, which would have changed `view.activity`'s key, every cursor over it and the record's attestation: one record stays one activity row with one log ID (16 §6.1), and each listing and the pin becomes a log event of its own with no schema change. The records are written together or not at all; a refused listing writes no thread. They need the `edit` the `create` needs, though an `attach` or `pin` sent alone needs `move`, since the request was already allowed to list and pin under `edit`. The answer's `base` is the last record's and its `revid` the `create`'s. The `create` operation keeps its `also` and `pinned` fields, which an import still writes as one record. Chapter text: 16 §6.1.

### A38. A talk page in one read, its latest revision, and the thread settings in siteinfo

- **Date:** 2026-12-06
- **Source:** Direct: Claude, while building talk-page reads and thread settings (SCA-670), 2026-12-06; unconfirmed
- **Change:** extends §6, §7, §9
- **Summary:** Three calls made in building SCA-670. `GET /page/{id}/threads` takes `posts=1` or `posts=html` and then carries each thread as `GET /thread/{id}` gives it, with its rendering for `html`: the site read the listing and then each thread, one request apiece, and now reads a talk page once. It is a parameter of the listing, not a new route, since it lists the same threads under the same read checks. A talk page's `view.page` row moves with its threads: every thread record sets the latest revision and time of each talk page the thread is attached to, where before the row kept the revision that created it and `prop=info` disagreed with `prop=revisions`; a board, a page with revisions of its own, is left alone. `siprop=triplespace` reports the statuses, with category, order and whether retired, and the instance's `thread.max_depth`, and the site reads both in place of its own constants. A tenant's own `thread-status` records are still not read: no config kind writes or projects them. Chapter text: 14 §2.1; 16 §6.1; `docs/registry/routes.toml`.

### A39. `action=parse` on talk pages and threads, and status and collapse in talk wikitext

- **Date:** 2026-12-06
- **Source:** Direct: James, 2026-12-06, on SCA-670
- **Change:** extends §7, §9
- **Summary:** James decided three formats. `action=parse` on a talk page or a thread answers with HTML assembled from the posts, each rendered in its own markup, and no longer refuses with `ts-not-supported`: rendering the talk page's wikitext would have read markdown posts as wikitext. A talk page's wikitext marks a thread's status, where it is not `open`, as a plain line under the heading, `Status: resolved`, chosen over a template call so that rendering the text transcludes nothing the wiki happens to have under that name. It wraps each run of collapsed posts in `{{collapse top|…}}` and `{{collapse bottom}}`. In building them: the hat's title and the `<details>` summary are the first line of the collapsing post, with `|`, `{` and `}` taken out of the template argument; `prop=sections` lists a talk page's threads; `oldid` on a thread's revision gives the thread as it stood; link, template and category lists are empty for these pages. Chapter text: 16 §6.1.

### A40. A deleted thread's deletion stays in its talk page's log

- **Date:** 2026-12-06
- **Source:** Direct: James, design discussion of 2026-12-06
- **Change:** amends §7
- **Summary:** A talk page's or board's log keeps the `delete/delete` and `delete/restore` events of a thread attached to it, for everyone; the deleted thread's other events leave the log with it, as before. A35 made the log read the set the composite history reads, which leaves out a deleted thread's rows, so the deletion itself vanished from the one place a reader would look for what became of the discussion, for the deletion group too. 09 §5.2 makes a deletion's log event public and naming its target, and 09 §6.2 takes a deleted thread out of the listing and the history, not the log. A confidential thread's events stay absent outside its group (09 §5.3). Chapter text: 16 §6.1.

Replaced text: 16 §6.1.

### A41. The composite history shows a deleted thread's deletion too

- **Date:** 2026-12-06
- **Source:** Direct: Claude, while building A40, 2026-12-06; confirmed by James, 2026-12-06
- **Change:** extends §7
- **Summary:** The composite history keeps a deleted thread's `delete` events as the log does. The history and the log read one set (A35), and the history already carries the event of a thread's leaving by detachment or by a move, so the deletion is kept in the set and not in the log alone; a deleted thread's revisions still leave the history (09 §6.2). The alternative is a second set for the log. Chapter text: 16 §6.1.

### A42. Discussion on the subject's page; anchors; history scopes

- **Date:** 2026-12-13
- **Source:** 0120 §1, §2, §3, §4, §5, §7
- **Change:** amends §8; extends §1, §2, §4, §7, §9
- **Summary:** A subject's talk page is drawn on the subject's own page, as a Discussion section at the end of its first tab, and viewing a talk title redirects there; the talk page is unchanged as data and to the API, and user talk pages and boards keep their own page. Each attachment of a thread may carry an anchor, naming the part of that page's subject the thread is about or a post of another thread attached there, by the new `anchor` field on `create`, `also`, `move` and `attach` and the new `anchor` operation; an anchor is resolved when read, and one whose part has gone leaves the thread at the end of the section. `anchor` is a revision, not a log event, and a talk page's wikitext says under each anchored thread's heading what it is about. The talk page's composite history is the Discussion scope of the subject's history. The Discussion tab is a link to the section. Chapter text: 14 §1.2, §1.3, §1.5, §1.7, §3.6; 16 §6.1; 19 §6.1; `docs/registry/routes.toml`.

Replaced text: 19 §6.1.

### A43. What an erasure may take of a thread record

- **Date:** 2026-12-18
- **Source:** Direct: James, design discussion of 2026-12-17
- **Change:** extends §4
- **Summary:** A thread record's `text` and `comment` may always be erased, and its `content`, the operation, never on its own. Its `attestation` may be erased on a `post` and an `edit`, where it holds only who wrote the record; on every other operation it also holds what the server minted for the thread, the title or the talk page, and erasing it is refused with `ts-erase-structural`: a rebuild would title the thread by its page ID and attach it nowhere. The author of such a record is hidden instead. §4 said that `erase` accepts `text` for this payload type and said nothing of the attestation; nothing erased a thread record until now (0006 A63). 14 §1.5; 01 §5.1.

Replaced text: none.

### A44. `view.talk_page_thread`: each thread that has been on a talk page

- **Date:** 2026-12-18
- **Source:** Direct: Claude, while building the erasure of a thread whole, 2026-12-18; confirmed by James, 2026-12-18
- **Change:** extends §11
- **Summary:** A new view table, `view.talk_page_thread`, holds for each talk page every thread that has been attached to it, with the offset, revision ID and time of the thread's newest record while it was there; each thread record writes it for the talk pages the thread is then attached to. It exists so that a thread erased whole (0006 A64) can be taken out of its talk pages exactly: a talk page stands while any thread's record names it and its latest revision is the newest such record, and a thread that moved away or was detached counts for both while `view.thread_attachment` no longer shows it. Without the table the writer would have to read every thread of the tenant from the log to learn what a rebuild derives. The alternative weighed was to leave a talk page standing whenever in doubt, which a rebuild would not match where the erased thread was the only one to name it. Migration 0075 fills the table from the attachments that stand, so a thread that left a talk page before the migration is missing there until the thread projection is rebuilt; until then an erasure may remove a talk page that such a thread's record still names. 03 §4.8.

Replaced text: none.

### A45. An erasure of a thread's records makes its talk pages stale

- **Date:** 2026-12-18
- **Source:** Direct: Claude, while fixing the findings of the daily review of 2026-12-18, 2026-12-18; confirmed by James, 2026-12-19
- **Change:** extends §4
- **Summary:** An erasure that takes any part of a thread's records, a post's text among them, bumps the generation of every talk page that lists the thread or ever did (`view.thread_attachment` and `view.talk_page_thread`, A44) and queues the talk page's `page:` tag, as it does the thread's own page: a talk page's answers draw the posts of the threads it lists, and until now only a thread erased whole set its talk pages back and tagged them, so an erased post's text stayed on the cached talk pages until they expired. Both tables are read, so that a talk page the thread has left, whose cached answer may still show it, is purged too. 14 §1.5; 03 §9.6.

Replaced text: none.

### A46. A hidden target is refused as a missing one, first and in the same words

- **Date:** 2027-01-01
- **Source:** Direct: Claude, while building SCA-676, 2027-01-01; unconfirmed
- **Change:** extends §9
- **Summary:** A thread write that names a target its writer may not read, and one that names a target that is not there, get one answer: `ts-no-target`, 404, with the same message, for `create` and its `also`, `move`, `attach`, `detach`, `pin` and `unpin`. Two calls. (1) An account that is not there is answered in the same words whether it was named or given by its key, and the words no longer repeat the name. (2) Whether the target is there is asked with whether the writer may read it, before the writer's rights, the base offset and the record's own fields. Until now the two had different messages, and a missing target was refused after those checks and a hidden one before them, so trying page IDs in turn showed which were confidential, and the key of an account whose name is hidden showed that it was one. A `detach`, `pin` or `unpin` that names a page that is not there is now `ts-no-target`, where it was `ts-bad-attachment` or `ts-bad-pin`. What is not hidden is that a public page or a listed account has a confidential talk page, since a writer is refused there and not elsewhere. Chapter text: 14 §3.6.

Replaced text: none.
