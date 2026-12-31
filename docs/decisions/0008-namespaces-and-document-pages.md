# 0008. Namespaces and document pages

- **Status:** Proposed
- **Date:** 2026-09-26
- **Updated:** 2026-12-30 (A63)
- **Author:** James Hare / Claude Opus
- **Uses:** [0000](0000-init.md), [0001](0001-revision-metadata-rdf.md), [0002](0002-source-graphs-and-mass-ingest.md), [0004](0004-identity-clusters-and-equivalence.md), [0006](0006-log-integrity-and-erasure.md), [0007](0007-actor-identity.md), [0009](0009-keyed-entity-types-and-domain.md), [MediaWiki API contract](../api/mediawiki-compat.md)

## Context

Triplespace's user experience is organized like MediaWiki's, because the goal is an experience compatible with Wikibase. MediaWiki organizes everything into **namespaces**. A page title such as `Item:Q6` names a namespace (`Item`) and a title within it (`Q6`). Namespace IDs, names and page titles appear throughout the API (`ns`, `title`, `pageid`), and clients such as Pywikibot read the namespace list from `meta=siteinfo` ([mediawiki-compat.md §4.0](../api/mediawiki-compat.md); the reference install's list is in `snapshots/mw-1.43.9-wb-REL1_43.siteinfo.json`).

In Wikibase every namespace holds documents: an item is a page whose content is its JSON serialization. In Triplespace that is no longer true:

- **Entity pages are composed views.** `Item:Q6` is a local item and `Property:WDP31` is a property mirrored from Wikidata. Neither is stored as a document. Each is a view over the resolved graph ([0002](0002-source-graphs-and-mass-ingest.md) §3).
- **Some pages really are documents.** An instance needs project pages (policies, documentation, help) and user pages, stored as text with revision history, as MediaWiki stores them. The first content to be moved in comes from project pages on Librarybase and similar Wikibase installs.

Scatterbase has the same split. It stores a **blob**, a sequence of arbitrary bytes, and leaves it to a **view** to decide what the bytes mean.

The goal is not to reimplement MediaWiki's page features. Templates, parser functions, Lua and categories are out of scope. Pages need basic markup and a choice of content model.

## Decision

### 1. A namespace is a registry entry

*Current text: [10](../architecture/10-pages-and-content-models.md) §1.1, §1.2.*

### 2. Namespace numbering

*Current text: [10](../architecture/10-pages-and-content-models.md) §1.3, §1.4.*

### 3. Titles

*Current text: [10](../architecture/10-pages-and-content-models.md) §2.1, §2.2.*

### 4. Document pages

*Current text: [10](../architecture/10-pages-and-content-models.md) §2.5, §3.1, §3.2.*

### 5. Content models

*Current text: [10](../architecture/10-pages-and-content-models.md) §4.1, §4.2, §4.3, §4.4, §4.5.*

### 6. The User namespace

*Current text: [10](../architecture/10-pages-and-content-models.md) §3.4.*

### 7. The Project namespace

*Current text: [10](../architecture/10-pages-and-content-models.md) §3.5.*

### 8. The wikitext subset

*Current text: [10](../architecture/10-pages-and-content-models.md) §5.1, §5.2, §5.3.*

### 9. Importing pages from another wiki

*Current text: [10](../architecture/10-pages-and-content-models.md) §6; [21](../architecture/21-special-pages.md) §4.3.*

#### 9.1 The job

*Current text: [10](../architecture/10-pages-and-content-models.md) §6.1.*

#### 9.2 The template census

*Current text: [10](../architecture/10-pages-and-content-models.md) §6.2.*

#### 9.3 On an adopted wiki

*Current text: [10](../architecture/10-pages-and-content-models.md) §6.3.*

#### 9.4 Existing titles and entity pages

*Current text: [10](../architecture/10-pages-and-content-models.md) §6.4.*

#### 9.5 Files

*Current text: [10](../architecture/10-pages-and-content-models.md) §6.5.*

#### 9.6 Talk pages

*Current text: [10](../architecture/10-pages-and-content-models.md) §6.6.*

#### 9.7 The forms

*Current text: [10](../architecture/10-pages-and-content-models.md) §6.7.*

### 10. Links and metadata

*Current text: [10](../architecture/10-pages-and-content-models.md) §5.2, §5.6.*

### 11. Crates (amends 0005 §2)

*Superseded by [0005](0005-crate-organization.md) §2 (A1).*

[0005](0005-crate-organization.md) §2 keeps the crate table that CI checks. The table this section first gave is in A1.

### 12. API surface

*Current text: [18](../architecture/18-api.md) §1.1, §2.1, §8.*

## Consequences

- **Two kinds of page share one title space.** Links, redirects, backlinks and search behave the same whether a title names a view or a document.
- **Renaming a user touches only titles.** Page records and revisions are keyed by page ID and actor key, so nothing else has to be rewritten.
- **Old usernames stop working as links.** Links to `User:OldName` in page text break after a rename. That is the cost of not keeping erasable names in redirects.
- ~~**Imported pages need a flattening pass.** Pages that depend heavily on templates can lose layout when they are expanded into static text.~~ *Only on a tenant that does not expand templates (A12).*
- ~~**Most of MediaWiki's page machinery stays out.** No templates, categories, transclusion or Lua. Content that needs them has to be rewritten.~~ *No longer holds. Categories are implemented (A9). Templates, transclusion (A12) and Lua (A13) are available to a tenant that turns them on.*
- **Two new content model IDs.** `markdown` and `yaml` are not MediaWiki models. MediaWiki clients see them as unknown models and can only read or write the raw text.
- ~~**Global revision IDs become urgent.** MediaWiki's `revid`, `oldid` and `lastrevid` come from one sequence shared by every page. Page edits and entity changes now both appear in `list=recentchanges`, so they need one sequence (open questions).~~ *Met by [0013](0013-postgres-storage.md) §6 and [0015](0015-record-format-and-partition-registry.md) §2 (Q1).*

## Open questions

- **Q1. Global revision IDs.** *Settled by [0013](0013-postgres-storage.md) §6 and [0015](0015-record-format-and-partition-registry.md) §2.*
- **Q2. Page IDs for entity views.** *Settled by [0013](0013-postgres-storage.md) §6 and [0015](0015-record-format-and-partition-registry.md) §2.* *Extended by A35.*
- **Q3. The main namespace.** *Settled by A6.* *Changed by [0038](0038-page-metadata-and-categories.md) §8 (A9).*
- **Q4. Discussions.** *Settled by [0019](0019-discussions.md).*
- **Q5. Categories.** *Settled by [0038](0038-page-metadata-and-categories.md) §3 and §5.*
- **Q6. Page protection and permissions.** *Settled by [0016](0016-permissions-and-access-control.md) §5 (who) and [0023](0023-moderation.md) §1–4 (what protection and deletion are.*
- **Q7. Search.** *Settled by [0014](0014-caches-and-search.md) §7.*
- **Q8. Page redirects.** *Settled by [0051](0051-page-redirects.md) §1 and §3.*

## References

- [Manual:Namespace](https://www.mediawiki.org/wiki/Manual:Namespace) and [Extension default namespaces](https://www.mediawiki.org/wiki/Extension_default_namespaces)
- [Manual:Content handlers](https://www.mediawiki.org/wiki/Manual:ContentHandler)
- [Help:Formatting](https://www.mediawiki.org/wiki/Help:Formatting)
- [API:Expandtemplates](https://www.mediawiki.org/wiki/API:Expandtemplates)
- [CommonMark](https://commonmark.org/) and the [GitHub Flavored Markdown spec](https://github.github.com/gfm/)

## Amendment log

### A1. The crate table moves to 0005

- **Date:** 2026-09-26
- **Source:** 0005 §2, revision of 2026-09-26
- **Change:** supersedes §11
- **Summary:** 0005 §2 became the one crate table CI checks. `scatter-markdown` was folded into `scatter-pages` as a feature, and `scatter-keyed` into `scatter-normalize`.

Replaced text: §11 of this ADR.

### A2. Entity IDs canonicalize by their grammar

- **Date:** 2026-09-27
- **Source:** 0017 §2
- **Change:** amends §3
- **Summary:** The `entity-id` normalizer uppercases only the prefix and applies the type's ID grammar to the rest, so case-sensitive UUID IDs survive. Until the migration, nothing in this ADR recorded the change. 0017's header attributed it to 0017 §4, but the text is in 0017 §2.

Replaced text: §3 of this ADR.

### A3. Discussions

- **Date:** 2026-09-27
- **Source:** 0019 §2, §3, §5
- **Change:** amends §2; extends §1, §3, §5, §8, §10
- **Summary:** Talk namespaces are now of kind `composite`: the talk page of a subject is the set of threads attached to it. Threads themselves are pages in a new `Thread` namespace of kind `thread`, whose number is pending registration.
  Not noted here before the migration: 0019 §3 and §5 also gave threads minted titles, gave the `markdown` model wiki links and HTML sanitized to §8's allow-list, and made links in posts `page_link` rows. A11 later replaced the `composite` and `thread` kinds with models.

Replaced text: §2 of this ADR.

### A4. Deletion becomes an ACL

- **Date:** 2026-09-27
- **Source:** 0023 §4
- **Change:** amends §4
- **Summary:** `delete` and `undelete` are no longer page operations. Deletion is a `read` ACL on the page, written to the tenant `log` partition, and undeletion retires it; the effects described here are unchanged. The `page` payload type carries `create`, `edit` and `move` only.

Replaced text: §4 of this ADR.

### A5. The `resolver` kind

- **Date:** 2026-09-27
- **Source:** 0029 §2
- **Change:** extends §1, §3
- **Summary:** A `resolver` namespace holds no pages and no records. Every title in it is a key, normalized by the resolver's normalizer, and viewing the title performs a lookup. Its talk number is `reserved`. Before the migration this was recorded only in this ADR's header.

### A6. Numbering policy

- **Date:** 2026-09-27
- **Source:** Direct: James, review of 2026-09-26/27
- **Change:** amends §2
- **Summary:** Three rules replace the sentence below and settle the main-namespace question (Q3):
  1. **Every number MediaWiki core or any Wikibase extension uses is reserved.** It is listed in `docs/registry/namespaces.toml` with kind `reserved`, is never given another meaning, and is not implemented unless an ADR says so. The reserved set: Media (−2), the main namespace (0), File (6), MediaWiki (8), Template (10), Help (12), Category (14), Query (124) and Lexeme (146). The main namespace stays reserved and empty; help content goes in `Project` as before.
  2. **Talk namespaces exist only for implemented subject namespaces.** They work as §2 and 0019 §2 describe, at the next odd number, and are `composite`. A reserved-and-not-implemented namespace has no talk namespace enabled: Talk (1), File talk (7) and the rest are not registered.
  3. **Triplespace's own namespaces take 210–219, and resolver prefixes (0029) take 220–229.** Allocated now: Domain 210/211 (0009 §11), Keyword 212/213 (0017 §5), Thread 214/215 (0019 §3), OSM 216/217 (0036 §3), DOI 220/221 and URL 222/223 (0029). The ranges are registered on mediawiki.org's Extension default namespaces page, which as of 2026-09-27 lists nothing between 204 and 240. Allocation is a change to `namespaces.toml`, under the registry's rules (0015 §5).

Replaced text: §2 of this ADR.

### A7. Adopted wikis keep page IDs

- **Date:** 2026-09-28
- **Source:** 0035 §4
- **Change:** extends §9
- **Summary:** When the source is the wiki the tenant adopted, imported pages keep their source page IDs, supplied in header field 9 as adopted entities' are, and the page-ID floor set at adoption already covers them.

### A8. OSM namespaces

- **Date:** 2026-09-28
- **Source:** 0036 §3
- **Change:** extends §2
- **Summary:** OSM and OSM talk were allocated 216/217. A18 renamed them.

### A9. Articles, categories and page statements

- **Date:** 2026-09-29
- **Source:** 0038 §1, §3, §4, §8, §11
- **Change:** amends §2, §4, §8, §10
- **Summary:** As noted under each section before the migration:
  - §2: Two reserved numbers are implemented, as rule 1 allows. The main namespace (0) is a `document` namespace for articles, with Talk (1) enabled; an unprefixed title in a link is a main-namespace title, and entities are linked with their namespace. Category (14) is a `document` namespace for category description pages, `wikitext` only, with Category talk (15) enabled.
  - §4: A page's statements are change sets (`scatter:v0/changeset`) keyed by its page ID in the same partition, restricted to statements. They take revision IDs, so a page's history interleaves text and statement revisions.
  - §8: Category links in the latest revision of a `wikitext` page define its category membership, a projection like MediaWiki's `categorylinks`; `{{DEFAULTSORT:…}}` and `__HIDDENCAT__` are recognised; `[[:Category:…]]` is a plain link. The foot of the page lists categories as links to their pages in the `Category` namespace, with hidden categories collapsed.
  - §10: A page's statements go into the main graph with the page's document node as subject. Page text and category membership are still not RDF.

Replaced text: §2, from A6 rule 1 of this ADR; §4 of this ADR; §8 and §10 of this ADR.

### A10. Files and media

- **Date:** 2026-09-30
- **Source:** 0039 §1, §13, §14
- **Change:** extends §1, §2, §3, §8, §9
- **Summary:** As noted under each section before the migration:
  - §2: Three more reserved numbers are implemented: File (6) is a `file` namespace, a document namespace whose pages may also carry uploads, with File talk (7) enabled; Media (−2) is `virtual` and resolves to a file's current bytes.
  - §8: The subset gains file embedding (`[[File:…]]` with MediaWiki's options and a caption), `[[:File:…]]` links to description pages, `[[Media:…]]` links to bytes, and `<gallery>`. External image URLs are never embedded.
  - §9: Exports with `<upload>` elements import file versions, and `triplespace-cli files import` imports a directory as `importImages.php` does.
  - Not noted here before the migration: the `file` kind in §1, which A11 replaced with `pages` and `uploads = true`, and the `file-name` normalizer in §3.

### A11. Namespaces name models, not kinds

- **Date:** 2026-09-30
- **Source:** 0041 §1–5
- **Change:** amends §1, §3, §5
- **Summary:** As noted under each section before the migration:
  - §1: Every page has a content model, and a namespace entry names its allowed models and default model. The kind now says only whether the namespace holds pages: `pages`, `reserved`, `virtual` or `resolver`. Entity views, document pages, file pages, threads and talk pages are all `pages` namespaces; what they are made of is their model (`wikibase-item`, `wikitext`, `triplespace-thread`, `triplespace-talk` and so on), and a File namespace adds the `uploads` flag. `entity_types` leaves the entry, since the model names the entity type.
  - §5: Content models now cover every page, not only document pages, and live in `docs/registry/content-models.toml`. IDs follow one rule: MediaWiki's and Wikibase extensions' IDs are kept and reserved, generic formats (`markdown`, `yaml`) take no prefix, and models unique to Triplespace take `triplespace-`. Each model has a **source** (text, entity, thread, composite or statements); only text models support direct editing, and `changecontentmodel` moves only between text models the namespace allows.
  - Not noted here before the migration: the resolve step of §3 named document namespaces, a kind this entry retires.

Replaced text: §1 of this ADR; §3 of this ADR; §5 of this ADR.

### A12. Template expansion

- **Date:** 2026-09-30
- **Source:** 0042 §1, §3, §7–9, §13
- **Change:** amends §8, §9; extends §2, §10
- **Summary:** As noted under each section before the migration:
  - §2: A reserved number can be implemented conditionally, by a setting named in its `namespaces.toml` entry (`enabled_by`). Template (10), with Template talk (11), is a `pages` namespace while the tenant's `wikitext.expansion` is on; Module (828) and Module talk (829), Scribunto's numbers, now registered, while `wikitext.lua` is on. Turning a setting off keeps the namespace's pages readable and refuses writes with `ts-namespace-disabled`.
  - §8: Rendering has two stages. With the tenant's `wikitext.expansion` on, templates, parser functions and variables are expanded natively first, and the subset renders the expanded text; a tenant may instead render through Parsoid (0042 §8). With expansion off, template calls stay chips, as above.
  - §9: With expansion on, step 3 is optional: the census also reports which templates and modules the export contains, and the importer may bring Template and Module pages with their history instead of flattening.
  - §10: With expansion on, the links projection reads the expanded text, so links that templates emit count, and its rows are written by the refresh job of 0042 §10.

Replaced text: §8 of this ADR; §9 of this ADR.

### A13. Lua modules

- **Date:** 2026-09-30
- **Source:** 0043 §2–3
- **Change:** amends §5; extends §2
- **Summary:** As noted under each section before the migration:
  - §2: A reserved number can be implemented conditionally, by a setting named in its `namespaces.toml` entry (`enabled_by`). Template (10), with Template talk (11), is a `pages` namespace while the tenant's `wikitext.expansion` is on; Module (828) and Module talk (829), Scribunto's numbers, now registered, while `wikitext.lua` is on. Turning a setting off keeps the namespace's pages readable and refuses writes with `ts-namespace-disabled`.
  - §5: The exclusion above is of models that reach the reader's browser. `Scribunto`, whose modules run on the server in a sandbox and return wikitext, is implemented; `css`, `javascript` and `sanitized-css` stay excluded.

Replaced text: §5 of this ADR.

### A14. Tenant-relative IDs in titles

- **Date:** 2026-09-30
- **Source:** 0044 §5
- **Change:** extends §3
- **Summary:** The `entity-id` normalizer accepts tenant-relative IDs: `Item:QQQ5` normalizes to `Item:Q5`.

### A15. Table namespaces

- **Date:** 2026-09-30
- **Source:** 0045 §2
- **Change:** extends §2
- **Summary:** Table (218) and Table talk (219), the last free pair in 210–219. Table pages hold `triplespace-table` definitions, with `wikitext` for `/doc` subpages as in Module.

### A16. Import and export forms

- **Date:** 2026-09-30
- **Source:** 0047 §8
- **Change:** extends §9
- **Summary:** `Special:Import` is the form that starts this job, after showing the census. `Special:Export` writes MediaWiki XML of pages and local entities, the counterpart of this import, and a verifiable `records` format.

### A17. Second ranges

- **Date:** 2026-10-01
- **Source:** Direct: James, design discussion of 2026-10-01
- **Change:** extends §2
- **Summary:** Rule 3 gains a second block for each purpose, because 210–219 is full and 220–229 has three pairs left. Triplespace's own namespaces continue in **310–319**, and resolver prefixes in **320–329**. A first block is used up before its second: the next resolver takes 224. Nothing is allocated in either new block yet. James checked mediawiki.org's Extension default namespaces page on 2026-10-01 and found nothing registered in 310–329; both blocks are filed together with 210–229.

### A18. Notation namespaces

- **Date:** 2026-10-01
- **Source:** 0048 §7
- **Change:** amends §2
- **Summary:** 216 and 217 are renamed from OSM and OSM talk to Notation and Notation talk. They hold the same pages, OSM keys and tags, now as notations in the `osm` scheme (`Notation:osm:amenity=cafe`), and will hold other schemes' notations as schemes are added.

Replaced text: the names OSM and OSM talk for 216/217, in A6 rule 3 and A8.

### A19. Boards, and talk namespaces that forward

- **Date:** 2026-10-01
- **Source:** 0049 §2
- **Change:** amends §2; extends §1, §3
- **Summary:** As noted under each section before the migration:
  - §2: Board (310) and Board talk (311), the first pair of the second block. Board talk is `virtual` and **forwards** to Board: every title in it resolves to the same title in 310, because a board is its own talk page. Thread talk (215) changes from `reserved` to forwarding to Thread (214) for the same reason.
  - §3: A `virtual` namespace with `forwards_to` resolves every title to the same title in the namespace it names, as a permanent redirect: `Board talk:X` to `Board:X`, `Thread talk:X` to `Thread:X`. Forwarding titles have no page IDs.

Replaced text: Thread talk (215) as `reserved` and empty, from 0019 §3 (A3).

### A20. Consolidated under 0050

- **Date:** 2026-10-01
- **Source:** 0050 §13
- **Change:** consolidates §1–5, §8–11
- **Summary:** A1–A19 were folded into the Decision text, the open questions were numbered, and falsified consequences were struck. No decision changed. Before this, the amendments were blockquotes under the sections they changed, which A3–A19 now quote, and A2, A5 and A8 were recorded only in other ADRs. The file before consolidation is commit `dc4774a`.

Replaced text (§2). The table as it stood, with rows 1, 210 and 211 already edited in place:

> | ID | Canonical name | Kind | Notes |
> |---|---|---|---|
> | −1 | Special | Virtual | `Special:EntityData`, `Special:EntityPage`, `Special:Redirect` and the other special pages the API contract needs |
> | 0 | (main) | Reserved | MediaWiki requires it to exist. Its use is open |
> | 1 | Talk | Not enabled | The main namespace is reserved and not implemented (amendment below) |
> | 2 | User | Document | §6 |
> | 3 | User talk | Reserved | |
> | 4 | Project | Document | §7 |
> | 5 | Project talk | Reserved | |
> | 120 | Item | Entity view | Wikibase's default number |
> | 121 | Item talk | Reserved | |
> | 122 | Property | Entity view | Wikibase's default number |
> | 123 | Property talk | Reserved | |
> | 210 | Domain | Entity view | [0009](0009-keyed-entity-types-and-domain.md); number allocated 2026-09-27 (amendment below) |
> | 211 | Domain talk | Composite | |

### A21. Page redirects

- **Date:** 2026-10-01
- **Source:** 0051 §1–3, §5
- **Change:** amends §4; extends §3, §8, §10
- **Summary:** A `wikitext` page whose text begins with `#REDIRECT [[Target]]` is a redirect; the resolver follows one hop unless told `redirect=no`; a move leaves a redirect page at the old title by default, so a move is one record on the moved page and a `create` of a second; links to redirects carry `mw-redirect`; the links projection records a redirect's target. Q8 settled.

Replaced text: §4 of this ADR.

### A22. Page repositories and title inheritance

- **Date:** 2026-10-01
- **Source:** 0052 §3–4
- **Change:** amends §3; extends §8, §10
- **Summary:** A `pages` title resolves to the primary of its stack: the local page, else the first page repository in `pages.repos` that serves the namespace and has the title. Links to inherited titles are ordinary links carrying `ts-inherited`; links into namespaces no repository serves leave the wiki; the links projection records links to inherited titles by title.

Replaced text: §3 of this ADR.

### A23. Forks, and talk pages imported as threads

- **Date:** 2026-10-01
- **Source:** 0054 §1, §5
- **Change:** extends §4, §9
- **Summary:** A `create` may carry `forked_from`, naming the repository, page and revision a fork was taken from. A wikitext talk page in an import is converted into closed threads on the subject's talk page, split by level-two heading.

### A24. `sanitized-css` is supported

- **Date:** 2026-10-01
- **Source:** 0055 §1
- **Change:** amends §5
- **Summary:** The exclusion of style models is narrowed to `css` and `javascript`, which reach the browser as written. `sanitized-css`, TemplateStyles' model, is implemented behind a sanitizer that scopes every sheet to rendered content.

Replaced text: §5 of this ADR.

### A25. Scope

- **Date:** 2026-10-04
- **Source:** 0060 §2
- **Change:** extends §2
- **Summary:** Scope (312) and Scope talk (313), the second pair of the 310–319 block, with the `/doc` rule of Table.

### A26. Sprints in Project

- **Date:** 2026-10-04
- **Source:** 0061 §2
- **Change:** extends §2
- **Summary:** `Project` (4) allows `triplespace-sprint`, for subpages only; the default stays `wikitext`.

Replaced text: §2, the Project row of this ADR.

### A27. Query

- **Date:** 2026-10-05
- **Source:** 0063 §2
- **Change:** amends §2
- **Summary:** Query (124) moves from `reserved` to `pages` with model `triplespace-sparql`, keeping Wikibase's meaning for the number; Query talk (125) is added.

Replaced text: §2 of this ADR.

### A28. EntitySchema

- **Date:** 2026-10-05
- **Source:** 0064 §2
- **Change:** extends §2
- **Summary:** EntitySchema (640) and EntitySchema talk (641), the extension's numbers, hosting the `entityschema` entity type.

### A29. Lexeme

- **Date:** 2026-10-05
- **Source:** 0066 §2
- **Change:** amends §2
- **Summary:** Lexeme (146) moves from `reserved` to `pages` with model `wikibase-lexeme`; Lexeme talk (147) is added.

Replaced text: §2 of this ADR.

### A30. The `follow` operation

- **Date:** 2026-10-06
- **Source:** 0069 §7
- **Change:** extends §4
- **Summary:** A fork's page records gain `follow`, a null revision recording whether the fork's talk page follows the repository's or has been forked.

### A31. A tenant range, and entity-source namespaces

- **Date:** 2026-10-08
- **Source:** 0078 §5
- **Change:** extends §2, §3
- **Summary:** Rule 4: a tenant's own namespaces take 3000 and above, or 100–199 except registered numbers, and an adopted wiki keeps its numbers; other numbers are refused with `ts-namespace-number`, and names that equal another namespace's or an interwiki prefix with `ts-namespace-name-taken`. Until now nothing said which numbers a tenant's namespaces may take. An entity source's namespace is a `resolver` namespace with the source's ID normalizer and the source's lookup.

Replaced text: §2 of this ADR.

### A32. `triplespace-sprint` is allowed, not default, on Project subpages

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** corrects §2
- **Summary:** In the Project row of §2's table, `triplespace-sprint` is a model *allowed* on Project subpages; the default model of a Project subpage stays `wikitext`, as 0061 §2 says. The row read as though subpages defaulted to the sprint model. (PENDING E12)

Replaced text: §2 of this ADR.

### A33. Current text relocated to the architecture chapters

- **Date:** 2026-10-09
- **Source:** 0050 §14
- **Change:** relocates §1, §2, §3, §4, §5, §6, §7, §8, §9, §10, §12

### A34. Revision states per page record; one writer per row class of the links projection

- **Date:** 2026-10-09
- **Source:** 0083 §4, §6
- **Change:** extends §4; amends §10
- **Summary:** The state after every revision of a page is stored once, per revision: the appending transaction writes the page's state after each `pages` record, the text and the fold of its statement change sets, to `view.entity_revision (tenant, revid, state)`, beside the current state in `view.graph_state`, so that `oldid=`, `action=compare`, `Special:PermanentLink` and export read one row rather than folding the page's history (§4). The same holds for `view.page_category` and `view.page_prop` (0038 §2, 0055 §6). 0083's table did not list this ADR; the chapter cites 0083 §4 at 10 §3.2 and §6 at §5.2, and the table was extended. Chapter text: 10 §5.2. (REVIEW G11, G13)

Replaced text: 10 §5.2.

### A35. Page IDs are per tenant; a mirrored entity's page ID is provider-ranged

- **Date:** 2026-10-09
- **Source:** Direct: James, design review of 2026-10-09
- **Change:** amends §4
- **Summary:** Page IDs are per tenant: a tenant's own pages take IDs from the tenant's own sequence, which starts at 1, stays below 2^40 and never reuses a number, and `view.entity`'s unique key on a page ID is `(tenant, page_id)`. A mirrored entity's page ID is provider-ranged, `provider_number << 40 | upstream page ID` where the provider publishes one and `provider_number << 40 | mirror offset` otherwise, computed by the writer with no allocation; `log."instance.page_id"` is not used for entities. A page served by a page repository takes a provider-ranged page ID the same way. "Minted by the instance in sequence" is withdrawn. The ledger named §3 (titles); the chapter states page identity at 10 §3.1, whose provenance is §4, and the ledger row was corrected. (REVIEW G18)

Replaced text: 10 §3.1.

### A36. A move leaves a redirect only where the old title may hold `wikitext`

- **Date:** 2026-10-09
- **Source:** Direct: James, design review of 2026-10-09
- **Change:** corrects §4
- **Summary:** A move leaves a redirect at the old title only where the old title may hold `wikitext`, since only a `wikitext` page can be a redirect: in namespace 0, User, Project, File, Template and Category, and at the `/doc` titles of Module, Table, Query and Scope. Where the old title cannot hold `wikitext`, the move behaves as `noredirect` without needing `suppressredirect`, and the `move/move` event says so with `noredirect: true`. Entity, keyed-type, Thread and Board namespaces disallow `move` altogether; a thread's title follows its subject through the thread's own `rename` record, which is not a move. The ledger named §3; the fold is at 10 §2.5, whose provenance is §4 here beside 0051 §3, and the ledger row was corrected. (REVIEW G43)

Replaced text: 10 §2.5.

### A37. The Project namespace's local name follows the site's name, and keeps the old one

- **Date:** 2026-10-17
- **Source:** 0085 §7
- **Change:** amends §7
- **Summary:** The local name of the Project namespace is `site.name` unless the tenant's `namespace` record fixes it. When the site is renamed and the local name followed it, the old name becomes an alias of the namespace in the same change set, so links through it still resolve; a fixed local name, `Project` included, is untouched and gains no alias, as James decided: an old project name is kept only if it was the namespace's name. The chapter text is 10 §3.5.

Replaced text: 10 §3.5.

### A38. An adopted wiki's pages come in its adoption job

- **Date:** 2026-10-19
- **Source:** 0035 A13
- **Change:** amends §9
- **Summary:** When the source is the wiki the tenant adopted, its pages are imported within the adoption job, not by a job of their own. They keep their source page IDs in field 9 and, revision by revision, their source revision IDs in field 7, so that an `oldid` link into the source's pages resolves as one into its entities does, and a revision the source hid is imported as an adopted entity revision is. The chapter text is 10 §6.

Replaced text: 10 §6.

### A39. Inline HTML follows MediaWiki's Sanitizer allow-list

- **Date:** 2026-10-19
- **Source:** Direct: James, review of 2026-10-19
- **Change:** amends §8
- **Summary:** MediaWiki's Sanitizer is the authority for the HTML wikitext may write: its allow-list of tags, the attributes each tag keeps (the common set of `id`, `class`, `style`, `lang`, `dir`, `title`, ARIA, RDFa and microdata attributes and `data-*`, plus each tag's own, such as `colspan` on cells and `start` on lists), and its check of `style`. The subset's row had listed only `class`, `id` and a sanitized `style`; 11 §1.2 already named the Sanitizer, and the built-in renderer implements it. The chapter text is 10 §5.1.

Replaced text: 10 §5.1.

### A40. The edit base is MediaWiki's

- **Date:** 2026-10-19
- **Source:** Direct: James, review of 2026-10-19
- **Change:** amends §4
- **Summary:** An `edit` of a document page takes its base as MediaWiki's `action=edit` does: from `baserevid`, else from `basetimestamp`, read as the page's latest record at that time, else the page's latest record, so a client that sends neither edits whatever is current instead of being refused. A stale base is `editconflict`; `createonly` on an existing page is `articleexists`, and `nocreate` on a missing one `missingtitle`. A base remains required for `move`. Clients written for MediaWiki (Pywikibot, mwclient, the site's own edit form) send `baserevid` or `basetimestamp`, so the change loses no conflict a client was asking to have detected. The chapter text is 10 §3.2.

Replaced text: 10 §3.2.

### A41. An adopted wiki's templates come as pages; its talk pages wait for threads

- **Date:** 2026-10-19
- **Source:** Direct: James, review of 2026-10-19
- **Change:** amends §9
- **Summary:** Adoption brings the adopted wiki's Template pages as ordinary pages with their history, whatever the tenant's `wikitext.expansion`, rather than flattening templates into an extra revision: while expansion is off the pages stay readable and nothing transcludes them (11 §1.3), and a tenant that wants them rendered turns expansion on, as Librarybase does. Talk pages, which become threads, are not imported until that conversion exists; they and pages in reserved namespaces are counted `deferred` in the adoption's report. The chapter text is 10 §6.

Replaced text: none; the two sentences are added to 10 §6's paragraph on an adopted wiki.

### A42. Page links are recorded by title

- **Date:** 2026-10-20
- **Source:** Direct: James, review of 2026-10-20
- **Change:** corrects §10
- **Summary:** The links projection records a link to a page by the target's namespace number and title, never by page ID, whether or not a page has the title, as MediaWiki's `pagelinks` does: `view.page_link` rows of `target_kind` 6 (`TITLE`) with `target_id` `{ns}:{title}`. A link to an entity is recorded by its ID (`target_kind` 1). So creating a page needs no rewrite of the links to it, and a move leaves links on the old title, which its redirect serves. §10's "after resolution" and the backlink sentences read as if links to existing pages were held by page ID, and chapter 03 kept `page_link` targets current through title-index maintenance; neither was the design the projection implements. The chapter text is 10 §5.2, with the schema comment and the redirect paragraph of 03 §4.5 and §4.7.

Replaced text: 10 §5.2, the paragraph's first sentence; 03 §4.7.

### A43. An adopted wiki's talk pages are converted, comment by comment

- **Date:** 2026-10-20
- **Source:** 0090 §10
- **Change:** amends §9
- **Summary:** Adoption converts the adopted wiki's talk pages to threads within the job, with their history read from the dump to attribute each comment and their actors the adopted actors, so they are no longer counted `deferred`; talk pages in a content model other than wikitext still are. Chapter text: 10 §6.

Replaced text: 10 §6.

### A44. The Interface namespace

- **Date:** 2026-10-28
- **Source:** 0095 §1
- **Change:** amends §2
- **Summary:** Namespace 8 holds pages: plain-text interface messages and names of IDs, shown under the local name Interface while keeping the canonical name MediaWiki, with its talk namespace 9 (0095 §1). It is no longer reserved.

Replaced text: 10 §1.4.

### A45. Messages from Interface pages

- **Date:** 2026-10-28
- **Source:** 0095 §7 (A1)
- **Change:** extends §9
- **Summary:** An adopted wiki's MediaWiki-namespace pages come as Interface pages, each revision as `text`; pages of other models are ignored and counted (0095 §7).

### A46. An adopted wiki's namespaces are registered

- **Date:** 2026-10-29
- **Source:** 0096 §2
- **Change:** extends §2
- **Summary:** An adopted wiki keeps its namespace numbers through the adoption job, which registers each number the registry does not list as a tenant `namespace` record, with its talk number, and renames or archives into Project one whose name is taken (0096 §2). Rule 4 says so.

### A47. The Help namespace

- **Date:** 2026-10-29
- **Source:** 0096 §3
- **Change:** amends §2
- **Summary:** Namespace 12 holds pages: Help, a document namespace that works as Project does, with Help talk at 13 (0096 §3). Its local name does not follow the site name, and it allows neither `triplespace-sprint` nor `sanitized-css`. It is no longer reserved, and help content no longer has to go in Project.

Replaced text: 10 §1.4.

### A48. Importing onto an existing title follows MediaWiki; entity pages only from the adopted wiki

- **Date:** 2026-11-08
- **Source:** Direct: James, design discussion of 2026-11-08
- **Change:** extends §9
- **Summary:** Two of the import decisions of SCA-298. (1) Importing onto an existing title does what MediaWiki's importer does: the file's revisions are merged into the page's history by timestamp, revisions already held (same timestamp and text hash) are skipped, the newest by timestamp becomes current, and the census reports the collisions first; nothing is refused or renamed. (2) Entity pages in an export are imported only from the adopted wiki, within the adoption job, which keeps their IDs; from any other source the census refuses them, since identifiers are assigned by the load path that creates an entity. Page content from any wiki goes through the same load channels as every ingest, which mint its page IDs. Chapter text: 10 §6; 21 §4.3.

### A49. The import job as built

- **Date:** 2026-11-08
- **Source:** Direct: Claude, while building the MediaWiki XML import (SCA-303), 2026-11-08; confirmed by James, 2026-11-08
- **Change:** extends §9, §9.1, §9.2, §9.4, §9.6, §9.7
- **Summary:** Calls made building §9 (A48; 0005 A119, A121; 0047 A36). (1) §9 is split into §9.1–§9.7, so that each part can be claimed on its own; the split changes no text. (2) No job runner exists (0083 §5), so `action=import` runs the job on the request path, as `POST /export` streams on it (0047 A35), and `Special:Import` shows the job's report in place of `Special:Jobs/{id}`; the job's `start` and `finish` records are written as any job's, with mode `import`. (3) The newest revision by timestamp becomes current in an append-only log by a restoring edit: when the file's revisions all go behind the revision the page already had as current, the job appends that revision again under its own attestation with a fixed summary; a held revision is compared by its shown time and MediaWiki's SHA-1 of its text. (4) An imported revision's shown time is its `source_time`, as an adopted one's is: `shown_time` no longer requires the record's revision ID to equal the source's, which only adoption keeps. (5) An imported author's prefix is `imported` for an upload, or `interwikiprefix` where given, and the site alias for a page fetched from another wiki; a surrogate's raw value is `{prefix}>{name}`, chaining as MediaWiki's do (`wiki>librarybase>Name` after a round trip). Which registered issuer a source is comes from the surface (`triplespace import --issuer`); `action=import` passes none, so every named author of an upload is a surrogate. (6) The census is a pure function in `scatter-ingest` with the scan of a text injected, `scatter-wikitext-expand`'s `census` over its registry, since the ingester depends on no wikitext crate; it classes the file's pages as the surface's reader does, scans the latest revision of each page the job imports or converts, tells a current-revision export apart (one revision per page while revisions name parents), and the surface fills in which titles already exist. (7) The reader classes pages by the adoption job's acceptance rules (A41, A43; 0095 A1): the MediaWiki namespace's messages as Interface pages, other models there ignored, reserved namespaces deferred; the first revision of a page is a `create` under the page's current title and each later one an `edit`, with the model when it changed. (8) The talk conversion of 0090 §10 moves from `triplespace-cli` to `triplespace-api-ingest`, shared by adoption, the command and the API (0005 A121); for an import a user talk page's home is its user's surrogate, and a subject page in any namespace is found by its local title, where the adoption code looked for a prefixed title and found none outside the main namespace. (9) The flattening bot of §9.1 step 3, files (§9.5) and a board for a project-wide discussion page (§9.6) are not built; `namespace` and `rootpage` are accepted and warned about. Chapter text: 10 §6.1–§6.7; 21 §4.3.

### A50. The import reviewed: the issuer rule, the imported chip, times in UTC

- **Date:** 2026-11-08
- **Source:** Direct: James, review of A49 on 2026-11-08
- **Change:** amends §9.1; extends §9.6, §9.7
- **Summary:** James confirmed A49, with (2) understood as temporary until the job runner exists, and decided three things. (1) **Which issuer a source is.** A page fetched from another wiki by site alias resolves a registered issuer by the alias, as an issuer's code or one of its providers' slugs, or by the alias's host, which the registry names in an issuer's users API or actor IRIs; an uploaded file resolves one only where `interwikiprefix` names an issuer's code outright, since the file itself is not to be trusted with real accounts, which is why MediaWiki keeps uploads under `prefix>Name`; `triplespace import` resolves `--issuer`, else `--source`, the same way. A registered issuer's accounts keep their numeric keys, and the file's named accounts get actor records with their names where the tenant has none, as adoption records the adopted wiki's accounts (0035 §5); a name the file does not list as an account, and every author of an unregistered source, stays an `imported` surrogate, chaining as before. (2) **An imported or adopted revision is marked as such.** The activity projection keeps the source revision ID and time of a page record that has them, the APIs serve them as `upstream` on activity, revision and diff rows, and the history row and the diff's header carry an **Imported** chip in place of Local, naming the upstream revision and the job in its tooltip, with the job named beside it and linked once `Special:Jobs/{n}` exists; rows projected before this show it after `triplespace rebuild`. (3) **Times are UTC.** A revision's shown source time is kept on the condition that exports write every timestamp in UTC, which the exporter does with `Z`, and that an import reads any offset a file writes into UTC, which the parser does. Chapter text: 10 §6.1, §6.6; 19 §3.4.

Replaced text: 10 §6.1.

### A51. Link marks: repeated links, and a redirect's target in its title

- **Date:** 2026-11-09
- **Source:** Direct: James, ticket SCA-226; how they are switched and written Claude, while building them, 2026-11-09; confirmed by James, 2026-11-13
- **Change:** extends §8
- **Summary:** Internal links gain two marks as CSS hooks, unstyled by Plain: `ts-repeat` on the second and later links to one page within a rendering, and a redirect's target in the link's `title`. Calls made in the building: the marks are an option of the renderer's configuration (`link_marks`), off by default so that `scatter-wikitext`'s output stays MediaWiki's and its goldens hold, and on for the site; fragments do not make a link a different target; the title reads "Old name → New name", the target read from `view.redirect`. Not built: `ts-discussed`, which needs thread status in the links projection, and the assessment class, which needs the view model's assessment field (SCA-222). Chapter text: 10 §5.2.

### A52. The wording of a redirect link's title is an interface message

- **Date:** 2026-11-13
- **Source:** Direct: James, design discussion of 2026-11-13
- **Change:** extends §8
- **Summary:** Confirming A51, James took one change to it: the title a link to a redirect carries, "Old name → New name", is an interface message with the two names as its parameters, not fixed text, so that a wiki whose language reads right to left, or that words it otherwise, can reorder it. The default wording is unchanged. Chapter text: 10 §5.2.

### A53. Remote and Remote talk, 314 and 315

- **Date:** 2026-11-15
- **Source:** 0110 §6
- **Change:** extends §2
- **Summary:** 314 is `Remote`, the namespace of the `remote` keyed type, with normalizer `remote` and model `triplespace-remote`; 315 is its talk namespace. 316–319 stay free. Chapter text: 10 §1.4.

### A54. A tenant's own namespaces take effect

- **Date:** 2026-11-21
- **Source:** Direct: Claude, while building tenant-defined namespaces (SCA-458), 2026-11-21; confirmed by James, 2026-11-21
- **Change:** extends §2
- **Summary:** A tenant `namespace` record with a number rule 4 leaves to tenants adds that namespace to the tenant, where before only a registered number's names could be changed. The record carries the row's kind as `namespace_kind`, since the record's own `kind` is `namespace`. A subject takes an even number and its talk namespace comes with it at the next, a `triplespace-talk` namespace or, for a resolver, a reserved one; a `pages` namespace without models holds `wikitext` and has subpages. Fixing these by rule lets the talk mapping and the subpage check on the ACL path work without reading the tenant's names. The tenant's table is read by the Action API, link extraction, the activity and watch projections and the site, which `siprop=triplespace` tells of the tenant's namespaces as `own_namespaces`. A record rule 4 would refuse adds nothing; the writer and its refusals are SCA-430's. Chapter text: 10 §1.3.

### A55. The site is told the wiki's names for registered namespaces

- **Date:** 2026-12-06
- **Source:** Direct: Claude, while building talk titles in other languages (SCA-672), 2026-12-06; unconfirmed
- **Change:** extends §7
- **Summary:** `siprop=triplespace` reports `namespace_names`: each registered namespace whose local name on the tenant differs from its canonical name, or that has aliases, with its number, `name` and `aliases`. The site recognised a talk title by an English ` talk` ending, so a talk namespace a `namespace` record renames (A37) was read as a document. It now reads a title's namespace from these names, `own_namespaces` (A54) and the registry, and takes a talk page's subject from the namespace number, not from the name. The alternatives were a second request per page view for `siprop=namespaces|namespacealiases`, or dropping the check that spares most titles a lookup; siteinfo is already read for every page. A prefix the site was told nothing of is still read by its ` talk` ending. Chapter text: 10 §1.3.

### A56. An import writes only what its importer may edit or create

- **Date:** 2026-12-07
- **Source:** Direct: Claude, while testing imports against restricted and protected pages, 2026-12-07; confirmed by James, 2026-12-08
- **Change:** amends §9.4
- **Summary:** `action=import`, on the request path and under the runner, writes a page as an edit by the importer does: it needs `edit` on an existing page's chain, `edit` and `createpage` on the title's while no page holds it, and a page a confidential restriction keeps from the importer is not theirs to write, nor is its talk page. Such a page is left out of the job and listed among its rejects, with one reason whatever the cause, as MediaWiki's importer skips a page its user may not edit or create. The census names an existing title only to those who may read the page. Before, §9.4 had it that nothing is refused: a holder of `import` could replace the text of a confidential page, or of a page protected above their level, by importing a newer revision onto its title, and the census told them a confidential title exists. `triplespace import`, the operator's command, is not under this. A queued import whose actor has no account on the tenant fails and writes nothing. Chapter text: 10 §6.4.

Replaced text: 10 §6.4, "Nothing is refused and nothing is renamed."

### A57. A credential registry's user pages are rendered

- **Date:** 2026-12-15
- **Source:** 0122 §6
- **Change:** extends §6
- **Summary:** In a credential registry, `User:` pages are rendered from the account's public links and the credentials awarded to it, and none can be created or edited, refused with `ts-registry-userpage` (10 §3.4; 25 §2.2).

### A58. An import's job records the pages left out before it began

- **Date:** 2026-12-27
- **Source:** Direct: James, design discussion of 2026-12-27
- **Change:** extends §9.4
- **Summary:** The pages `action=import` leaves out because their importer may not write them (A56) are recorded on the job: each is one of its rejected lines, in its `job/rejected-lines` record, and is counted in the `rejected` of its finish record. Until now they were added to the answer after the job had finished, so the job's record and page showed an import with none rejected, and which pages were skipped was lost with the answer. The other choices were to leave that, or to record the count alone and no title. The lines are read as any job's are, by the job's actor and holders of `ts-viewrejects` (0118 A5), and an erasure may take their record (0126 A32). The reason is the same whatever kept the page from the importer, so a reader of the lines learns no more than the importer did. Claude, while building it: a page the import could not read (a content model or format it does not take) was added to the answer the same way and is recorded the same way now; the lines left out before the job began come first among its rejected lines. Chapter text: 10 §6.4.

Replaced text: none.

### A59. An import leaves out a page whose hidden text it would write again, and passes over a file's uploads

- **Date:** 2026-12-30
- **Source:** Direct: Claude, while building the fixes of the 2026-12-29 review of 0126, 2026-12-30; unconfirmed
- **Change:** amends §9.4, A49
- **Summary:** A page whose current text is hidden is left out of an import whose revisions all go behind that text, and is one of the job's rejected lines; the restoring edit of A49 would have written the text again, as a public revision. An import whose newest revision becomes the page's current one is written as before, since it restores nothing. Why the page is left out and the restriction not carried to the copy is 0126 A67. The page is read again under the lock the write takes, and one that was written to, or lost its text, since the job read it is imported from the start, up to eight times, and then left out: an edit that landed in between went behind the restoring edit unseen. And an import onto a `File:` page that has an upload failed whole, because the upload, which is under the page's key, was read as one of its text revisions; it is passed over. Chapter text: 10 §6.4.

Replaced text: none.

### A60. An import tells a revision by its second, and by that alone where its text was erased

- **Date:** 2026-12-30
- **Source:** Direct: Claude, while building the fixes of the second 2026-12-30 review of 0126's branch, 2026-12-30; unconfirmed
- **Change:** amends §9.4, §9.6, A48, A49; extends §9.1
- **Summary:** An import compares the times of revisions in whole seconds, counts a page's moves among its revisions, takes a revision whose text was erased here for present by its second alone, and says how many it passed over so. The second review of 2026-12-30 found the first three of these faults, and the tests of their fixes the fourth. (1) A file writes whole seconds and a revision saved here has the microsecond it was appended at, so the wiki's own export, imported onto its page, wrote the whole history again, with a restoring edit on top and a text that had been hidden among it. The same comparison decides which revision is the newest, so it is in seconds too. An export writes a move as a revision with the text the page then showed, as MediaWiki writes its null revision, and the import passed over moves when it read the page: they count now, for what is present and for what is newest. A text that the source hid comes with no hash, and is present where the page holds any revision of its second. What is lost: two revisions of one second with one text cannot be told apart, so a file that has two where the page has one adds none. To compare IDs was no choice, since a revision's ID here is not the source's, and a file says of neither whose it is. (2) An erased revision has no text left, so none in the file was equal to it, and the file run again wrote the erased text back, public. It is present now where the page holds an erased one of its second, or where a page that was deleted under the title does; the reason, and what it does not reach, is 0126 A77. (3) An author minted for a page that was then left out (A59) stayed in the job's memory when the page's unit of work was undone, so every later page by that author named an actor with no record. The memory is emptied there, as it was where a page is tried again, and the store is asked for those of the pages before. The talk pages, the adoption, the syncs and the loads were read for the same fault and have it not. The pages deleted under a title, and the page an import may write, are looked for by the index on the title's bytes, or each page of a file would cost a scan of the wiki's. (4) `action=import` onto a title that a page was deleted from, and that has another now, failed whole, as the check of A56 read the two as one; the live page is the one it asks. For talk pages (§9.6): a page counted as converted only where its threads were still on its home and the home could be found by its name, so one whose thread was moved, or whose user's surrogate had lost its name to an erasure, was converted a second time, under a second surrogate. Its threads are looked for by the names of its comments and among the surrogates with no name as well; and a page found present mints no surrogate. A name is an author and a minute, so a thread found by one counts only where its `create` names the home the page has now, or another page, and neither it nor its talk page is deleted. By the name alone, as this was first built, a page deleted with its talk page or taken back with its import came back without its discussion, and the talk page of another wiki's user of the same name was left out because both had been sent one message; the last review of the branch found both. Where the thread was deleted with its page and a text of it erased, the talk page is deferred with that reason, and not converted without the erased comment, which its file does not tell apart. Among the surrogates with no name, those of two uploaded files are not told apart, since every upload has one repository, so the second wiki's page is counted as converted there. A section with no signature has no name to be found by, so where such a thread is the page's only one and was moved, the page is converted again. The wiki's own export of a talk page still brings its own threads back as imported ones, as before, since nothing in the file says which they are. Chapter text: 10 §6.1, §6.4, §6.6.

Replaced text: 10 §6.4, "(same timestamp and text hash)" and "a held revision is compared by its shown time and MediaWiki's SHA-1 of its text".

### A61. Every surface writes the tenant's name for a namespace

- **Date:** 2026-12-29
- **Source:** Direct: James, design discussion of 2026-12-29
- **Change:** amends §2, §7
- **Summary:** A page's title is written under the tenant's local name for its namespace on every surface, and the canonical name is always read. James decided it on seeing the site's move form say `Project:Movable` under a heading that said `librarybase:Movable`: "Configurable per tenant. Whatever the choice it should be consistent across surfaces. If not Project, then Project remains available as an alias. Librarybase specifically is Project." The name was already the tenant's to set (the site's name, or the one a `namespace` record fixes) and `Project` already resolved; what changes is that no surface writes the registry's name where the tenant has another. At the server the feeds, logs and the REST activity feed name a page from the tenant's named table (`TenantNames::named`), and `mainpage`, `base` and the export's `<base>` name the main page under it. At the site `titles::page`, the talk tab, `Special:TalkPage`, a talk page's subject and the namespace classes read and write the wiki's names (10 §3.5, §1.3; 22 §1.2). A tenant that wants `Project:` fixes it as the local name by its `namespace` record.

Replaced text: 10 §1.3.

### A62. Project talk follows Project's name, and a move's stored titles are renamed as they are read

- **Date:** 2026-12-29
- **Source:** Direct: Claude, while building the tenant's namespace names on every surface, 2026-12-29; confirmed by James, 2026-12-30
- **Change:** amends §7; extends §4
- **Summary:** Three calls made while building A61. (1) Where no record fixes a name for Project talk, it is Project's local name followed by ` talk`, the fixed one included; before, a tenant that fixed `Project` for namespace 4 kept `<site name> talk` for namespace 5 unless a second record said otherwise. (2) A move's activity row keeps the two titles under the registry's names, and an answer rewrites their prefixes to the tenant's names as it is read (`logparams`, the row's title, the REST activity feed). Stored that way the row is found by `letitle=` and by a page's history whatever the tenant has since named the namespace; storing the local name would orphan every earlier move when a site is renamed, and a migration would have to run at each rename. (3) `namespace_names` always lists Project and Project talk, so the site takes their names from the server and falls back to the site's name only on a wiki that reports none. Not changed: the census of an import (`existing`) still lists titles under the registry's names (10 §3.5, §1.3, §2.5).

Replaced text: 10 §3.5, 10 §1.3.

### A63. An import asks for `editinterface` and `editcontentmodel` where an edit does

- **Date:** 2026-12-30
- **Source:** Direct: Claude, while fixing the findings of the daily review of 2026-12-30, 2026-12-30; confirmed by James, 2026-12-30
- **Change:** amends §9.4; extends A56
- **Summary:** An import needs `editinterface` for a page of the Interface namespace, one that exists or one it would create, and `editcontentmodel` where it would leave a page that exists under another content model. A56 had an import write a page as an edit by the importer does and named `edit` and `createpage` alone, so a holder of `import` who may not edit the interface could write its messages, and one who may not change a content model could change it, from a file. Whoever has `import` from the groups Triplespace ships has both, so only a wiki that defines a group of its own was open to it. (1) What the interface asks is asked with `edit`, on the page's chain or the title's, and is refused with A56's one reason. (2) The content model is asked of what the page is left with, as a revert asks it (0104 A26), and not of each revision: older revisions of another model that go behind the page's current one do not change what it is, and a page the file creates may come under any model its namespace takes, as an edit may create it. The stricter reading, a right for every record that names another model, would refuse a page's own history where the page has changed its model once. (3) Whether the model would change is known only when the file's revisions are held against the page's, so the job refuses it, under the lock the write takes, and says so in words of its own: the page is one the importer may read and edit, so the reason tells them nothing they could not see. `triplespace import`, the operator's command, is under neither. Chapter text: 10 §6.4; 09 §9.5.

Replaced text: none.
