# 0117. Rollback

- **Status:** Accepted
- **Date:** 2026-12-05
- **Updated:** 2026-12-30 (A8)
- **Author:** James Hare / Claude Fable
- **Uses:** [0010](0010-site-ui.md), [0012](0012-api-requirements.md), [0030](0030-edit-filters.md), [0104](0104-batches-and-the-job-runner.md), [MediaWiki API contract](../api/mediawiki-compat.md)

## Context

Rollback is the patroller's one-step answer to vandalism: every consecutive edit the latest editor made to a page goes, and the page is again as the previous editor left it. MediaWiki has it as a right (`rollback`), a link on the latest revision in histories, diffs and contribution lists, an API module and a change tag (`mw-rollback`). On the English Wikipedia a dozen user scripts exist only to add what its rollback lacks (a summary, a confirmation, staying on the page), and the patrol suites (RedWarn, AntiVandal, mass rollback) are built on the module.

Triplespace mentioned rollback in passing and specified it nowhere. [03](../architecture/03-storage-caches-and-search.md) §2.1 names it among the things a per-key log makes cheap; `Special:Nuke` "rolls back" text edits ([0047](0047-special-pages.md) §7; [21](../architecture/21-special-pages.md) §4.1); the history row's menu says rollback will join it "when it exists" ([19](../architecture/19-site-ui.md) §3.4). `meta=tokens` already issued a `rollback` token that nothing accepted. Undo, the neighbouring action, is one sentence in [19](../architecture/19-site-ui.md) §3.8 and is not built.

What was built already is the inverse of a record: a job revert ([0104](0104-batches-and-the-job-runner.md) §3) computes, for an entity, the operations that take the current local state back to an earlier one, writes a page's earlier text as an `edit`, and hides a post, which has no inverse.

### Direction

The ticket James wrote for this (SCA-224, 2026-11-05), which this ADR follows:

- **"Specify and build rollback: revert every consecutive change by the last actor on a page, entity or thread back to the previous other actor's revision, as one change set with the inverse operations (as undo does, 19 §3.8), tagged `mw-rollback`, with an optional summary, under a `rollback` right in `permissions.toml` and `groups.toml` (09 §2.2). Offered on feed rows and the diff for holders of the right, with a confirmation on touch devices; the API module `rollback` in its MediaWiki shape (18 §2.3). A mirror sync is not rollbackable (mirror edits are upstream's)."**

## Decision

### 1. What a rollback does (uses 0104 §3)

*Current text: [09](../architecture/09-security-and-moderation.md) §6.7.*

### 2. Threads (uses 0104 §3)

*Current text: [09](../architecture/09-security-and-moderation.md) §6.7.*

### 3. The right and the tag (extends 0016 §2; uses 0030 §5)

*Current text: [09](../architecture/09-security-and-moderation.md) §2.2, §6.7.*

### 4. API (uses 0012 §4)

*Current text: [18](../architecture/18-api.md) §2.3.*

### 5. UI (uses 0010 §5.2)

*Current text: [19](../architecture/19-site-ui.md) §6.3.*

## Alternatives considered

- **One record carrying a change set.** The ticket says "one change set". An entity edit is written as one record per operation everywhere else (an API edit that changes a label and a description writes two), each a revision; a rollback is written the same way, in one unit of work, so that it either lands whole or not at all and every reader of the log sees ordinary operations. A single composite record would be a new record shape for one caller.
- **Restoring the old state rather than writing inverse operations.** A page has only its text, so its rollback is the earlier text. An entity's local graph is edited by operations, and the mirror's statements are not the tenant's to restore; the inverse operations touch only what the run changed, as a job revert's do.
- **Rolling back to the state before the run without naming the user.** MediaWiki requires `user`, and for a good reason: the link was drawn for one person's edits, and if someone else has edited since, their edit must not be undone unseen.
- **A rollback link that acts at once.** MediaWiki's does, behind a per-user preference for a confirmation. Here the link always opens a small form that names whose edits go and takes a summary: it is the confirmation a touch device needs, the summary the scripts add, and it needs no script.
- **A `rollbacker` group by default.** The English Wikipedia's is local configuration; MediaWiki ships the right to `sysop` only. A tenant that wants patrollers to hold it adds the group in its own configuration ([09](../architecture/09-security-and-moderation.md) §3.2).

## Consequences

- **Rollback is one request, one unit of work and, on a page, one revision.** On an entity it is one record per inverse operation, as any edit is.
- **A rollback is itself an edit by the person who rolled back,** so it can be rolled back in turn, patrolled, filtered and found by its tag.
- **Nuke has its text-edit step.** `Special:Nuke`'s "rolls back" ([21](../architecture/21-special-pages.md) §4.1) is this operation, once Nuke is built.
- **A run that changed a page's content model is refused,** since the earlier text cannot be put back under the model the page now has; the model is changed back first.
- **The undone edits are marked in the views, not on the records.** MediaWiki tags them `mw-reverted`; a record's tags are part of it and are not rewritten, so the activity view carries the mark.

## Open questions

- **Q1. Threads.** *Settled by A1.*
- **Q2. Feed rows.** *Settled by A1.*
- **Q3. Marking the undone edits.** *Settled by A1.*
- **Q4. `markbot`.** *Settled by A1.*
- **Q5. Undo.** *Settled by A3.*

## References

- [09](../architecture/09-security-and-moderation.md) §6.7
- [18](../architecture/18-api.md) §2.3
- [19](../architecture/19-site-ui.md) §3.4, §6.3
- MediaWiki: `action=rollback`, the `rollback` right, `mw-rollback`

## Amendment log

### A1. Threads have no rollback; latest rows only; reverted marks; `markbot`

- **Date:** 2026-12-05
- **Source:** Direct: James, 2026-12-05, settling Q1 to Q4
- **Change:** amends §1, §2, §4, §5
- **Summary:** A thread has no rollback: §2 had it hide the latest actor's trailing posts, and hiding stays its own action. A feed or history row offers rollback only where its edit is the latest revision of its target, MediaWiki's `top`. The rows a rollback undid are marked `mw-reverted` in the activity view, and never on the records. `markbot` marks the undone rows as bot edits as well as the rollback, as MediaWiki does. Q5, undo, stays open. Chapter text: 09 §6.7; 18 §2.3; 19 §6.3.

Replaced text: 09 §6.7, the paragraph on threads; 18 §2.3, the row for `action=rollback`; 19 §6.3, the item on rollback.

### A2. How the view knows what a rollback undid

- **Date:** 2026-12-05
- **Source:** Direct: James, confirmed 2026-12-06; Claude's call while building the reverted mark
- **Change:** extends §1
- **Summary:** The first record a rollback writes carries `reverts` in its attestation, minted by the appending transaction: the first and last offsets, under the record's key, of the run it takes back. The key is generic at James's asking (2026-12-05): a job revert's inverses carry it too (0104 A17), and an undo of one change set would. The activity projection reads it and tags the run's edit rows `mw-reverted`, and makes them bot edits where the record carries the `bot` tag. It names records under a key, not a job: a job revert skips what was changed since, and a Nuke rolls back a different run on each page, so a job's ID would mark rows nothing took back. Guessing the run from the rows before a rollback fails for a Nuke that rolls back an account and its subsidiaries as one run. A rollback that writes nothing marks nothing; records written before the key existed stay unmarked, which James accepted. The latest-revision mark (`top`) is read from `view.page` and `view.entity`, not stored. Chapter text: 09 §6.7; payloads.md §2.3.

### A3. Undo

- **Date:** 2026-12-06
- **Source:** Direct: James, 2026-12-06, settling Q5
- **Change:** extends §1, §4, §5
- **Summary:** Undo takes back one revision or a run of consecutive ones on a page or a local entity, which need not be the latest, as MediaWiki's `undo` and `undoafter` do. A page's undo is a three-way merge of the text, refused with `undofailure` where it conflicts; an entity's writes the inverse operations only where every value the undone edit set still holds, and is otherwise refused whole. It needs `edit` alone, is tagged `mw-undo`, and names what it takes back with `reverts`, so the rows are marked `mw-reverted`. The API is `action=edit` with `undo` and `undoafter`, which also takes an entity's title; the site offers Undo on history rows and the diff, behind a form with a summary. Posts have no undo. Not built. Chapter text: 09 §6.7; 18 §2.3; 19 §3.8.

### A4. Rollback from the diff of the latest revision

- **Date:** 2026-12-06
- **Source:** Direct: Claude, while building the diff's rollback link (SCA-661), 2026-12-06; unconfirmed
- **Change:** extends §5
- **Summary:** SCA-224 asked for rollback on feed rows and the diff; the diff was left out. A diff whose newer side is the latest revision of its page or entity now carries the link for a holder of `rollback`. The calls: on a document page the link is the row's, naming the newer side's author (`from={name}`), and is absent where the author is hidden; on an entity it is the overflow menu's **Roll back…** with no `from`, because the entity diff carries the author's actor key and not the name, so the form rolls back whoever edited last; an entity's sync is offered nothing; the link sits above the diff table, with the views and the permalink, not in the newer column's header. Chapter text: 19 §6.3.

### A5. An unreadable page named by its ID answers `nosuchpageid`

- **Date:** 2026-12-06
- **Source:** Direct: Claude, while testing rollback of a page the caller cannot read, 2026-12-06; confirmed by James, 2026-12-06
- **Change:** extends §4
- **Summary:** `action=rollback` of a page the caller may not read answers as for a page that does not exist in the way it was named: `missingtitle` by title, `nosuchpageid` by `pageid`. §3 and §4 did not say; 09 §5.3 requires the answer of a genuine miss, and the module answered `missingtitle` for both, which told a hidden page's ID from an unused one. `action=move` already answers `nosuchpageid` here. Chapter text: 18 §2.3 (`action-api.toml`).

### A6. A rollback names no hidden user

- **Date:** 2026-12-19
- **Source:** Direct: Claude, while fixing rollback's hidden-name leak (Dec 19 review), 2026-12-19; unconfirmed
- **Change:** extends §4
- **Summary:** The default summary names the author reverted and the author restored to only where the name is hidden from no one, whoever rolls back, since the log keeps the summary for every reader: a hidden author reverted is "a hidden user", MediaWiki's `revertpage-nouser`, and a hidden author restored to is not named, as where there is nobody to name. An error names an actor, or gives "a hidden user", by what the caller may see. Before this the summary and the errors named the account, or its key, whatever its name's ACL said (09 §6.3). Chapter text: 09 §6.7.

### A7. A rollback to a hidden text or state is refused

- **Date:** 2026-12-30
- **Source:** Direct: Claude, while building the fixes of the 2026-12-29 review of 0126, 2026-12-30; unconfirmed
- **Change:** amends §1
- **Summary:** A rollback whose earlier text or state is hidden from anyone is refused with MediaWiki's `notvisiblerev`, whoever asks, as MediaWiki refuses one to a revision-deleted text; one that is erased is refused as not stored, as before. Until now it wrote the hidden text as a public edit. The earlier state is read under the lock the write takes, where it was read before it, so an erasure or a hiding that commits while the rollback waits is seen. The reasons, and the other acts, are 0126 A67. Chapter text: 09 §6.7.

Replaced text: 09 §6.7.

### A8. A rollback asks the log who wrote what, under the write's lock

- **Date:** 2026-12-30
- **Source:** Direct: Claude, while building the fixes of the 2026-12-30 review of chapter 01, 2026-12-30; unconfirmed
- **Change:** amends §1
- **Summary:** A rollback decides the latest actor, the run and the revision to go back to from the log as it is when it writes, so it no longer undoes someone else's edit unseen. The review showed that it could. It took its base from the log and the authors from the activity view, before it held the lock, and a row of that view is written after the record commits (0083 A9): an edit in between was the base, was seen as nobody's, and was written over. The interval is a moment for most edits, and lasts as long as a partition's composition is stopped at a record (0083 A11). What was decided: (1) The partition is locked first, and everything is read in the unit of work that writes. The view answers for the records before the offset it has read up to, and the log for those from it on. To compose what is behind first would have taken the right to compose under the partition's lock, and would have failed every rollback in a partition that is stopped; to read every author from the log would have read every text of a long history. (2) An upload under a `File:` page's key is no revision of its text. Before, such a page whose newest record was an upload was refused as a thread. (3) The default summary is made before the lock is taken, so the rollback is refused with `alreadyrolled` where another revision has become the one to go back to since, or its author has been hidden on it or erased. A hiding takes no lock that the rollback has, so the rows of the revision to go back to and of those after it are held before the authors are read: a hiding is seen, or waits. (4) Two other acts took a whole list from the same view and could miss a record without saying so. A job's revert would leave a record standing that is in no list, and an undeletion that names revisions would bring back one that nobody named. Both compose what is behind before they list, and fail where composition is stopped, since a list that is not whole is no answer. Nuke's rollbacks are these; its list of candidates is the view's when it runs, which its runner has then caught up (6), and it can be run again. (5) The offset the view has read up to is now relied on, so it may not pass over a record. It could: a write that composes everything inline, a job's or a command's, composed 200 at most of the records that were behind before its own, and then moved the offset past the rest, which no composition would read again. It composes all of them now, as 03 §6.2 says. That mends no view that is short already: one is, where a command or a job of a release before this one wrote to a partition while its composition was over 200 records behind, as it is for a while once a partition that was stopped goes on. The records between those 200 and the writer's own have no row there, and only a rebuild makes them. A rollback therefore asks the log, under the lock, for the revisions above the one it goes back to, and where the view lacks one it is refused, says that the activity view is short of the log and that `triplespace rebuild` repairs it, and writes nothing. (6) To compose all that is behind while the partition is held makes every other write to it wait, seven to eleven seconds for 20,000 records in a debug build on the test machine. So a command that writes many records (an import, an adoption, a sync, a follower), when it opens its store, and a job runner, before each job, compose what is behind first, in the tenant's partitions and the instance's own, in batches that each commit. A command that writes one or two does not: it would wait for a backlog where it may write nothing. A partition whose composition stopped is tried too, though the sweep waits to try it again. An edit made meanwhile is then in the log at once; it is answered, as before, when what is behind is composed (0083 A9). What cannot be composed is left to the write that meets it, which fails and says why. Such a store also takes the right to compose together with the partition: an import that had locked an activity row by reading it, and then asked for the right, could deadlock with a composition. (7) A revision whose author is hidden on that revision is nobody's, as 09 §6.7 had it and the code did not: it ends a run, and its author is named in no summary and no error, whoever rolls back. The view's user bit says so, which a suppression of the author sets too; a suppression of the text alone hides no author, and the history shows the name. The site's form says so and offers no button, also to a moderator who is shown the name. For Nuke such a record is not the account's. An account hidden as a whole is one actor still, and "a hidden user" (A6). Chapter text: 09 §6.7, §4.3; 03 §6.2; 05 §3.3; 19 §6.3; 21 §4.1.

Replaced text: 09 §6.7, the item "One unit of work" and the last sentence of "Refusals"; 03 §6.2, what a write that composes everything inline does first.
