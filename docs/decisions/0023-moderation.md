# 0023. Protection, deletion, hiding and patrolling

- **Status:** Proposed
- **Date:** 2026-09-27
- **Updated:** 2027-01-02 (A36)
- **Author:** James Hare / Claude Fable
- **Uses:** [0002](0002-source-graphs-and-mass-ingest.md), [0006](0006-log-integrity-and-erasure.md), [0009](0009-keyed-entity-types-and-domain.md), [0017](0017-entity-id-grammar.md), [0018](0018-tenants.md), [0021](0021-notifications.md), [0022](0022-federation.md), [0028](0028-tenancy-policy.md), [0030](0030-edit-filters.md), [MediaWiki API contract](../api/mediawiki-compat.md)

## Context

MediaWiki gives administrators four tools that the earlier ADRs name but do not specify: page protection, page deletion and undeletion, RevisionDelete (hiding the text, summary or username of one revision, with a suppression level that hides them from administrators too), and patrolling. [0016](0016-permissions-and-access-control.md) settled *who* may do each of them; this ADR settles *what each one is*.

"Deletion" in particular covers several things that Triplespace already tells apart, and the taxonomy is worth stating before adding to it:

| What happens | What it is | Settled in |
|---|---|---|
| Upstream deletes an entity and the mirror follows | A `tombstone` in the mirror graph; compaction erases the data | [0002](0002-source-graphs-and-mass-ingest.md) §5 |
| Upstream deletes an entity and this instance keeps it | The `retain` policy: the last state is materialized into the local graph | 0002 §5 |
| An editor removes a statement, or reverts an edit | A later record that undoes an earlier one; both stay in history | 0002 §8.2, [0010](0010-site-ui.md) §6 |
| Content must leave the log itself | `erase`, per part, leaving a verifiable gap | [0006](0006-log-integrity-and-erasure.md) §7, [0015](0015-record-format-and-partition-registry.md) §1 |
| Upstream hides part of a revision or log event | Erasure of that part with reason class `upstream` | [0011](0011-logs.md) §5, 0015 §4 |
| **A local page, thread or entity is deleted** | **This ADR** | |
| **Part of a local revision is hidden or suppressed** | **This ADR** | |
| **An account's name is hidden** | **This ADR** | |

The first five are settled and are not changed here. What the last three have in common is that nothing leaves the log: 0006 calls this **hiding**, distinguishes it from striking and erasing, and [0001](0001-revision-metadata-rdf.md) §4 leaves it to "application policy". [0015](0015-record-format-and-partition-registry.md) §1 already maps the three RevisionDelete bits onto the three body parts, content, comment and attestation, for *erasure*; it says hiding uses "the same three bits" as "a projection-level flag", without saying what record sets the flag. [0008](0008-namespaces-and-document-pages.md) §4 and [0019](0019-discussions.md) §1 gave pages and threads `delete` and `undelete` operations of their own, and [0011](0011-logs.md) §6.1 left `protect/*`, `delete/revision` and patrolling to "records in the local log, once these features exist". Local entities can not be deleted at all: no ADR defines it, though Wikibase allows it and `wbgetentities` reports deleted items as `missing`.

The observation this ADR builds on is James's: **protection and deletion are both access-control policy applied to one thing.** A protected page is one that only some group may edit. A deleted page is one that only some group may read. A revision with a hidden summary is one whose comment only some group may read. A suppressed one is the same with a smaller group. [0016](0016-permissions-and-access-control.md) §4 already has ACLs by target with conjunctive evaluation over enclosures; it used them only for writes. Extending them to reads gives every administrative action here one record shape, one evaluation path, one log, and one way to undo it.

Patrolling is the odd one out, since it restricts nothing: it is a mark that a trusted editor has looked at a change. It is included because MediaWiki's recent-changes tooling assumes it, and because four ADRs ([0010](0010-site-ui.md), [0011](0011-logs.md), [0016](0016-permissions-and-access-control.md), [0020](0020-change-feeds.md)) deferred it to the same place.

## Decision

### 1. One mechanism: an ACL on a target

*Current text: [09](../architecture/09-security-and-moderation.md) §4.1, §4.4, §5.2, §6.1.*

### 2. Targets (extends 0016 §4)

*Current text: [09](../architecture/09-security-and-moderation.md) §4.2, §4.4, §4.5, §4.7, §4.8.*

### 3. Records (amends 0015 §3 and 0016 §4)

*Current text: [09](../architecture/09-security-and-moderation.md) §4.1, §4.3; [16](../architecture/16-logs-feeds-and-notifications.md) §2.3.*

### 4. What deletion does (amends 0008 §4 and 0019 §1; amends 0004 §4)

*Current text: [09](../architecture/09-security-and-moderation.md) §6.2.*

### 5. What hiding does (extends 0001 §4 and 0015 §1; uses 0006 Context; amends 0007 §4)

*Current text: [09](../architecture/09-security-and-moderation.md) §6.3.*

### 6. Patrolling

*Current text: [09](../architecture/09-security-and-moderation.md) §6.4.*

### 7. Visibility of the moderation records themselves

*Current text: [09](../architecture/09-security-and-moderation.md) §6.5.*

### 8. API (extends 0012 §4 and §5; extends 0016 §7)

*Current text: [18](../architecture/18-api.md) §2.3, §3.1, §3.2.*

### 9. Site UI (extends 0010 §2, §5 and §7)

*Current text: [19](../architecture/19-site-ui.md) §3.4, §3.9, §6.3.*

### 10. Storage (amends 0013 §5)

*Current text: [03](../architecture/03-storage-caches-and-search.md) §4.5, §5, §6.1, §12.2.*

### 11. Permissions (extends 0016 §2)

*Current text: [09](../architecture/09-security-and-moderation.md) §2.2, §3.1.*

### 12. Scatterbase

*Current text: [22](../architecture/22-crates-and-stack.md) §1.3.*

### 13. Crates (amends 0005 §2)

*Current text: [22](../architecture/22-crates-and-stack.md) §2.1.*

## Consequences

- **Six administrative actions are one record type**, evaluated by code that already exists. Protect, delete, hide, suppress, hide a name and every undo of them are ACL records; only patrol is a second shape, and it is a plain log event.
- **Nothing is moved or copied.** Deletion has no archive table, undeletion no merge, and hiding no redacted copy. Every deleted or hidden thing keeps its IDs, its proofs and its place in history, and the log stays append-only.
- **Two earlier ADRs lose an operation.** 0008 §4's and 0019 §1's `delete` and `undelete` are retired before any code exists for them. Their log events and effects are unchanged.
- **Local entities can be deleted**, which closes a gap Wikibase clients would have hit at once, and the cluster rule of 0004 gets one more membership change to handle.
- **Suppression stays out of public dumps** because moderation records live in the internal `log` partition, at the cost of splitting ACL records across two partitions by target kind.
- **Reads consult ACLs.** Every response path already redacts per viewer; it now also asks whether the target is behind a `read` ACL. The denormalized flags keep the cost out of list queries, and the common case is one cached miss.
- ~~**Patrolling is MediaWiki-shaped without MediaWiki's volume.** Autopatrol as a projection rule spares the log a record per bot edit, and `list=logevents&letype=patrol` differs from MediaWiki's only by omitting `autopatrol` entries.~~ *Autopatrol is decided by the write path and written into the record's attestation part, not derived by the projection; the log still gets no record per bot edit and the patrol log still omits `autopatrol` entries (A12).*
- **Four open questions close:** patrolling in 0010, 0011, 0016 and 0020; page protection in 0008; the entity-deletion gap of the 2026-09-27 review.

## Open questions

- **Q1. `statement` and `property` ACL targets.** *Settled by A2.*
- **Q2. Deleting a heavily referenced local entity.** Dangling values are Wikidata's behaviour, but an instance may want a warning, or a redirect, when an entity with many referrers is deleted.
- **Q3. Abuse filters and pre-save checks.** *Settled by [0030](0030-edit-filters.md).*
- **Q4. Reviewing threads.** Whether a post should be patrollable separately from the thread operation that carried it, and whether `thread-status` marks ([0019](0019-discussions.md) §6) should count as review.
- **Q5. `autopatrolled` thresholds**, if an instance wants the group granted automatically as `autoconfirmed` is.
- **Q6. Unpatrol.** *Settled by A5.*
- **Q7. Whether deletion should expire.** The record allows it; MediaWiki has no temporary deletion, and none is offered here.
- **Q8. Blocking and hiding across tenants.** *Settled by [0028](0028-tenancy-policy.md) §4.*
- **Q9. Deleting a keyed entity, and one of a source.** §1 gives a keyed entity no deletion, since it exists because its key is valid, and §4 deletes local entities only. `action=delete` refuses a mirrored entity and takes both of the others, and always has. Either it refuses them, and the deletions of them already in a log stay until they are undone, or the text follows the code: for a source of the wiki's own, deleting its entity hides what the wiki publishes of it.

## References

- [Manual:Protection](https://www.mediawiki.org/wiki/Manual:Protection), [Manual:Page_restrictions table](https://www.mediawiki.org/wiki/Manual:Page_restrictions_table), [Manual:Protected_titles table](https://www.mediawiki.org/wiki/Manual:Protected_titles_table)
- [Manual:Archive table](https://www.mediawiki.org/wiki/Manual:Archive_table), [Help:Deletion and undeletion](https://www.mediawiki.org/wiki/Help:Deletion_and_undeletion)
- [Manual:RevisionDelete](https://www.mediawiki.org/wiki/Manual:RevisionDelete) (the `rev_deleted` bits) and [Help:RevisionDelete](https://www.mediawiki.org/wiki/Help:RevisionDelete)
- [Manual:Patrolled edits](https://www.mediawiki.org/wiki/Manual:Patrolled_edits), [Help:Patrolled edits](https://www.mediawiki.org/wiki/Help:Patrolled_edits)
- [API:Protect](https://www.mediawiki.org/wiki/API:Protect), [API:Delete](https://www.mediawiki.org/wiki/API:Delete), [API:Undelete](https://www.mediawiki.org/wiki/API:Undelete), [API:Revisiondelete](https://www.mediawiki.org/wiki/API:Revisiondelete), [API:Patrol](https://www.mediawiki.org/wiki/API:Patrol)
- Scatterbase decision record (`view_deleted`; URI ACLs over "individual claims")

## Amendment log

### A1. Crate table

- **Date:** 2026-09-27
- **Source:** 0005 §2
- **Change:** supersedes §13
- **Summary:** 0005 §2 is the one crate table CI checks, and carries every change this section listed (0005 A19).

Replaced text: §13 of this ADR.

### A2. Statement and property targets

- **Date:** 2026-09-27
- **Source:** Direct: James, design discussion of 2026-09-27 (resolvers and statement ACLs)
- **Change:** extends §2
- **Summary:** The two kinds 0016 §4 reserved are added, and inherit everything above.
  
  | Target kind | Key | Restricts |
  |---|---|---|
  | `statement` | `acl:statement:{guid}`, the GUID as stored in the log; the UUID part identifies the statement across the canonical-ID rewrite of 0018 §7 | `edit`: changing, overriding or removing that one statement, its qualifiers and references. `read`: the statement is left out of the resolved view, RDF, search and diffs for viewers outside the group |
  | `property` | `acl:property:{id}` | `edit`: writing any snak whose property is *P*, as main snak, qualifier or reference, on any entity. `read`: every snak with predicate *P* is left out for viewers outside the group |
  
  **Enclosure gains a second axis.** Containment (graph ⊃ namespace ⊃ entity ⊃ statement) is joined by **predicate**: a property ACL applies to every snak using that property, wherever it sits. Evaluation stays conjunctive: to edit statement *S* on entity *E*, an actor satisfies the ACLs on *S*, on *E*, on *E*'s namespace, on the graph, and on *S*'s property. The cost is one indexed lookup per property a write touches, cached in L0 (0014 §2); on the read side the resolution projection asks `view.acl` for the entity's GUIDs and properties in one query, and the public form of the resolved view (0014 §1) simply lacks what a read ACL hides.
  
  **A read ACL on a mirrored statement is not an `override`.** 0002 §3's suppression is an editorial act, a local record public in history, and the resolved view says the statement was suppressed. A `read` ACL is moderation: the statement is hidden for privacy or legal reasons, only the group sees that it exists, and the source graph is untouched. Both are available; they answer different questions. Setting either target kind needs `protect` for `edit` and `deleterevision` for `read`, as for a page; they project as `protect/*` and as a new `delete/statement` event. This settles 0016's open question and answers Scatterbase's property-specific rule. This settled Q1.

### A3. Edit filters

- **Date:** 2026-09-27
- **Source:** 0030 §4–5
- **Change:** extends §3, §6
- **Summary:** Filter and hit records live in the `log` partition beside moderation ACLs, for the same reason; a filter's `unpatrol` action withholds autopatrol as a write lands.

### A4. Decisions of 2026-09-27 (evening)

- **Date:** 2026-09-27
- **Source:** Direct: James, decisions of 2026-09-27 (evening)
- **Change:** amends §6, §8
- **Summary:** Unpatrol exists (decision 15): a `patrol/unpatrol` log event in the tenant `log`, keyed like `patrol/patrol` and written by holders of `patrol`; the projection sets `patrolled` false, and the newest of the two events for a record wins. `action=patrol` gains `unpatrol=1`; the row's action is "Mark as unpatrolled". §6 had been given a struck sentence with a note. This settled Q5.

Replaced text: §6 of this ADR.

### A5. Files

- **Date:** 2026-09-30
- **Source:** 0039 §8–10
- **Change:** extends §1, §2
- **Summary:** By section:
  - §1: For files, removal has two axes: who acts (a tenant, or the instance operator across every tenant) and how final it is. Tenants **delete** (this section), **hide** (§5) and **erase**; the instance **reclaims** versions that have stayed deleted for a retention period; operators **take down** and **reinstate**, and **expunge**, which erases every reference to a hash and destroys its bytes.
  - §2: A `blob` target at instance scope, keyed `acl:blob:{takedown id}`, encloses every file version, in every tenant, whose SHA-256 or SHA-1 equals the hash in the record. Content becomes an axis of enclosure beside containment and predicate. A takedown restricts `read` and `upload` on it to no group.

### A6. Nuke

- **Date:** 2026-10-01
- **Source:** 0047 §7, §12
- **Change:** extends §9, §11
- **Summary:** By section:
  - §9: `Special:Nuke` applies these actions in bulk to one account's, or one tag's, contributions: one job that deletes what it created, reverts or rolls back what it changed and hides its posts, patrolled as one row and undone by **Revert this job…**.
  - §11: `nuke` (default `sysop`) runs `Special:Nuke`; each write it makes also needs its own right from this table.

### A7. Boards

- **Date:** 2026-10-01
- **Source:** 0049 §7
- **Change:** amends §2, §4
- **Summary:** By section:
  - §2: A talk page or board encloses the threads whose home it is, not the threads listed on it.
  - §4: A deleted talk page or board takes with it the threads whose home it is. A thread only listed there is untouched; the listing goes dormant, hidden outside the deletion group, and returns on undelete.

Replaced text: §2 of this ADR; §4 of this ADR.

### A8. Converted to the 0050 format

- **Date:** 2026-10-01
- **Source:** 0050 §13
- **Change:** consolidates §1–13
- **Summary:** A1–A7 were folded into the Decision. The open questions were numbered. No decision changed. Before this, A2 and A5–A7 were blockquotes, A4 a struck sentence with a note, and A3 was recorded only in 0030. The file before conversion is commit `0b26a3a`.

### A9. Confidential restrictions, the tenant and set targets

- **Date:** 2026-10-01
- **Source:** 0056 §2–5, §13
- **Change:** amends §1, §2; extends §2, §8, §9
- **Summary:** Protection may restrict `read`. Such a restriction is of the confidential kind: the target stays live for its group and is absent, not marked deleted, for everyone else, and it is set with `protect` by a member of the group. The `read` ACLs this ADR defines are the moderation kind and are unchanged. Two targets join the table: `tenant`, the root of enclosure, and `set`, a grouping by ID that only `protect` changes. `action=protect` takes `read=`; `Special:ProtectedPages` gains a Read column and a Sets tab.

Replaced text: §1 of this ADR; §2 of this ADR.

### A10. `view.acl` is as 0013 §5.4 defines it

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** corrects §10
- **Summary:** `view.acl` is the table 0013 §5.4 defines (0013 A27): `(target, restrictions jsonb, read_kind, extra jsonb, "offset")`, primary key `(target)`, one row per target holding every permission it restricts. §10's own column list, one row per (target, permission), is replaced by a reference to that definition; the evaluation path, caching and the common-case miss are unchanged. 0056 §14's `kind` is that table's `read_kind` (0056's log). (PENDING A4)

Replaced text: §10 of this ADR.

### A11. Current text relocated to the architecture chapters

- **Date:** 2026-10-09
- **Source:** 0050 §14
- **Change:** relocates §1–§13

### A12. Autopatrol is decided by the write path and written into the attestation part

- **Date:** 2026-10-09
- **Source:** 0083 §6
- **Change:** amends §6
- **Summary:** Autopatrol is a decision the write path makes from the state of another partition, so it is written down: the appending transaction evaluates the actor's effective permissions, which it has already resolved for the write itself, and writes the decision as an `autopatrol` field of the record's attestation map; the activity projection reads the field and sets `patrolled` from it, and never reconstructs the memberships in `actors` as of the record's `appended_at`, since a rebuild replays partitions in an order that need not interleave them as they were written and a vanish may have erased the memberships it would need. No record is written per bot edit, and an edit filter's `unpatrol` action withholds the field as a write lands. (REVIEW G13)

Replaced text: 09 §6.4.

### A13. Visibility epochs, set generations and stored enclosures

- **Date:** 2026-10-09
- **Source:** Direct: James, design review of 2026-10-09
- **Change:** extends §4
- **Summary:** Public cache entries for tenant keys carry `-{epoch}` and shared keys carry no epoch; only `namespace` and `tenant` `read` ACLs bump the tenant's visibility epoch, and a `set` change bumps the generation of the members it touched; a stored `read_groups` becomes `read_enclosures`, a reference to the enclosures evaluated at serve time from L0, so a restriction written or retired after a row was stored takes effect without rewriting it; the privacy test "an entry cached under the empty set before a namespace restriction is not served after it" is required. The ledger's verb is amends; §4's chapter text (09 §6.2) is unchanged, since what deletion does is unchanged and the cache and index mechanics it relies on are 0014 §4, §5 and §7's and 0056 §14's, logged there (0014 A26). (REVIEW G38)

### A14. Reservations, choosing among deleted pages, and the suppression mark

- **Date:** 2026-10-22
- **Source:** Direct: James, review of the moderation modules, 2026-10-22
- **Change:** extends §2, §4, §5
- **Summary:** Three decisions made while building `action=protect`, `action=undelete` and the ACL writer. (1) **Reservations** (09 §4.8): a title with no page takes `createpage` and `read`, not `edit` or `move`; a `read` restriction there reserves the title confidentially, so a page can be made confidential before it exists; a deleted page takes no new `read` restriction, but its title can be reserved, and the reservation then keeps the deleted page from being undeleted into it; lifting every restriction before the page exists frees the title; the reserved ID is a `view.page` row with no revision. (2) **Undelete never guesses** (09 §6.2): when more than one deleted page had the title, the request names one by page ID, and is otherwise refused with `ts-ambiguous-undelete` listing them. (3) **The suppression mark** (09 §6.3): the ACL writer, which resolves `moderation.suppress_group`, writes `suppress: true` into the attestation map of a record that suppresses or retires a suppression, and the projections draw the suppressed bit and the `suppress/…` log events from it rather than resolving the setting, as A12 does for autopatrol; retiring a `record` ACL leaves the bits the record carries itself.

### A15. Deleting a confidential target keeps its group

- **Date:** 2026-10-22
- **Source:** Direct: James, design discussion of 2026-10-22
- **Change:** amends §3
- **Summary:** An ACL holds one `read` restriction per record, so deleting a confidential page replaced its confidential group with the deletion group, and undeleting removed `read` altogether: an administrator outside the group could make the page public by deleting and undeleting it. 09 §5.2 already says a deleted confidential target is seen by the intersection of the two groups. The record now carries `confidential`, the confidential restriction a deletion keeps beside the deletion group in `restrictions.read`; every reader must satisfy both, the confidential one deciding absence first, and undeleting moves it back to `restrictions.read`. Only a moderation `read` record carries it (0056 A18).

Replaced text: 09 §4.3.

### A16. A hidden name hides the threads on the user's talk page

- **Date:** 2026-10-25
- **Source:** Direct: James, design discussion of 2026-10-25
- **Change:** extends §5
- **Summary:** Found by the permission battery while building thread notifications (0021 A20), and fixed for James to confirm: a hidden user's talk page was absent outside `suppress`, but the threads on it still named it (`home.talk_page`) and their posts named the user (`author`). The user now encloses a thread whose home is their talk page: the `actor` ACL is part of the thread's chain, so outside the group the thread reads as removed, as the page is absent; and wherever a name is hidden, a post's `author` is left out and a talk page's wikitext signs it `(username removed)`. Chapter text: 09 §6.3.

### A17. Partial undelete and hidden events: the calls made building them

- **Date:** 2026-10-30
- **Source:** Direct: Claude, while building partial undelete, `type=logging` and the hidden-set measurement, 2026-10-24; confirmed by James, 2026-12-03
- **Change:** extends §4
- **Summary:** Logged from the working notes on their retirement (0099 §5, 24 §15); each call stands as decided until James confirms or overturns it, and the chapter text that states it is folded on confirmation where it is not already there. The calls:
  - Partial undeletion writes the `record` ACLs first, then retires the page ACL, so the `delete/restore` event can list what stays hidden as `params.kept`; 09 §4.3 says the reverse order, same outcome in one transaction.
  - `timestamps` names every revision in that second, as `basetimestamp` does; a page's revisions are every record of it with a revision ID (`move` records included).
  - `type=logging` addresses events in every partition, not only `log`; the event is `delete/event` whenever the hidden record has a log ID and no revision ID (16 §2.3 says "Hide a record in `log`").
  - `actionhidden` hides the event's title and params from everyone, as the other hidden parts are hidden from everyone in the feeds today; a group-aware reveal is a feed-wide change, not made.
  - Migration `0020_page_title_bytes`: a second index on `view.page (tenant, ns, title COLLATE "C")`, every page, deleted ones included.

### A18. Moderation records enter no export, the full dump included

- **Date:** 2026-11-07
- **Source:** 0103 §4
- **Change:** amends §7
- **Summary:** "A full dump made by the instance for itself" was a backup by another name. The `log` partition enters no export; the full dump, an export, carries log events only through the metadata graph in their visible form, and transfers and backups carry the records. Chapter text: 09 §6.5.

Replaced text: 09 §6.5.

### A19. The Undelete form's revision checkboxes

- **Date:** 2026-12-05
- **Source:** Direct: James, confirmed 2026-12-05; Claude's call while building the revision checkboxes of Special:Undelete
- **Change:** extends §9
- **Summary:** `Special:Undelete/{title}` lists a deleted page's revisions in its Undelete form, each with a checkbox that starts ticked, and restores the ticked ones alone where some are unticked. The calls made: the list is on `Special:Undelete` and the `action=undelete` form only, and the deleted page's own title keeps the plain form, which restores everything; a page with one deleted revision shows no list; the list holds the newest 500; unticking all is refused on the page. Chapter text: 19 §6.3.

### A20. Special:RevisionDelete as a form, and the link to it from a post

- **Date:** 2026-12-06
- **Source:** Direct: James, 2026-12-06, that a post hidden with the job that wrote it is reachable for showing again, one post at a time; the page's form and the link from a post are Claude's calls while building it; confirmed by James, 2026-12-06, but for the current state, which A21 changes
- **Change:** extends §9
- **Summary:** `Special:RevisionDelete?type=revision|logging&ids=…&target=…` is built as a page that works without JavaScript: for each of the three parts a choice of *leave as it is*, *hide* or *show*, and a reason, for a holder of `deleterevision`; the API's answer is shown per revision over the form, which comes back for another change. The calls made: the form does not read the parts' current state, so each part offers all three choices; it offers no suppress option yet, and a part hidden under the suppression group keeps that group; the page is not listed on `Special:SpecialPages`, since it does nothing without IDs. A thread's own page gives a holder of `deleterevision` a **Change visibility** link under each post, and marks a post whose text is hidden from others, which such a viewer reads, with "This comment is hidden from readers." The talk page's list of threads carries neither. `Special:Undelete` leaves out a deletion that has no title, which is what a hidden post's log event is. The history rows' checkboxes and dialog of §9 stay unbuilt. Chapter text: 19 §6.3; 21 §6.1.

### A21. Special:RevisionDelete says what is hidden now

- **Date:** 2026-12-06
- **Source:** Direct: James, 2026-12-06, on reading A20
- **Change:** amends A20
- **Summary:** Over its form the page says, of each revision named, which parts are hidden now, whether under the suppression group, or that there is no such revision; it reads this again after a change, which is then announced once. The flags are those `prop=revisions` gives every viewer. The three choices per part stay, since one form may name several revisions in different states. Log events (`type=logging`) are not read yet. Chapter text: 19 §6.3.

Replaced text: in 19 §6.3, "it does not read what is hidden now, and what the API then reports of each revision is shown over the form."

### A22. A hidden text reaches no route

- **Date:** 2026-12-06
- **Source:** Direct: James, 2026-12-06, asked for an audit of every route that reads a text by revision, after the attack battery found `action=parse` showing a hidden one (0056 A33); the four calls below are Claude's, while building it; confirmed by James, 2026-12-06
- **Change:** extends §5
- **Summary:** §5 withholds "the diff, the change set and the page or post text", and `prop=revisions` and `action=compare` did; the text stays stored, and other readers did not ask. A new section of the battery (`hidden-text`) hides an old revision of a page, the latest revision of another and an old revision of an entity, and reads fifty routes as a reader without credentials and as a registered one. It found three more: `list=search` and the site's search found a page by the words of its hidden latest text and showed them as the snippet; `GET /entity/{id}/compare` and `GET /entity/{id}/changes/{partition}/{offset}` checked nothing, so the site's entity diff showed a hidden label; and the same two routes carried a hidden summary and actor. The page text is now read through one function that returns nothing for a hidden revision, which also closes a transclusion of such a page, `appendtext` carrying the text into a new revision, and `nochange` telling a resubmission of the hidden text from any other. Claude's calls: (1) a change's diff is withheld when the revision before it is hidden too, since the diff shows that state as what was removed; (2) search still finds the page by its title, decided when the search is run rather than by rewriting the page's row, so that showing the text again needs no reindex; (3) the two REST routes answer 404 `content-hidden`, which the site already reads as a diff that is not there; (4) nobody reads a hidden text through these routes, members of the group included, as `prop=revisions` shows it to nobody. Chapter text: 09 §6.3.

Replaced text: none.

### A23. Hiding a record's content hides its text part

- **Date:** 2026-12-06
- **Source:** Direct: James, 2026-12-06, asked for the XML export of a hidden revision to be audited; the rule is Claude's, while building it; confirmed by James, 2026-12-07
- **Change:** extends §5
- **Summary:** The XML export withheld a hidden text already. The audit added the exports and the record route to the battery's `hidden-text` section, and found that `GET /record/{partition}/{offset}` published a page record whose content was hidden with its text: an export scope withheld the core content part alone, and a page record keeps its text in a part after the core three. The `records` export format decides what to withhold the same way. Claude's call: the content of a record, for hiding, is the core content part and every part after the core three, whatever the payload type, rather than a list per payload type, so a payload that gains a part later cannot leave it out. The `records` format holds each record as bytes, so the battery cannot find a text in it either way; it is covered through the record route and a server test of the parts' states. Chapter text: 09 §6.3.

Replaced text: none.

### A24. `deletetalk` answers to the talk page's ACLs; a hidden blocker is not named

- **Date:** 2026-12-08
- **Source:** Direct: James, confirmed 2026-12-08; Claude's call while building the point fixes of the access-control audit
- **Change:** extends §4, §5
- **Summary:** A deletion with `deletetalk` checks `delete` on the talk page's chain and leaves a talk page the deleter may not read as it is; `list=blocks` gives `byhidden` in place of the name of a blocker whose name is hidden. The audit of 2026-12-08 (W12, R18) found the talk page taken with no check on its own chain, so that a sysop outside a confidential talk page's group deleted it with its subject, and the blocker's name unredacted; tests reproduced both. The calls made: that a talk page the deleter may not read is passed over without a word, as absence has it, where refusing the request would say that the page is there; and the field's name. Chapter text: 09 §6.2, §6.3.

Replaced text: none.

### A25. An edit by the ID of a page its caller may not read names nothing

- **Date:** 2026-12-08
- **Source:** Direct: James, confirmed 2026-12-08; Claude's call while building the marker test
- **Change:** extends §8
- **Summary:** `action=edit` with `pageid` naming a page its caller may not read answers `nosuchpageid`, as for an ID that names nothing. The marker test found the refusal for a restricted title (`ts-restricted-title`) naming the title of the page whose ID was sent, a confidential thread's subject among them: the sender had the ID and was given the title. By title the refusal stays as it was, since the sender already has the title. The call made: `nosuchpageid`, as the page set and `action=compare` answer such an ID, and not a restricted-title refusal with the title left out. Chapter text: 09 §5.3.

Replaced text: none.

### A26. An event about a hidden account carries no comment

- **Date:** 2026-12-08
- **Source:** Direct: James, confirmed 2026-12-08; Claude's call while fixing M3 of the access-control audit of 2026-12-08
- **Change:** extends §5
- **Summary:** A log event about an account whose name is hidden (a block, a change of its rights) is shown to those outside the group without its comment, with `commenthidden` set, in `list=logevents`, `list=recentchanges` and `GET /activity`. The marker test found the reason of a block on a hidden account given to every reader, under the account's key: the reason describes the person, which is why `list=blocks` leaves the whole block out. The call made: the event stays listed and loses its comment, and is not left out. The log then still shows that a block was placed, when and by whom, as it did before under the key, and a reader outside the group learns nothing of the person. Leaving the event out, as `list=blocks` does, was the other choice. The feed sets the comment bit on the row, so every reader of a feed shows it as a comment a record ACL hides. Published records need nothing: these events are in the `log` graph, which no public export carries. Chapter text: 09 §6.3.

Replaced text: none.

### A27. A block's reason is hidden with its log event's comment

- **Date:** 2026-12-29
- **Source:** Direct: Claude, while building the fixes of the 2026-12-29 review of 0126, 2026-12-29; unconfirmed
- **Change:** extends §5
- **Summary:** A `record` ACL that hides the comment of a `block` or `reblock` event hides the reason wherever the block is told, in `list=blocks` and in the blocked account's own `uiprop=blockinfo`, and one that hides the event's user hides who set the block there. The group the ACL names is still told, with a flag that says it is hidden. The blocked account is no exception. What each answer says is 0126 A62. Chapter text: 09 §6.3.

Replaced text: none.

### A28. The group a hiding names reads a hidden part by `prop=revisions` and by the record

- **Date:** 2026-12-29
- **Source:** Direct: Claude, while building the fixes of the 2026-12-29 review of 0126, 2026-12-29; unconfirmed
- **Change:** amends §5
- **Summary:** A part of a revision hidden by a `record` ACL is given, flagged as hidden, to a member of the group the ACL names by `prop=revisions`, `prop=deletedrevisions` and `GET /record/{partition}/{offset}`, in an answer that is private. §5 leaves a hidden part to that group, and for a live page's revision no read gave it to them: the group saw what everyone sees, and could read the part only by showing it to everyone. A suppressed part is left to the suppression group and not to the deletion group, and an erased part to nobody. A22 stands for every other route: a hidden text is not parsed, transcluded, searched, compared or added to, whoever asks. What each answer holds is 0126 A63. Chapter text: 09 §6.3.

Replaced text: none.

### A29. An ACL is written over the one its writer read

- **Date:** 2026-12-30
- **Source:** Direct: Claude, while building the fixes of the 2026-12-29 review of 0126, 2026-12-30; unconfirmed
- **Change:** amends §3
- **Summary:** Every writer that changes a part of a target's ACL writes it over the ACL it read: the writer takes the lock of the target's partition, reads again, and answers `editconflict` (409 from `/acl`) and writes nothing where another record came in between. The latest record is the whole ACL (09 §4.3), so without this the later of two writes took the earlier away: of two requests that each hid a part of one revision, one part stayed public, and a page made confidential while a deletion or a protection of it was being answered was no longer confidential once it was undeleted, or at once. `action=revisiondelete` reads and writes again instead of answering, up to eight times, since hiding one more part contradicts nothing. A block's `hideuser`, a new set and the restrictions a partial undeletion leaves on the revisions that stay hidden say the whole ACL and are written as they were. Found while closing the window of 0126 A67. Chapter text: 09 §4.3.

Replaced text: none.

### A30. A right that a block or a credential takes away takes the reading of what is hidden

- **Date:** 2026-12-30
- **Source:** Direct: Claude, while building the fixes of the 2026-12-30 review of 0126's branch, 2026-12-30; unconfirmed
- **Change:** amends §1, §11
- **Summary:** The group a hiding names still decides who reads what it hides, and `deletedhistory`, `deletedtext` and `viewsuppressed` now count where a block or the request's credential takes them away: the caller then reads nothing hidden, or for the last nothing suppressed. §11 had them reported and gating nothing, so a credential without the grant `viewdeleted` gave its account's groups' reading of all that is hidden, and a block of everything but `read` left it. A member whose group never held them reads as before. The rule and its reasons are 0126 A72. Chapter text: 09 §2.2, §5.2, §6.3.

Replaced text: none.

### A31. An undeletion undoes no suppression, and an entity is undeleted by whoever reads in the deletion's group

- **Date:** 2026-12-30
- **Source:** Direct: Claude, while building the fixes of the 2026-12-30 review of 0126's branch, 2026-12-30; unconfirmed
- **Change:** amends §3; corrects A29
- **Summary:** Two faults of `action=undelete`. (1) A partial undeletion wrote on each revision it keeps back an ACL that hides it whole for the deletion group, over whatever ACL it had. A29 left it so, saying that it states the whole ACL. The latest record is the ACL, so when someone who may suppress restored other revisions of a page, one that had been suppressed became an ordinary hidden one: the administrators outside the suppression group read its text from then on, and neither the answer nor the suppression log said so. (One without `suppressrevision` could not do it, since replacing a suppression needs that right, and so was refused every such undeletion.) Now what is written is the ACL that stands with the missing parts added, for the group it names, read under the partition's lock, and nothing where the revision is hidden whole. So an administrator who may not suppress can restore the others where a revision is suppressed whole. Where it is suppressed in part, adding the rest extends the suppression and is refused to them as before: a record has one ACL, with one group, so the rest cannot be hidden for the deletion group beside it. (2) Undeleting a page asks for `undelete`, and undeleting an entity also that the caller is among those the deletion leaves it to, since anyone else is told that nothing is there. That was asked as direct membership of the group, where every read asks whether the caller reads in it (09 §3.2). So an owner, who reads as every group but the suppression group and is a member of `sysop` only if added, deleted an entity and was told that nothing was deleted (`cantundelete`); and a job's revert of the deletion of an entity skipped it for the same reason. Both ask whether the caller reads in the group now. Nothing stored is repaired: a suppression that a partial undeletion replaced before this is found in the log, as the `suppress/revision` event with a later `delete/revision` of the same record, and is suppressed again by hand. Chapter text: 09 §4.3.

Replaced text: none.

### A32. An entity is undeleted in part, but for its latest revision

- **Date:** 2026-12-30
- **Source:** Direct: Claude, while building the fixes of the second 2026-12-30 review of 0126's branch, 2026-12-30; unconfirmed
- **Change:** extends §3
- **Summary:** `action=undelete` on an entity takes `revisions` and `timestamps` as on a page: what they do not name stays hidden for the deletion group, or for the suppression group where it was suppressed (A31), and the answer counts what came back and lists the rest in `ts-kept`. It ignored both, retired the deletion and made every revision public, though the chapter and the module's own description promise the partial form of every target; the second review of 2026-12-30 found it. (1) One function writes the undeletion of every kind of target now, and the revisions are those the wiki itself wrote of the entity; a mirror's are its provider's. (2) The latest revision is not kept back. Hiding a revision of an entity hides its change set and not the state it left (09 §6.3), and the entity is served as its latest revision left it, so an undeletion that kept the latest would put in every read of the entity what it was asked to withhold. It is refused with `cantundelete`, naming the revision. A page takes the same request, since what a page shows goes while its text is hidden (0126 A69). To restore an entity without its last edit it is undeleted, the edit taken back and its revision hidden. The other choice, to undelete it with a state that leaves the last edit out, would write a new state in the course of an undeletion. (3) What an undeletion names that is no revision of the target is not reported, as before, and one that names none is `cantundelete` and restores nothing. An entity's undeletion answered `revisions: 0`; it answers with the number restored. (4) An undeletion joins the batch its request names, as every write does (18 §2.3), with the records that keep a revision back, and is refused under a rejected one. A page's ignored `batch`. A revert of the batch leaves an undeletion as it is, since it has no inverse, and so shows nobody what was kept back. REST has no undeletion. Changed: 09 §4.3; `action=undelete` in `action-api.toml`.

Replaced text: none.

### A33. A reservation holds its title, or is not written

- **Date:** 2026-12-31
- **Source:** Direct: Claude, while building the fix of a rebuild that a reserved title stopped, 2026-12-31; unconfirmed
- **Change:** extends §2
- **Summary:** `action=protect` on a title with no page is refused with `editconflict`, and writes nothing, where a page or another reservation has taken the title since the protection read that it was free. It was answered as done: the ACL was in the log, the page kept the title, and no row held the reservation. The two records carry the times at which their requests began to write, and where the protection's was the earlier a rebuild made the reservation first and stopped at the page, since the title index takes one of them; it stopped there each time it was run. A repeated request is told what holds the title. A log that already holds such a pair is not repaired by this. Found with a commoner fault that needed no decision: a rebuild emptied every row of `view.page` but the reservations, against 03 §6.1, so on an instance where a page was deleted or moved away and its title then reserved, the page's own record met the reservation and every rebuild failed. They are emptied now, and `triplespace rebuild` on an instance that such a rebuild had stopped finishes it. Chapter text: 09 §4.8.

Replaced text: none.

### A34. A reservation ends with the page that filled it, erased whole

- **Date:** 2026-12-31
- **Source:** Direct: Claude, while building the fixes of the 2026-12-31 review, 2026-12-31; unconfirmed
- **Change:** extends §2
- **Summary:** An ACL that reserved a title makes no reservation where the page that took the reserved ID has been erased whole. An erasure takes the page's row and frees its title for a new page under a new ID (0006 A39; 01 §5.3), and the ACL stays in the log. A rebuild met that ACL with the page's records empty, reserved the title again, and so held a title that the wiki had left free; where a new page had taken it since, the rebuild stopped at the title index, each time it was run. The records of the page say that it was erased, so nothing new is written and an instance that such a log had stopped is finished by running `triplespace rebuild`. The other choice is that the protection outlives the page: the erasure would reserve the title again, for whom the ACL admits. It is not taken, since a log in which another page has the title by now could then not be replayed, and since the title would come back under the erased page's ID, which is not used again. Whoever wants the title held protects it after the erasure. Chapter text: 09 §4.8.

Replaced text: none.

### A35. The talk page of an entity goes with the entity

- **Date:** 2027-01-02
- **Source:** Direct: Claude, while building the deletion and undeletion of talk pages, 2027-01-02; unconfirmed
- **Change:** extends §4
- **Summary:** A `read` restriction on an entity that says `talk` takes the entity's talk page and the threads on it, as one on a page does, for every reader it hides the entity from and in every place a thread is read, live and after a rebuild. The flag was written and did nothing: an entity's ACL is keyed by the entity's ID and its talk page is kept under the entity's page ID, and the read model looked there for the ACL of a page. So `action=delete` with `deletetalk` on an item answered that it was done, the record and the log event said `talk: true`, and everyone went on reading the discussion. (1) Whoever deletes is asked for `delete` on the talk page too, as for a page (A24), where the flag had been taken as sent; a talk page they may not read is left as it is, and the answer does not say so. A group whose rights are within the namespace of items, or a set of them, has them on the talk pages of those items too, as one within a namespace of pages does. (2) The confidential form does the same: `tstalk` of `action=protect` was recorded for an entity and had no effect, and `talk` of `PUT /acl/entity/{id}` was refused. (3) Nuke's `deletetalk` takes the talk pages of the entities it deletes. Its help spoke of pages alone, and nobody who ticks the box would look for the exception. (4) Undeleting the entity, and a job's revert of its deletion, give back the talk page under the confidential restriction that had reached it. An undeletion had left the deletion's flag on a restriction that was kept, so an entity that is confidential may have a talk page that is hidden with it where the restriction did not say so; the closed reading is taken, and `tstalk=0` opens it. (5) **Deletions from before this hold as they were recorded.** The talk page of an entity that was deleted with `talk: true` is hidden from the upgrade on: that is what the person asked for and was told had happened, and the log says so, so that a rebuild would hide it in any case. Migration `0115_entity_talk` marks those talk pages, voids the kept exports of their wikis and purges their cached answers. The cost is that a discussion that went on since in the open is closed with no new act by anyone; undeleting the talk page alone opens it again (A36). The other choice, to leave such talk pages open until someone deletes them, would need the read model to tell old records from new ones by their date. (6) The log of a talk page's title (`list=logevents&letitle=`) went on giving everyone the row of each thread's making, with its subject, once the talk page was deleted, that of a page as well, where the log as a whole leaves it out. It is left out for a caller without `deletedhistory`, by the rule and the filter of 0020 A26, and so is the row of a deleted page's own making. Chapter text: 09 §4.3, §4.4, §6.2, §9.2; 03 §9.6, §10.5; 16 §4.1; 19 §6.3; 21 §4.1.

Replaced text: 09 §6.2; 21 §4.1.

### A36. A deleted talk page can be undeleted, whatever took it

- **Date:** 2027-01-02
- **Source:** Direct: Claude, while building the deletion and undeletion of talk pages, 2027-01-02; unconfirmed
- **Change:** extends §3, §4
- **Summary:** `action=undelete` restores a talk page, by its title or its page ID, whether its own deletion or its subject's took it. It answered `cantundelete` for every talk page, since it counted the page's revisions and a talk page has none of its own, and `DELETE /acl/page/{id}` sent the caller back to it, so nothing could undo the deletion. (1) A talk page comes back whole. Its revisions are those of its threads, which other pages may list and which are hidden one by one, so an undeletion that names some of them is refused with `cantundelete`; the other choice, to hide the rest by `record` ACLs as for a page, would hide posts on every page that lists their thread. (2) Where the subject's deletion took it, that deletion is written again without `talk`, and the subject stays deleted. The choice against is to undelete the subject as well, which the person did not ask for, or to refuse until it is, which leaves no way to open the discussion on a page that should stay deleted. The record is logged as `protect/modify` of the subject, so that the deletion log still names who deleted it and why. (3) `pageid` is enough, with no `title`: a talk page whose page was erased has no title (0126 A85), and its discussion could not be given back. The answer then has no `title`. The site goes by titles and does not reach it. (4) The site shows a deleted talk page's deletion at the talk page's own title, its subject's where that took it, with the Undelete form, and where an entity was deleted the form that it lacked. Chapter text: 09 §4.3, §6.2; 18 §2.3; 19 §6.3.

Replaced text: none.
