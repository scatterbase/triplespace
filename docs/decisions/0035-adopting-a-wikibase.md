# 0035. Adopting an existing Wikibase as a tenant

- **Status:** Proposed
- **Date:** 2026-09-28
- **Updated:** 2027-01-01 (A23)
- **Author:** James Hare / Claude Fable
- **Uses:** [0024](0024-subsidiary-accounts.md), [Wikibase contract](../api/wikibase-compat.md)

## Context

The first deployment is Librarybase: a MediaWiki+Wikibase with about 350,000 entities whose `Q` and `P` numbers are cited outside it, in URLs, in citation data and, once other tenants read it, as `LBQ` and `LBP` ([0018](0018-tenants.md) §5); whose user IDs attribute its history; and whose revision IDs are in `oldid=` permalinks.

[0018](0018-tenants.md) §1 and §5 settle what those numbers *mean* on Triplespace: the tenant's `local` partition is the source of provider `LB`; `Q6` at home is `LBQ6` to every other tenant and instance; the rewrite happens on read; a provider the instance itself hosts has no mirror partition and no sync job. Nothing here changes that.

What no ADR gives is a way to *write* `Q6` into the tenant's `local` partition with that number. The three ways into a local partition all allocate:

- the editor path, where `wbeditentity` with `new=item` mints the next ID;
- bulk `create` ([0002](0002-source-graphs-and-mass-ingest.md) §8.5), where the server allocates IDs and the caller names new entities by temporary refs and match keys;
- wholesale replacement, allowed only against an explicit base revision ([0002](0002-source-graphs-and-mass-ingest.md) §8.2), which a first load has no base for.

[0018](0018-tenants.md) §10 moves a tenant between two Triplespace instances, as an export bundle whose headers already carry every ID; a MediaWiki wiki has no log, no headers and no key chain. [0008](0008-namespaces-and-document-pages.md) §9 imports *pages* from a MediaWiki XML export with full history and original attribution, and says nothing about entities.

One alternative needs no new operation and was rejected: load the old wiki into `mirror/librarybase` as if it were any foreign Wikibase, and rely on the read rewrite of 0018 §5 to show `LBQ6` as `Q6` at home. It puts the wiki's own data in a mirror partition, which 0018 §5 says a hosted provider tenant never has; every later edit becomes an overlay on a mirror of oneself; and it still needs a materialize-into-local step, which is the operation this ADR defines under another name.

## Decision

### 1. Adoption (extends 0018 §1 and §5)

*Current text: [05](../architecture/05-providers-and-ingest.md) §7.1, §8.3.*

### 2. Preconditions and the job

*Current text: [05](../architecture/05-providers-and-ingest.md) §7.2.*

### 3. The `adopt` operation (amends 0002 §8.2 and §8.5)

*Current text: [05](../architecture/05-providers-and-ingest.md) §3.2, §3.9, §7.3.*

### 4. Sequence floors (extends 0013 §6; amends 0015 §2 and 0007 §3)

*Current text: [05](../architecture/05-providers-and-ingest.md) §7.4.*

### 5. Accounts (amends 0007 §3 and 0016 §3; uses 0018 §4 and §10)

*Current text: [07](../architecture/07-actors-and-accounts.md) §2.5.*

### 6. Provenance and log events (amends 0011 §6.1; extends 0012 §5)

*Current text: [16](../architecture/16-logs-feeds-and-notifications.md) §2.2, §2.3.*

### 7. History

*Current text: [05](../architecture/05-providers-and-ingest.md) §7.5, §8.3.*

### 8. Crates (amends 0005 §2 and §7)

*Current text: [22](../architecture/22-crates-and-stack.md) §2.1, §3.1.*

## Consequences

- **Librarybase keeps every number.** Entity, page, revision, log and user IDs survive, and every external citation of `Q6`, `pageid=12` or `oldid=41877` keeps its meaning.
- **Adoption is a one-way door.** The source must be read-only before the final dump, and afterwards the wiki changes only through edits here. There is no second adoption and no sync.
- **Floors leave gaps.** The first entity created after adoption takes a number above the source's counter, not above its highest surviving ID. That is the same rule Wikibase itself follows.
- **Adopted accounts exist without holders.** Every source user has a tenant account and a contributions page from the day of adoption, and none can log in until reclaimed. This is the same state a moved tenant's accounts are in under [0018](0018-tenants.md) §10.
- **Current-state adoption forecloses in-order history** (§7). A tenant that wants its history in `local`, revision by revision, must adopt with the history dump in hand.
- **The history comes with the wiki** (A12). Every revision the source kept arrives in the one job under its own number, time, author and summary, so histories, contributions, diffs and `oldid=` links read as they did on the source from the first day. An adoption writes one record per revision rather than one per entity, and takes longer by that ratio.
- **What the source hid stays hidden, and what it deleted stays out** (A14). A revision-deleted part is absent from the record and shown as suppressed; a deleted page is not adopted, and its numbers are still never reused.
- ~~**The log-granularity residue of 0005 narrows.** `adopt` is the whole-entity write to the local graph; whether an ordinary edit may replace an entity against a base revision remains open there.~~ *`create-or-add` with `overwrite` and a base revision replaces an entity; `adopt` is the one whole-entity write that needs no base revision (A6).*

## Open questions

- **Q1. History for tenants that have not yet adopted.** *Settled by A12.*
- **Q2. Pages in the same job.** *Settled by A13.*
- **Q3. Vouching.** *Settled by [0088](0088-external-identity-providers.md) §8.*
- **Q4. Sitelinks.** A source's `wb_items_per_site` rows are site IDs and titles; they become URLs through the site aliases of [0026](0026-sitelinks.md) §2, and a site ID the registry does not know is a reject. Whether adoption should register unknown site IDs as aliases on the fly is open.

## References

- [0018 — Tenants](0018-tenants.md) §5 (a tenant as a provider) and §10 (moving a tenant)
- [0008 — Namespaces and document pages](0008-namespaces-and-document-pages.md) §9 (importing pages)
- [Manual:Importing XML dumps](https://www.mediawiki.org/wiki/Manual:Importing_XML_dumps) and [Manual:Log actions](https://www.mediawiki.org/wiki/Manual:Log_actions) (`import/upload`, `import/interwiki`)
- [Wikibase `wb_id_counters`](https://www.mediawiki.org/wiki/Wikibase/Schema/wb_id_counters)

## Amendment log

### A1. Crate table

- **Date:** 2026-09-28
- **Source:** 0005 §2, §7
- **Change:** supersedes §8
- **Summary:** 0005 §2 is the one crate table CI checks, and carries every change this section listed; its §7 build order places the adoption job (0005 A34).

Replaced text: §8 of this ADR.

### A2. Adoption brings the wiki's files

- **Date:** 2026-09-30
- **Source:** 0039 §14
- **Change:** extends §2
- **Summary:** Adopting a wiki with files imports every file version from its file tables and upload directory, deleted versions included, onto file pages that keep their source page IDs.

### A3. Converted to the 0050 format

- **Date:** 2026-10-01
- **Source:** 0050 §13
- **Change:** consolidates §2, §8
- **Summary:** A1–A2 were folded into the Decision. The open questions were numbered. No decision changed. Before this, A2 was a blockquote. The file before conversion is commit `0b26a3a`.

### A4. Unregistered entity sources

- **Date:** 2026-10-08
- **Source:** 0078 §11
- **Change:** extends §3
- **Summary:** An adopted wiki's entity-source prefix that names no registry provider is declared as an entity source of the tenant under the same name, and its IDs are kept as written. A prefix whose name the registry already has fails the preconditions. Before this, such a prefix had no rule.

### A5. Hidden source accounts get the `actor` ACL

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** extends §5
- **Summary:** For a source account whose name is hidden, adoption writes the `actor` ACL restricted to `suppress` beside the actor record, so that `hidden` has one origin, the ACL of 0007 §4, on an adopted tenant as on any other. (PENDING C2)

### A6. `adopt` needs no base revision

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** corrects §3
- **Summary:** `adopt` is "the one whole-entity write that needs no base revision", not the one whole-entity write to the local graph: `create-or-add` with `overwrite` and a base revision still replaces an entity whole (0002 §8.2). The consequence that said the residue of 0005 narrows is struck. (PENDING E4)

Replaced text: §3 of this ADR.

### A7. Lexemes are adoptable

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** corrects §3
- **Summary:** Strike "once the Lexeme namespace is implemented": `L` is adoptable, since 0066 decided lexemes. (PENDING E7)

Replaced text: §3 of this ADR.

### A8. `reclaim/reclaim` is a log event

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** extends §5
- **Summary:** The `reclaim/reclaim` event §5 names is a row of 0011 §6.1's table, beside `takedown/expunge` and the no-redirect move: it projects from the reclaiming binding record in the tenant `log` and is visible to everyone. (PENDING E27)

### A9. Current text relocated to the architecture chapters

- **Date:** 2026-10-09
- **Source:** 0050 §14
- **Change:** relocates §1–§8

### A10. Adopted accounts under the issuer code

- **Date:** 2026-10-09
- **Source:** 0079 §6, §9
- **Change:** amends §5
- **Summary:** An adopted wiki's accounts are written under the adopting tenant's issuer code, derived from its founding record (0079 §1), and their own numbers: the source's user 42 is `{code}:42`. Chapter text: 07 §2.5.

Replaced text: §5, in 07 §2.5.

### A11. No adoption beside a live mirror of the same code

- **Date:** 2026-10-09
- **Source:** Direct: James, design review of 2026-10-09
- **Change:** extends §1, §2
- **Summary:** An instance refuses a sync job, shallow or full, for a provider whose registry `issuer` is a tenant of this instance: that tenant's `local` partition is the provider's graph, read directly, and a mirror of it would be a stale copy. The adoption job gains a fifth precondition: no live mirror partition exists for the tenant's code. Where the instance had been mirroring the source as a registry provider (`mirror/librarybase` for `LB`), that partition is frozen first, its `entity_source` rows dropped and composition switched to reading the tenant's `local` partition, so that readers see one graph for the code and not a mirror beside the tenant; adoption under a code with a live mirror partition is refused until then. Whether `LB` is a remote wiki to sync or a tenant here is therefore instance configuration, read from the registry's `issuer`. The ledger row names 0018 §5, 0080 §3 and 0070 §7; the precondition is this ADR's, folded in 05 §7.2 and §8.3, and nothing is contradicted. (REVIEW G31)

### A12. Adoption carries the source's history

- **Date:** 2026-10-19
- **Source:** Direct: James, design discussion of 2026-10-19
- **Change:** amends §2, §3, §4, §6, §7; retitles §7
- **Summary:** An adoption brings the source's full revision history by default, as shape (a) of §7. Its input is a full-history XML export, and every revision of every entity page becomes one `adopt` record in `local`, in source-revision order within the page. A revision that made the page a redirect carries `redirect` in place of `entity`, so a merged entity redirects as it did on the source, and a later revision that restores it carries `entity` again. An `adopt` follows only an `adopt` of the same entity with a lower source revision ID; a re-run skips a revision present with the same content and rejects one present with other content. Each adopted revision is an activity row at its source time, so it stands in the past, and no addressing rule delivers one. A dump without history (every page one revision while revisions name parents) is refused unless the operator passes `--current-only`, which keeps the current-state adoption: one `adopt` per entity under a fresh revision ID, attributed to the job's subsidiary, with (b) as the later path to history. The job record carries `history` (`full` or `current`). Librarybase adopts with its history. The chapter text is 05 §3.2, §3.9, §7.2–§7.5 and §8.3, and 16 §2.2, §2.3 and §3.1; the change to revision-ID assignment is logged as 0015 A62 and 0013 A68.

Replaced text: 05 §7.3.

Replaced text: 05 §3.2.

Replaced text: 05 §7.4, §7.5, "History: shape fixed, content deferred".

Replaced text: 05 §8.3; 16 §3.1.

### A13. Every page comes in the same job

- **Date:** 2026-10-19
- **Source:** Direct: James, design discussion of 2026-10-19
- **Change:** amends §2; extends §6
- **Summary:** The adoption job carries every page of the dump, not only entity pages. A page outside the entity namespaces is imported by the page-import procedure of 0008 §9 within the job, into `pages`, keeping its source page ID and, revision by revision, its source revision IDs, attributed as entity revisions are (A12); one revision sequence then serves both, as it did on the source. A page the job cannot import is counted as `deferred`. The `import/*` event is written for the first record of an adopted page as for an adopted entity. The chapter text is 05 §7.2 and 16 §2.3; the page-import side is logged as 0008 A38.

Replaced text: 05 §7.2; 16 §2.3.

### A14. Parts the source hid

- **Date:** 2026-10-19
- **Source:** Direct: James, design discussion of 2026-10-19
- **Change:** extends §3
- **Summary:** A revision the source revision-deleted reaches a history export with its text, comment or contributor replaced by `deleted="deleted"`, and the export does not say whether it was deleted or suppressed. The adopted record carries nothing for a withheld part, and the `adopt`'s `withheld` names the parts it lacks, as a `record` ACL names parts: `content`, so the `adopt` has neither `entity` nor `redirect` and the revision has no state for `oldid` to show to anyone; `comment`, so the comment part is empty; `attestation`, so it names no actor. Adoption reads the export only, not the source's `archive` table or revision-deleted content. The chapter text is 05 §7.3.

### A15. Any MediaWiki, and the source's namespaces

- **Date:** 2026-10-29
- **Source:** 0096 §1, §2
- **Change:** extends §1, §2
- **Summary:** A source without Wikibase may be adopted: it has no entities, so the job writes nothing to `local`, takes no `--counters` and sets no entity floor, and adopts its pages, accounts and files as any source's (0096 §1). The job registers the source's namespaces: a number the registry lists for a `pages` namespace keeps its pages there; a number it does not list becomes a tenant `namespace` record with its talk number; a number it lists for a namespace that holds no pages is archived or deferred. A taken name is renamed or archived into Project under a prefix, by `--namespace`, and the survey pass refuses the job until every taken name is decided (0096 §2). The chapter text is 05 §7.1, §7.2 and §7.6.

### A16. The source's accounts must agree with the tenant's

- **Date:** 2026-11-02
- **Source:** Direct: James, confirmed 2026-11-03; Claude's call while building the Librarybase full-history adoption check, 2026-11-02
- **Change:** extends §5
- **Summary:** Before it writes anything, the survey pass compares the dump's accounts with the accounts the tenant already has (in practice the owner that `instance create` made). It refuses the job when a source account's name is held by an account under another user ID, or when a source user ID is held under another name, and names each disagreement. Account names are unique on a tenant, as on MediaWiki, and the job leaves an account it finds present as it is, so either case would leave two accounts with one name or the source's account under the wrong name. The Librarybase run of 2026-11-01 met the first case: the owner was created under another user ID with the name of the source's account `Librarybase`, and the two same-named accounts stopped the `addressing` projection at the user page. `--no-accounts` skips the check with the accounts. The chapter text is 07 §2.5.

### A17. An adoption run again writes nothing back that was erased here

- **Date:** 2026-12-30
- **Source:** Direct: Claude, while building the fixes of the 2026-12-30 review of chapter 01, 2026-12-30; unconfirmed
- **Change:** extends §2, §3, §5
- **Summary:** Running an adoption again brings nothing back that was erased here, and does not fail because of an erasure. The job took an entity or a page whose newest record had lost its content for one that was not here. With `--current-only` it wrote the page again, erased text and all; with the history it wrote a revision ID a second time, and Postgres refused the run. An erased record keeps its header, so it is present. (1) What was erased whole stays gone, though the dump has newer revisions of it; they are passed over and counted. The other choice was to adopt those newer ones, as an entity that lost only its newest change set still gets them. But they are the source's next states of the same page and mostly repeat what was erased, and the person who ran the erasure asked for the page to be gone. An entity is erased whole where an erasure named it. One that had a single change set here and lost it by its offset stands, and gets the later ones: whoever erased that one asked for no more. An entity each of whose change sets was erased by offset stands likewise, and since no view has it, it can no longer be erased by its ID; the chapter says so. (2) The check that `local` holds nothing but adoptions read a change set with an erased attestation as an ordinary edit, since it no longer names a job, and refused every later run once one adopted entity had been erased. Such a record is not held against the tenant now. A local edit whose author was erased is let through by it too. A run over the dump that was adopted still writes nothing after it: its revision ID is above every one of that dump, and with `--current-only` its content is not the dump's. A newer dump can have higher ones, which are then written after it. (3) An erasure that landed while the job ran could be written over, because the job kept what it had read of a page from one unit of work to the next, and read it with no lock. It locks the partitions it writes to as a unit begins and reads again. It reads the dump before that, or a long stretch of pages it leaves out would keep every edit waiting, and writes its finish record in a unit of its own after the last revisions, since other writers take the `log` first (0126 A81). A run that dies between the two leaves what one that dies between any two units does, and the next run mends it, but for the dead job, which goes on showing as running (0011 A37). (4) A talk page whose only thread was erased whole was converted again. Nothing here says which page an erased thread was made of, so once one that an adoption or an import made was erased, the adoptions after it leave every talk page they do not know, and say so. An import counts because it is how a talk page that an adoption left is brought. That it was such a job's is told by its time: the talk pages are converted at the time the job started, like the rest of what it writes, and the header keeps that. So a first adoption of a wiki that nothing was imported to leaves none, and a thread begun here holds none back. An adoption run by a build older than this entry converted its talk pages at a later time than its job's, and a thread of it that is erased whole is not known for one. The rule still leaves a page that could have been converted, after a run that stopped early or from a newer dump; an import of the page converts it, with an import's authors. An import keeps the rule of 0126 A77, by which a page or a thread erased whole comes back from its file as one not seen before: whoever imports names the page. (5) A version of a file is a record under its page's key with no revision ID, so an adopted page of a file that had been uploaded to here was taken for one at revision 0; its revisions are now found by the newest revision ID. The test for a page erased whole, which refuses an edit that waited for the erasure (0006 A71), missed such a page as well, and is one test for both now. (6) An account that vanished has a placeholder for a name, and the survey of A16 would have refused the run over it; it leaves such an account out. The finish record counts what was passed over as `erased`, within `unchanged`. Chapter text: 05 §7.2, §7.3; 07 §2.5; 10 §6.6; 03 §9.10.

Replaced text: none.

### A18. An erased thread is known as a job's by the time between the job's start and its end

- **Date:** 2026-12-31
- **Source:** Direct: Claude, while building 0013 A136, 2026-12-31; unconfirmed
- **Change:** amends §3 (A17)
- **Summary:** An adoption takes an erased thread for one that an earlier adoption or import made where its header's time lies between that job's start record and the event that closed it, and an adoption converts its talk pages before it writes its finish record. A17 told such a thread by its time being the one the job started at, which every record of a job had. Since 0013 A136 each unit of work has a time of its own, so the check would have found none, and an adoption run again would have written back a discussion that was erased. The conversion now comes before the finish record, as an import's does since 0104 A8, which had left the adoption's to come after its job, so that all a job writes lies within its span; if it cannot be written, the adoption fails with its `job/fail`, and is not left finished with it undone. A job that died has no closing event and counts as running until an operator closes it, so an erased thread that is later than its start counts as its own. A thread that was begun here while such a job ran, and erased since, counts as the job's too. Both leave out a talk page too many, which an import brings, where the other choice would bring back a text that was erased. Jobs from before this wrote everything at one time, which their span includes. Chapter text: 05 §7.3; 10 §6.6.

Replaced text: 05 §7.3; 10 §6.6.

### A19. An adopted entity's `modified` is its revision's own time

- **Date:** 2026-12-31
- **Source:** Direct: Claude, while building the first fixes of SCA-271, 2026-12-31; unconfirmed
- **Change:** extends §3
- **Summary:** The `modified` of an adopted entity is `source_time`, the time its history already shows, and `schema:dateModified` with it. It was the time of the adoption, so every entity of an adopted wiki seemed to have changed on the day it was adopted, and a client that compares `modified` with the source's saw a change where there was none. An edit made here afterwards is the newest change and gives its own time; the JSON of an old revision gives that revision's. A `--current-only` adoption is the job's own revision and keeps the time it was appended, as in history (A12). A mirrored entity's `modified` is unchanged: the time its newest record was appended. Chapter text: 05 §7.3.

Replaced text: none.

### A20. An adoption run again is refused over an ID this wiki gave out, and tells each revision that changed

- **Date:** 2027-01-01
- **Source:** Direct: James, design discussion of 2027-01-01
- **Change:** amends §2, §3, §4
- **Summary:** Before it writes anything, an adoption checks the dump's IDs against those this wiki has given out itself, and is refused, naming the first clashes and how many there are. It holds for every kind of ID an adoption writes: page IDs, revision IDs, entity IDs and user IDs. What an earlier adoption wrote is no clash, nor is what was erased of it. And a revision that is here with other content, another text or another comment is the conflict `ts-adopt-conflict`, for an older revision as for the newest; the command says how many there are, and nothing is written over. A second adoption from a later dump had done neither. The floors keep local IDs off the source's as it was at the first adoption and no later: a discussion begun here had taken page ID 800007, the dump had a page of that ID, and the page's revision was written beside the discussion under the one ID, in a log that cannot take it back. And an older revision of a page or an entity whose text, content or comment had changed on the source was counted as unchanged, as the job compared the content of the newest revision alone. What the check looks at, and what counts as the same, are in A21. Chapter text: 05 §7.2, §7.3, §7.4.

Replaced text: 05 §7.2, §7.3.

### A21. What the checks of an adoption run again look at

- **Date:** 2027-01-01
- **Source:** Direct: Claude, while building A20, 2027-01-01; unconfirmed
- **Change:** extends §2, §3, §4, §5, §7
- **Summary:** An adoption looks up each of the dump's IDs, and does not refuse a dump for having gone past the floors. That would be a cheaper test, but it would refuse a later dump that clashes with nothing, which is what an operator has who adopts once to try it and again from the last dump. (1) The IDs come from the pass over the dump that finds the floors. The check, the job record and the raising of the floors are one unit of work, which holds the locks that the numbers are drawn under. It takes those of the entity sources first, as a load of one does, and looks again where another adoption began before it had them all, since it would take that one's records for this wiki's own. For that the redirect of a move, a reserved title, a restriction set and an account now draw their ID once they hold the lock their record is written under, and an entity's ID is reserved under the lock of `local`. A new entity's number is still drawn with no lock, since an edit draws it long before it writes, so an entity that is being made while the adoption starts gives way: under its lock a `create` is refused as a conflict where the number it drew is not above the highest floor an adoption set for the type. To take every drawn number for one given out would stop a later dump for good over the number of a create that failed. The ID that a request to award is given is not looked for: it is drawn with no lock, and is in the request's event alone. An index finds a tenant's adoptions among its jobs (`0110_job_adoption`), and the floor is asked for along with the key's page ID, so that a create takes no longer. (2) Who wrote a record is told by the job its attestation names. One that lost its attestation goes by the floors of the last adoption that began before it was written, and was the source's if its number is not above them. The highest floor ever set says nothing of it: a later adoption raises the floors past what was made here in between. An account names no job: it is the source's if it ever had the name the dump has, or if it lost its names and its number is not above the floors of the time it was made. (3) A conflict leaves the exit status as it is for any rejected line, which is success: the rest of the dump is adopted, and the counts and the finish record say how many there were. (4) A revision that is here under another entity or page is a conflict, and so is a new one of a page that was changed here since it was adopted: it had been written over that change where its number was the higher, and counted as unchanged where it was not. A revision that is missing behind a later one, as one that the source restored is, had been counted as unchanged as well; it is rejected and named now, but is no conflict. (5) The parent of a revision, whether a page's record is a `create` or an `edit`, an entity's hashes and its snaks' data types are not compared: they follow from the rest of the dump or are computed, and releases before 0006 A48 kept the hashes, so that a wiki they adopted would show a conflict at every item. Nor is the author, whom a source can rename or hide. A part erased here or withheld there is not compared; one that is hidden here is still held, and is. (6) Under `--current-only` an entity or a page is set against what an adoption wrote last, and its state and its text count alone, so an edit here on top of it is no conflict; a page edited here had been one. (7) A revision that is here already is not validated again, so one that an earlier release took and this one would refuse is no reject. (8) `--counters` no longer sets a floor below the highest ID in the dump, which would have given that ID out again. (9) The names of the accounts (A16) are compared under the lock an account is made under, and the accounts are written in the job's first unit of work, as they were, so that an account registered while the adoption starts refuses it with nothing written, or finds the name taken. They are written a thousand at a time: with 50,000 the locks are held for about half a minute, which only a first adoption does, where one at a time had held them for six minutes. (10) A talk page that was converted is not looked at again. The command and the finish record say how many of them the source has gone on with, by the revision that the threads keep. Chapter text: 05 §7.2, §7.3, §7.4; 03 §4.6, §9.10; 07 §2.5.

Replaced text: 05 §7.3; 07 §2.5.

### A22. An adoption knows those that began after it

- **Date:** 2027-01-01
- **Source:** Direct: Claude, while building the fix of an adoption that rejected what another beside it wrote, 2027-01-01; unconfirmed
- **Change:** extends §4 (A21)
- **Summary:** Each unit of work of an adoption reads, under the locks it writes with, which adoptions of the tenant have begun, and takes what any of them wrote for the source's. A21 had the start alone look again, which serves the one of two that starts second: the first went on with the adoptions it knew at its start. Where the second came past it, the first took the second's records for changes made here, and rejected those revisions with `ts-adopt-conflict` under `--current-only`, and with the history each new revision of a page or an entity whose newest the second had written. Nothing was lost or written twice, but the job told of conflicts that were none. An adoption's start record is committed before its first revision, so whoever holds the locks and sees a record sees its job too. That costs each unit a look at the tenant's adoption jobs, which have an index (A21), and at their start records. To let only one adoption of a tenant run at a time would have served as well, but a run that died has a job with no end, and would stop the next. One case is now refused that was told as conflicts: an adoption with the history that meets what a `--current-only` one wrote while it ran stops there, as it does where that one had run before it (§7). Chapter text: 05 §7.4.

### A23. A reservation is given up under the lock an adoption counts it under

- **Date:** 2027-01-01
- **Source:** Direct: Claude, while fixing the findings of the 2027-01-01 review, 2027-01-01; unconfirmed
- **Change:** extends §4 (A21)
- **Summary:** A create under a reserved ID takes the lock of `local` first, and then gives its reservation up, by the time it is then. A21 has an adoption count the reservations that have not lapsed, under that lock, and has a create under a reserved ID skip the comparison with the floors, since the adoption saw it. One that lapsed while its create waited for the lock fell between the two: the adoption did not count it, and the create used the ID, which the dump may have. Now the create is refused with `ts-id-not-reserved`, as for any reservation that has lapsed, and the client reserves another. The cost is that the create holds the lock from a little earlier. To have the adoption count lapsed reservations was considered: one that nobody uses would then refuse an adoption until the next reservation in the tenant deletes it. Chapter text: 05 §7.4; 07 §5.4.

Replaced text: none.
