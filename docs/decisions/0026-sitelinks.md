# 0026. Sitelinks are URLs

- **Status:** Proposed
- **Date:** 2026-09-27
- **Updated:** 2027-01-01 (A27)
- **Author:** James Hare / Claude Fable
- **Uses:** [0016](0016-permissions-and-access-control.md), [0022](0022-federation.md), [Wikibase contract](../api/wikibase-compat.md), [MediaWiki API contract](../api/mediawiki-compat.md)

## Context

A Wikibase **sitelink** ties an item to one page on one wiki: `{"site": "enwiki", "title": "Douglas Adams", "badges": ["Q17437798"]}`. The `site` is an ID from the wiki's `sites` table, which the operator fills from Wikimedia's site matrix or by hand; the title is a page title on that wiki; the URL is derived from the site's article path. Two invariants follow: an item has at most one sitelink per site, and a (site, title) pair belongs to at most one item. The RDF form ([wikibase-compat.md §5.2](../api/wikibase-compat.md)) is a `schema:Article` node at the page's URL with `schema:about`, `schema:isPartOf`, `schema:inLanguage`, `schema:name` and `wikibase:badge`.

The 2026-09-27 review found that no ADR registers sites. [0002](0002-source-graphs-and-mass-ingest.md) §3 reconciles sitelinks "one per site" and [0013](0013-postgres-storage.md) §5.2 stores them keyed by `(site, title)`, but which site IDs exist, and what URL each maps to, was never settled, and the `site` config kind of [0015](0015-record-format-and-partition-registry.md) §3 is already taken by scalar settings.

James's proposal is to drop the site table: **any valid URL can be a sitelink.** A tenant that describes museum collections links a record page on the museum's site; a tenant that describes software links a repository. Wikipedia articles are one case among many. Which hosts a tenant permits is its own policy, and a farm may impose a spam blocklist over every tenant.

Two constraints shape the rest. The **host of a URL is a Domain** ([0009](0009-keyed-entity-types-and-domain.md)), with a normalizer, a hierarchy and a searchable parent list already defined, so allow and deny lists can be lists of Domain keys, and "everything linked to this site" is a question about a Domain. And **MediaWiki clients read `sitelinks` as a map keyed by site ID** ([wikibase-compat.md §3.1](../api/wikibase-compat.md)), so whatever a site ID becomes, an item must have at most one link per key.

## Decision

### 1. A sitelink is a normalized URL, with badges

*Current text: [06](../architecture/06-statements-and-properties.md) §4.1, §4.6.*

### 2. The host is the site ID; one link per host; one item per URL

*Current text: [06](../architecture/06-statements-and-properties.md) §4.2, §4.3, §4.6.*

### 3. Allow and deny lists (extends 0015 §3 and 0018 §3)

*Current text: [06](../architecture/06-statements-and-properties.md) §4.4; [21](../architecture/21-special-pages.md) §3.2.*

### 4. Reconciliation (amends 0002 §3)

*Current text: [06](../architecture/06-statements-and-properties.md) §4.5; [21](../architecture/21-special-pages.md) §3.2.*

### 5. Sitelinks and Domains (extends 0009 §5)

*Current text: [04](../architecture/04-entities-and-identifiers.md) §3.6.*

### 6. Storage (amends 0013 §5.2)

*Current text: [03](../architecture/03-storage-caches-and-search.md) §4.3, §5.*

### 7. API (extends 0012 §4 and §5)

*Current text: [18](../architecture/18-api.md) §2.2, §2.3, §3.2, §3.4, §3.5.*

### 8. RDF

*Current text: [02](../architecture/02-graphs-rdf-and-query.md) §5.5.*

### 9. UI (extends 0010 §2)

*Current text: [19](../architecture/19-site-ui.md) §6.4.*

### 10. Crates (amends 0005 §2)

*Current text: [22](../architecture/22-crates-and-stack.md) §2.1.*

## Consequences

- **No site table to administer.** A tenant links what it likes within its lists, and a farm keeps spam out for everyone.
- **Wikidata tooling keeps working** for the sites it knows, because aliases give those hosts their MediaWiki IDs and titles. For everything else the tooling sees a host as a site ID and a path as a title, which is a shape it has not seen but can read.
- **Both Wikibase invariants survive**, with host in place of site: one link per host per item, one item per URL.
- **Sitelinks join the Domain hierarchy.** "Everything linked to this site" is one indexed query, and a list entry for a zone covers its hosts.
- **Lists shape the resolved view**, so policy applies to mirrored data as well as local data without touching any source graph.
- **URL normalization is a compatibility commitment.** Changing it later changes which links are equal; it is fixed here and its edge cases are tested against a corpus before release.
- **Statements still carry URLs of their own** (the `url` data type). A sitelink says "this page is about this item"; a `url` statement says whatever its property says. The two are not merged.

## Open questions

- **Q1. Liveness.** Whether to check that a linked URL resolves, at write or periodically, and what to do when it stops.
- **Q2. Titles for non-wiki links.** Whether to fetch a page's `<title>` for display, or leave the path as the title.
- **Q3. Trailing slashes and case.** Whether hosts that treat `/Foo` and `/Foo/` alike should be foldable per host, and whether a site alias should declare case-insensitivity.
- **Q4. Links to other tenants and instances.** *Settled by A2.*
- **Q5. Language for non-aliased hosts**, so that `schema:inLanguage` can be emitted more often.
- **Q6. Whether a sitelink should make its host's Domain present** (§5), for tenants that treat their linked sites as data.

## References

- [Wikibase data model: Sitelinks](https://www.mediawiki.org/wiki/Wikibase/DataModel#Sitelinks) and [Wikibase RDF: sitelinks](https://www.mediawiki.org/wiki/Wikibase/Indexing/RDF_Dump_Format#Sitelinks)
- [Manual:Sites table](https://www.mediawiki.org/wiki/Manual:Sites_table) and [API:Sitematrix](https://www.mediawiki.org/wiki/API:Sitematrix)
- [WHATWG URL Standard](https://url.spec.whatwg.org/) and [RFC 3986 §6.2.2 — syntax-based normalization](https://www.rfc-editor.org/rfc/rfc3986#section-6.2.2)
- [`url` crate](https://crates.io/crates/url)
- `docs/registry/sites.toml`

## Amendment log

### A1. Crate table

- **Date:** 2026-09-27
- **Source:** 0005 §2
- **Change:** supersedes §10
- **Summary:** 0005 §2 is the one crate table CI checks, and carries every change this section listed (0005 A22).

Replaced text: §10 of this ADR.

### A2. Decisions of 2026-09-27 (evening)

- **Date:** 2026-09-27
- **Source:** Direct: James, decisions of 2026-09-27 (evening)
- **Change:** extends §2
- **Summary:** Tenant sitelinks (decision 14): a sitelink to another tenant's entity page is a plain sitelink, asserting nothing about identity, like a link to any page. An editor who means "this is Librarybase's Q6" writes `same-as` to `LBQ6`; the two are different statements and the UI does not convert one into the other. This settled Q4.

### A3. Links to the tenant's own pages

- **Date:** 2026-09-29
- **Source:** 0038 §6
- **Change:** amends §1; extends §2
- **Summary:** By section:
  - §1: A sitelink in the local graph whose host is one the tenant is served at is stored by page ID, not URL. Its URL and title are derived from the page's current title, so a move does not break it; a title with no page is refused with `ts-sitelink-no-page`.
  - §2: A tenant registers a site alias for its own host, so that `wbgetentities` by `sites` and `titles`, `wbsetsitelink` and `Special:ItemByTitle` reach an item from a local page's title. The one-link-per-host and one-item-per-URL invariants make that pairing one-to-one.

Replaced text: §1 of this ADR.

### A4. Converted to the 0050 format

- **Date:** 2026-10-01
- **Source:** 0050 §13
- **Change:** consolidates §1–2, §10
- **Summary:** A1–A3 were folded into the Decision. The open questions were numbered. No decision changed. Before this, A3 was two blockquotes and A2 a struck question with a note. The file before conversion is commit `0b26a3a`.

### A5. The page node is the sitelink node for a paired page

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** amends §8
- **Summary:** For a page paired with an item (0038 §6, §11) the `schema:Article` node is the page node `{base}/page/{id}`, also typed `schema:WebPage`, with the URL as `schema:url`; every other sitelink keeps wikibase-compat §5.2's shape, where the node is the page's URL. (PENDING A20)

Replaced text: §8 of this ADR.

### A6. Current text relocated to the architecture chapters

- **Date:** 2026-10-09
- **Source:** 0050 §14
- **Change:** relocates §1–§10

### A7. One URL across entities: local wins, and the projection never fails

- **Date:** 2026-10-09
- **Source:** Direct: James, design review of 2026-10-09
- **Change:** extends §2, §4
- **Summary:** Where two entities hold one normalized URL in different graphs, a local link on one and a mirrored link on the other, the local link wins: the mirrored link is dropped from the resolved view, `view.sitelink` keeps the one-item-per-URL invariant of §2, and the dropped link is listed for maintenance beside the corrections of 0002 §7 so an editor can see what upstream says; between two mirrored links the provider order decides. The sitelink projection never fails on such a conflict: a sync batch that brings a colliding link is applied and the collision is resolved by the rule, not reported as an error of the batch. A local write that would collide with a mirrored link on another item is refused at write naming that item, since the one-item-per-URL check reads the resolved view, so the rule only ever decides between what a sync brought and what a tenant already holds. The normalizer-change rule of the same row (a per-property rebuild job, the rendering version bumped, `value_key` rows carrying the normalizer version) is logged in 0004 §7. The ledger named §5 (Sitelinks and Domains), whose chapter text did not change; the fold is in 06 §4.2 and §4.5, which hold §2 and §4. Nothing is contradicted, so this is an extension. (REVIEW G33)

### A8. A stray `%` does not gain an escape from a decoded digit

- **Date:** 2026-11-06
- **Source:** Direct: Claude, while fixing the URL normalizer's idempotence (CI run 42331701027), 2026-11-06; unconfirmed
- **Change:** extends §1
- **Summary:** Step 4 decodes escaped unreserved characters, and the hex digits are unreserved, so a `%` not followed by two hex digits could become an escape after one pass and change on the next (`%%30a` → `%0a` → `%0A`): the normalized form was not a fixed point. An escaped hex digit that would complete a triplet with such a stray `%` now stays encoded (`%%30a` is its own key). The call for James is that a malformed `%` is kept as written, as the WHATWG parser keeps it, rather than encoded as `%25` or refused. Folded at 06 §4.1.

### A9. The site aliases are generated

- **Date:** 2026-11-15
- **Source:** 0110 §5
- **Change:** extends §2
- **Summary:** `tools/sites_gen.py` writes `sites.toml` from Wikimedia's site matrix: every public wiki, closed and fishbowl wikis included and private wikis left out, with group `special` for the matrix's specials. The same entries are the `wikimedia` host's site list, from which remote keys take their links. Chapter text: 06 §4.3.

### A10. A sitelink's badges are the badge registry's

- **Date:** 2026-11-22
- **Source:** 0114 §5
- **Change:** amends §1
- **Summary:** The items a sitelink's `badges` may name are the `stored` badges of `badges.toml` and of the tenant's `badges.local`, not a `site` setting, which was never registered. A local write naming another item is refused; a mirrored sitelink keeps what upstream gave it. Chapter text: 06 §4.1.

Replaced text: 06 §4.1.

### A11. The sitelink table is keyed by URL and entity, and a lookup decides who has a page

- **Date:** 2026-12-31
- **Source:** Direct: Claude, while building the sitelinks of SCA-271, 2026-12-31; unconfirmed
- **Change:** amends §2, §4, §6
- **Summary:** `view.sitelink` has a row per URL and entity, with the graph the link is from, in place of one row per URL and a unique host per entity. A sync brings the item a link moved to before or after the one it left, so with one row per URL composition would have to fail, or keep whichever came last, and a link that lost would not come back when the winner let go. The rule of A7 is applied by the lookup instead: local, then provider order, then the lowest ID. Four choices follow. The check on a write leaves out the subject's cluster and a `same-as` of the same edit, and does not name an item the caller may not read. Only links the edit changes are checked. Two edits at the same moment can both pass, as in Wikibase, since the check is not in the write's unit of work. A URL over 2,000 bytes has no row and is refused on a local write. Not built: dropping a losing mirrored link from the resolved JSON and listing it for maintenance, the union of badges (§4), the lists of §3, a tenant's own aliases and links by page ID (§1, §2), and the check on a bulk load or import. Chapter text: 03 §4.3; 06 §4.2, §4.5.

Replaced text: 03 §4.3; 06 §4.5.

### A12. A link in the log keeps a URL its site and title do not give

- **Date:** 2026-12-31
- **Source:** Direct: Claude, while building the sitelinks of SCA-271, 2026-12-31; unconfirmed
- **Change:** extends §1, §2
- **Summary:** A sitelink in a change set may carry `url`, written only where the site and title do not give the URL back: another scheme than `https`, a port, or a page of an aliased host outside its article path. Without it such a link would come back as a different page. Records without the member read as before. Titles of an aliased site are put in MediaWiki's form with no request to the site, where Wikibase asks the site and refuses a page that does not exist. Chapter text: 06 §4.3.

Replaced text: none.

### A13. A mirror's sitelink can be replaced, and removing it is refused

- **Date:** 2026-12-31
- **Source:** Direct: Claude, while building the sitelinks of SCA-271, 2026-12-31; unconfirmed
- **Change:** extends §7
- **Summary:** `wbsetsitelink` refuses to remove a link that only a mirror gives, with `ts-foreign-sitelink`, since no operation suppresses one: `override` acts on statements, and an answer of success for a link that stays would be false. `wbeditentity` keeps its own rule for mirrored content, under which such a removal changes nothing. The other choice is a `sitelink` form of `override`, which §4 describes and 18 §2.5 names. Chapter text: 18 §2.3 (`action-api.toml`).

Replaced text: none.

### A14. A rollback and a job's revert ask who has the page

- **Date:** 2026-12-31
- **Source:** Direct: Claude, while building the fixes of the 2026-12-31 review, 2026-12-31; unconfirmed
- **Change:** extends §2 (A11)
- **Summary:** An edit that gives an item a page another item has is refused (A11), and a rollback and the revert of a job wrote the same link unasked: where an item had let a page go and another had taken it, putting the first back left two items with one page. Both now ask what an edit asks, of the links their operations add or change alone. (1) `action=rollback` is refused with `sitelink-conflict`, naming the other item to a caller who may read it, and writes nothing; nothing is rolled back in part, since a rollback is written together or not at all (0117 §1). (2) A job's revert, and `Special:Nuke`, list the record or the entity as left, with a reason that names neither the page nor the item, because the job's record keeps it. A job that moved a page from one item to another is still taken back whole, since its records are undone newest first and the page is free by the time the first item gets it back. (3) They read what is composed, as the edit's check does, so an edit of another item at the same moment can still pass. (4) An undeletion of an item is not asked: it edits no link, and the lookup decides who has the page (06 §4.5). Chapter text: 06 §4.2; 05 §3.3; 09 §6.7.

Replaced text: none.

### A15. A bulk job asks who has the page, of its own lines too

- **Date:** 2027-01-01
- **Source:** Direct: Claude, while building the sitelinks of SCA-271, 2027-01-01; unconfirmed
- **Change:** extends §2 (A11)
- **Summary:** A bulk job's operations pass the check an edit passes: a line that gives an item a page another item has is a reject, and fails an atomic batch. (1) A job's records are not composed while it runs, so the view is read together with what the job has written: what one line gives is taken for the next, and what one line takes away is free. What a rejected line would have given was never given. (2) Lines are read in order, in an atomic batch as well, so a job that moves a page says the removal first. (3) A `same-as` counts on whichever line of the job it is, and not only on an earlier one. (4) The reason names the site alone, since the job's record keeps it, as with a revert (A14). (5) A link named by a host that has a site alias is written under the alias, and two links to one host in one operation are refused: under two names both would have been stored. (6) Not checked on a bulk job: the allowed schemes, and whether a badge is one the tenant has. (7) An adoption is not asked. Its revisions are the source's history, in which a page may pass from one item to another, and refusing one would leave the copy incomplete; where an adopted link meets a mirror's, §4 decides. An import brings no entity, and a mirror's or a source's sync is never refused (§4). Chapter text: 06 §4.2; 05 §3.5.

Replaced text: none.

### A16. A link that lost its page is not shown, and comes back

- **Date:** 2027-01-01
- **Source:** Direct: Claude, while building the sitelinks of SCA-271, 2027-01-01; unconfirmed
- **Change:** extends §4 (A7)
- **Summary:** A mirrored link whose page another entity has by §4's rule is left out of the entity's resolved view, which A7 decided and A11 left unbuilt. Its row of `view.sitelink` stays, and that is what brings it back. (1) Who has a page depends on other entities, so a change to one's links queues the composition of the others that hold the page by another graph, and a tenant whose own link wins gets an overlay row of the mirrored entity, as for a projected statement (0116 §5, §6). The worker takes the row away once the entity reads as the shared one again (0082 A4). (2) Two links of one mirror both stay, since a sync is between the two and no order of graphs decides. (3) An entity that not everyone may read drops no link of another, or the missing link would tell of it; the other choice is to drop it all the same, which agrees with the lookup of a reader who may see the winner. (4) Two transactions that give two entities one page at the same moment may each miss the other, and the loser then shows the link in what is cached of it, and in the update stream, until it is next composed; a lock on the URL would close this, at a cost to every sync. A mirrored item that a tenant has hidden can do the same there, where a sync later gives it a page that another mirrored item links to: the tenant has no row of that other item, and reads the shared one, which lost the link. (5) The list for maintenance is a report of its own, `Special:SitelinkConflicts`, and not a part of `Special:Corrections`, which is not built and lists what a tenant asserted; it lists what a local link dropped, and not what one mirror dropped of another's. (6) A read of an entity with a mirrored link asks one more indexed question, and a sync's block two. Chapter text: 06 §4.5; 03 §4.3, §6.2, §7, §9.9, §9.10; 21 §3.2.

Replaced text: none.

### A17. The lists of hosts are settings

- **Date:** 2027-01-01
- **Source:** Direct: James, design discussion of 2027-01-01
- **Change:** amends §3
- **Summary:** The lists of hosts an item may link to are kept as settings: the farm's blocklist, which no tenant can override, and each tenant's mode and list. They are on the settings pages that are there already, with their locks and their log of changes, and the config kind `sitelink-policy`, which was never built, is retired. The other choice was to build that kind, with a page and a route of its own, for the same three values. The settings are `sitelinks.denied_hosts`, `sitelinks.mode` and `sitelinks.hosts`. Chapter text: 06 §4.4; 23 §1.3, §2.2, §3.2, §3.3.

Replaced text: 06 §4.4.

### A18. The lists are applied when an entity is read

- **Date:** 2027-01-01
- **Source:** Direct: Claude, while building the lists of SCA-271, 2027-01-01; unconfirmed
- **Change:** amends §3, §6; extends §7, §8
- **Summary:** A link to a refused host is taken out as the last step of reading an entity, and nothing stored changes with a list. The text had composition apply the lists, so that a change of one would compose again every entity that links to a host it names, for each tenant: a farm that refuses a host with a million mirrored links would write as many rows, and show the links until it was done. Read through the lists, a change holds from the next request, both ways. The cost is one check of each link of each entity read, against lists held in memory. Choices made with it: (1) a write is refused only for the links it adds or moves, and a rollback, a job's revert, an adoption and a sync are not refused, since what they bring is recorded and then not shown; (2) an edit starts from the local graph's refused links, so that it keeps them and an editor can remove one that no reader is shown; (3) a source graph, a revision and a diff are not read through the lists, since each says what was written; (4) a change moves the L0 epoch and queues the tag of each tenant whose lists changed, and so every public answer of the tenant is fetched again once; (5) in `deny` mode with an empty list nothing may be linked, the tenant's own host included; (6) where the farm's list and the tenant's both refuse a host, the farm's is named, so that an editor does not ask the tenant to permit what it cannot; (7) the links the lists leave stranded are a report of their own, `Special:DeniedSitelinks`, and a mirror's are not on it; (8) the count of sitelinks is left out of the RDF of a tenant with a list of its own, and its update stream begins a new epoch when that list changes (0032 A27). Chapter text: 06 §4.4; 03 §4.3, §9.6, §12.2; 02 §5.5, §6.2; 21 §3.2.

Replaced text: 06 §4.4; 03 §4.3.

### A19. With a shared cache, a link that lost its page is shown until the worker has run

- **Date:** 2027-01-01
- **Source:** Direct: Claude, while testing the lists of SCA-271 with a shared cache, 2027-01-01; unconfirmed
- **Change:** extends §4 (A16)
- **Summary:** A mirrored link that lost its page to a tenant's own can still be shown for a while where the instance has a shared cache: from the sync that brings it until the worker has composed the tenant's overlay row. The tenant has no row of the item until then, so it reads the entry every tenant shares, which is made without any tenant's links. Without the cache, A16 holds at once. The wait is the worker's queue, seconds as a rule and longer after a large sync. The lookup, the check on a write and the report are right throughout. The other choice is to ask on each read of a shared entry whether a link of the tenant's wins, which is one more indexed question for each item read, and the cache is there to avoid those. Chapter text: 06 §4.5.

Replaced text: none.

### A20. A tenant's own site aliases are a setting

- **Date:** 2027-01-01
- **Source:** Direct: James, design discussion of 2027-01-01
- **Change:** amends §2
- **Summary:** A tenant's own site aliases are kept as one list in the setting `sitelinks.aliases`, on the settings page that is there already, with its lock and its log of changes, as the lists of hosts are (A17). The config kind `site-alias`, one record for each alias, was never built and is retired. That kind would have suited a tenant with hundreds of aliases or more, and needed a route and a page of its own; the list suits tens. Chapter text: 06 §4.3; 23 §2.2, §3.2; 04 §3.11, §3.12.

Replaced text: 06 §4.3, §4.6; 23 §2.2; 04 §3.11, §3.12.

### A21. A link is stored by its host, and a tenant's alias is applied when it is read

- **Date:** 2027-01-01
- **Source:** Direct: Claude, while building the site aliases of SCA-271, 2027-01-01; unconfirmed
- **Change:** extends §2, §6, §7, §8
- **Summary:** Nothing is stored under a tenant's own alias: a link named by one is stored by its host, and is put under the alias in the step of a read that applies the lists of hosts (A18). Stored under the alias, every link would lose its page on the day the alias was changed or taken away, and an alias added later would leave the links there already under the host. Choices made with it: (1) an alias cannot take the site ID or the host of one in `sites.toml`, as a tenant's badge cannot take a registry badge's item, and where a later `sites.toml` takes a tenant's, the registry's stands; (2) a site ID has no dot, so that it is never read as a host; (3) an alias may say that its site's titles are case-sensitive, a field §2 did not have, since a title is otherwise upper-cased and would name another page; (4) it has no site group, which is Wikimedia's; (5) a source graph, a revision and a diff name the host, since each says what was written; (6) an import by `interwikisource` takes the aliases of `sites.toml` alone, since the server sends the request and a tenant's alias could point it at a host inside the installation's network; (7) a change moves the L0 epoch, queues the tenant's tag and begins a new epoch of its update stream, as a change of its list of hosts does (0014 A54, 0032 A28); (8) a mirror's link under its upstream's own name for the site is under the tenant's alias too, and where an entity has a local link to the same host both are shown, the mirror's under that name, since the two are merged by site ID before the aliases are applied. Chapter text: 06 §4.3; 03 §4.3; 02 §5.5; 18 §2.3; 21 §4.3.

Replaced text: 18 §2.3; 21 §4.3.

### A22. What building the sitelink routes of the REST API settled

- **Date:** 2027-01-01
- **Source:** Direct: Claude, while building the sitelink routes of SCA-271, 2027-01-01; unconfirmed
- **Change:** extends §6, §7
- **Summary:** The five routes of §7 are built over the code `wbsetsitelink` runs, so that the two cannot come to differ. Choices made with them: (1) `PUT` replaces a link whole, so that badges left out are none, as HTTP and the Wikibase REST API have it, where `wbsetsitelink` keeps them; the cost is that a client moving from one to the other must send the badges it wants kept; (2) `{host}` takes an alias's ID too, the tenant's own included, as `linksite` does; (3) a field a write does not know is refused, so that a misspelled `baserevid` does not pass for none; (4) a mirror's link that `DELETE` is asked to remove is `409` and not `403`, since no right would allow it; (5) the listing answers links and not entities, so that an item with links to two hosts beneath one domain is listed for each, in the order of the hosts; (6) a link no reader is shown is left out after its page is read, so a page may come short or empty with more to follow: counting only what is shown would read without bound under a tenant whose lists refuse most of what its mirrors link to; (7) a URL is looked up under the other of `http` and `https` where its own has no item, as the lookup by `sites` and `titles` does; (8) the index of hosts holds them backwards, in place of the one by host, so that the hosts beneath a domain are one range; the update stream's queue for a change of the farm's list reads it too. Chapter text: 18 §3.5, §3.2; 03 §4.3.

Replaced text: 18 §3.2; 03 §4.3.

### A23. A link has the badges of every graph that links its page

- **Date:** 2027-01-01
- **Source:** Direct: Claude, while building the merging of badges of SCA-271, 2027-01-01; unconfirmed
- **Change:** extends §4; amends §7
- **Summary:** The union of badges, which §4 decided and A11 left unbuilt, is taken over the graphs whose link is to the page shown, and not over every graph with a link to the host: "featured article" is said of one page, and a wiki that links another page of the host would claim it of that one. The choices made with it follow. (1) The local graph is given only the badges no other graph gives the page, so that a badge the upstream takes off goes here too; stored whole, each edit of a badge would have kept the mirror's for good. (2) Badges asked for that leave out a mirror's are refused by `wbsetsitelink` and `PUT`, as removing its link is (A13), since the badge would be shown all the same. `wbeditentity` leaves it and says nothing, as it does for the link: a client sends back the whole entity it read, and one read before a sync must not fail. (3) `PUT` with badges left out is taken as none of the wiki's own, where A22 had it as none, so that such a request can be met on a mirrored page and sent twice. (4) A wiki that adds a badge to a mirrored link has a link of its own from then on, which does not follow the mirror's to another page; a badge held apart from its link would need a form of `add` that the change-set format lacks. (5) Badges are compared by cluster when an entity is composed, and a badge whose item joins a cluster later queues nothing, so that two badges that became one may both be shown until the entity is next composed. An installation that already holds entities needs `triplespace rebuild` for links of two graphs to one page. Still not built of §4: the form of `override` that suppresses a mirrored link or badge. Chapter text: 06 §4.5; 05 §1.5; 18 §3.5, §2.3 (`action-api.toml`).

Replaced text: 18 §3.5; 06 §4.5.

### A24. What `siteinfo` says of sitelinks

- **Date:** 2027-01-01
- **Source:** Direct: Claude, while building `siteinfo`'s `sitelinks` block for SCA-271, 2027-01-01; unconfirmed
- **Change:** extends §7
- **Summary:** `alias_count` counts every alias a sitelink can be named by on the wiki, those of `sites.toml` and the wiki's own, since a tool that reads it wants to know whether site IDs work here and not who added them; an alias passed over (A21) is not counted. The lists of hosts are not reported, as §7 has it, and neither is that the farm has one: a tool that gets `allow` may still be refused, with `ts-sitelink-denied`, which names the list. An outsider of a private wiki is given none of the block. `sitelinks.mode` and `sitelinks.schemes` are marked `reported` in `settings.toml`. Chapter text: 18 §2.2.

### A25. A mirrored link to the tenant's own page is decided and listed on that tenant

- **Date:** 2027-01-01
- **Source:** Direct: Claude, while fixing the findings of the 2027-01-01 review, 2027-01-01; unconfirmed
- **Change:** extends §4 (A16, A19)
- **Summary:** A mirror names a page of the tenant's own by a title, and the tenant's item by the page's address (0038 A20), so the two rows of `view.sitelink` have different keys. The lookup and the check of a write ask for both; the queue and the report did not. (1) A change to a shared row whose link is to some tenant's host has the worker compose the mirrored entity on that tenant, which A16 does for two rows with one key. Without it, and with a shared cache, the link that lost stayed until something else changed, and not for the worker's wait alone, as A19 says. The cost is one read of the tenants' bases for each batch of shared entities whose links changed. (2) A mirror's link by a title that redirects to the page is decided again too when the tenant's item takes the page or lets it go, and when the page is deleted, restricted or comes back. One thing is left: where the redirect itself is made, changed or deleted afterwards, the mirrored link is decided when either entity is next composed, or by a rebuild. (3) `Special:SitelinkConflicts` lists such a link, under the URL the mirror has, which for every other host is the one both have. The address, which is what the tenant's row says, would tell an editor neither the page's name nor what upstream says. A page that not everyone may read is not listed, since the link to it has lost to nothing. Chapter text: 06 §4.5, §4.6; 21 §3.2.

Replaced text: 21 §3.2.

### A26. A mirror's link to the tenant's own page stays the mirror's when it is sent back

- **Date:** 2027-01-01
- **Source:** Direct: Claude, while fixing the findings of the 2027-01-01 review, 2027-01-01; unconfirmed
- **Change:** extends §7
- **Summary:** `wbeditentity` leaves a link as it is stored where what is sent is the link as the entity's JSON gives it, or another name of the same URL, and asks which page of the tenant's own it names only after that. On a tenant with an alias for its own host, a mirror's link whose title is not in the form a title is read into, `/wiki/foo` for `Foo`, came back from a client as another page's. It became a local link by the page's address, or the whole edit was refused with `ts-sitelink-no-page` where there is no such page. For other hosts a link named again already stood as it was. So to make such a link the tenant's own, as for any host, takes `wbsetsitelink` or `PUT`. The same holds for a link of the tenant's own that was stored by its URL before 0038 A20: `wbeditentity` no longer turns it into an address as it is sent back. Chapter text: 06 §4.6.

Replaced text: none.

### A27. A link that is stored and not shown is answered as it is stored

- **Date:** 2027-01-01
- **Source:** Direct: Claude, while fixing the findings of the 2027-01-01 review, 2027-01-01; unconfirmed
- **Change:** extends §7 (A13, A22)
- **Summary:** A write that leaves a link the local graph holds and no reader is shown, its page being deleted or not public or its host refused, answers with that link and not with `removed`, or `null` over REST: an answer that says a link is gone when it stays is false, which A13 refused for a removal. It happens where the badges alone are changed. The link is given with the badges it now has, as the source graph has it: a page of the tenant's own under its address, since its title may not be for everyone. The answer does not say that the link is not shown; a field that does was considered, and would be one no client knows. Chapter text: 18 §3.5, §2.3 (`action-api.toml`).

Replaced text: none.
