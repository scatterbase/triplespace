# 0104. Batches and the job runner

- **Status:** Proposed
- **Date:** 2026-11-08
- **Updated:** 2026-12-30 (A27)
- **Author:** James Hare / Claude Fable
- **Uses:** [0007](0007-actor-identity.md), [0024](0024-subsidiary-accounts.md), [0030](0030-edit-filters.md), [0047](0047-special-pages.md)

## Context

By 2026-11-08 every ingest run was a job in the log ([0002](0002-source-graphs-and-mass-ingest.md) §8.3; [0011](0011-logs.md) §6.3): a start record keyed by an instance-minted ID, records carrying the ID in their attestation, the `job:{id}` tag on activity rows, a feed filter by job, and `Special:Jobs/{id}` designed in [0010](0010-site-ui.md) §9 with **Revert this job…** among its actions. But no job runner existed: jobs ran only where the command line ran them, the import and export of [0008](0008-namespaces-and-document-pages.md) §9 and [0047](0047-special-pages.md) §8 ran on the request path and refused anything over a threshold, `Special:Jobs` was named and not built, and nothing reverted a job. Three tickets waited on that: the runner itself, editors' bulk edits through the ingest API with a review page, and bulk creation from a table or a CSV file, with QuickStatements syntax as a further input.

Wikidata's tools solved a related problem outside the wiki: an **edit group** ([Wikidata:Edit groups](https://www.wikidata.org/wiki/Wikidata:Edit_groups)) is a batch ID a tool writes into each edit summary, which a separate service indexes so that a batch can be found, reviewed and undone as one. The ID is the tool's own; nothing stops anyone from writing someone else's into a summary.

### Direction

James's direction, from the design discussion of 2026-11-08:

- **"Users submitting batch jobs \[should\] include their own batch IDs. The idea is to implement Wikidata:Edit groups as metadata built into the job. Batches are keyed by ID and an arbitrary value provided by the user. It can be anything so long as it uniquely identifies the batch of work. Since it's a potential vandalism vector it's hashed before being persisted in the log. This would allow bot operators and similar to identify their own contributions without waiting on being assigned an identifier. A batch can be rejected, at which point further edits with that batch ID are blocked, and existing ones may be reverted with one click."**
- **"Batch values are keyed by operator. If an identical string is used by two different operators, they are different batches."**
- **"Batch keys can be accepted on any write."**
- Rejection lives in the write path as a job state; a revert appends per-record inverses, attributed to the reverter, and skips a record changed since; both agreed on 2026-11-08.

## Decision

### 1. A batch is a job the submitter keys (amends 0002 §8.3; extends 0011 §6.3)

*Current text: [05](../architecture/05-providers-and-ingest.md) §3.3; [16](../architecture/16-logs-feeds-and-notifications.md) §2.2.*

### 2. Rejecting a batch (extends 0011 §6.3)

*Current text: [16](../architecture/16-logs-feeds-and-notifications.md) §2.2.*

### 3. Reverting a job, record by record (amends 0002 §8.3 and 0010 §9)

*Current text: [05](../architecture/05-providers-and-ingest.md) §3.3; [19](../architecture/19-site-ui.md) §3.10.*

### 4. The runner (extends 0083 §5)

*Current text: [16](../architecture/16-logs-feeds-and-notifications.md) §2.2; [21](../architecture/21-special-pages.md) §4.3.*

### 5. Permissions (extends 0016 §2)

*Current text: [09](../architecture/09-security-and-moderation.md) §2.2.*

### 6. API (extends 0012 §4 and §5)

*Current text: [18](../architecture/18-api.md) §2.3, §3.2.*

### 7. Log events (extends 0011 §6.1)

*Current text: [16](../architecture/16-logs-feeds-and-notifications.md) §2.3.*

### 8. Storage (extends 0013 §5.6)

*Current text: [03](../architecture/03-storage-caches-and-search.md) §4.12.*

### 9. UI (extends 0010 §9)

*Current text: [19](../architecture/19-site-ui.md) §3.10.*

### 10. Crates (extends 0005 §2)

*Current text: [22](../architecture/22-crates-and-stack.md) §2.1.*

### 11. Creating items from a table (extends 0002 §8.5 and 0047 §5)

*Current text: [05](../architecture/05-providers-and-ingest.md) §3.5; [21](../architecture/21-special-pages.md) §6.6.*

## Alternatives considered

- **A change tag `batch:{hash}` instead of a job.** Tags already exist, the feed filters by them and a filter could match one; but a batch also wants a page, a state and a revert, which are a job's, and a second mechanism beside jobs would be a parallel concept where one suffices.
- **Hashing the value alone.** Anyone could then submit under another operator's value and be reverted with it, or pass for their bot. Binding the hash to the operator makes the same string two batches under two operators, which is what James chose.
- **An edit filter as the rejection.** A rejected batch is a fact about one job; a filter rule naming a hash would be a second record of it, and filters are a tenant's policy over content, not the moderation of one job.
- **Reverting a job as one inverse change set.** Per-record inverses let a record someone has edited since be skipped and listed, as 0010 §9 already asked.
- **A separate worker binary.** 0083 §5's "one worker per partition" reads naturally as a process; but one binary with the worker as background tasks is simpler to run, and a second binary can host the same tasks later without a change to the jobs.

## Consequences

- **A bot operator needs no registry to be found.** Their batches are theirs by construction, and the raw value never reaches the log.
- **A batch is a moderation unit.** Rejecting one stops it in the write path and reverts it in one action, record by record.
- **Imports and exports leave the request path** once the runner carries them, and the thresholds of [0047](0047-special-pages.md) §8 become the line between streaming and a job.
- **One more state on a job.** `rejected` and `closed` join `running`, `finished`, `failed` and `interrupted`.

## Open questions

- **Q1. Reverting page and thread records.** *Settled by A14.*
- **Q2. Idle batches.** *Settled by A14.*
- **Q3. The queue beyond one process.** *Settled by A14.*
- **Q4. Moving back over the move's own redirect.** *Settled by A19.*

## References

- [Wikidata:Edit groups](https://www.wikidata.org/wiki/Wikidata:Edit_groups)
- [0002](0002-source-graphs-and-mass-ingest.md) §8.3, §8.5; [0011](0011-logs.md) §6.3; [0010](0010-site-ui.md) §9; [0083](0083-write-path-in-three-tiers.md) §5

## Amendment log

### A1. Calls made while building the runner

- **Date:** 2026-11-08
- **Source:** Direct: Claude, while building the job runner (SCA-172), 2026-11-08; confirmed by James, 2026-12-03
- **Change:** extends §4 and §8
- **Summary:** The line between the request path and a job for an import is a tenant setting, `import.sync_pages`, 100 pages by default, beside `export.sync_revisions`; the runner is paused by an instance setting, `jobs.paused`, which `triplespace job pause` and `resume` set. The queue row carries the upload (`payload`), the job's actor, a `heartbeat` the runner refreshes, the running job's `progress` and a `cancel` flag beside the columns §8 named; a claim whose heartbeat is two minutes stale is a dead run, which the next claim marks `job/interrupt`, naming as `by` the new job ID the work runs again under at once, since the jobs here are idempotent; a job that fails on its input gets its `job/fail` record and its row is deleted, not retried. The runner carries `import` in this phase: the follower, sync and adoption jobs still run where the command line runs them, which coverage shows against §4. A job's end is delivered to its actor's inbox, or its operator's, as 16 §5.2 lists under `job`, the one notification an account gets of its own action. Chapter text: 16 §2.2; 03 §4.12; [23](../architecture/23-configuration-and-registry.md) (`settings.toml`).

### A2. Calls made while building the batches

- **Date:** 2026-11-08
- **Source:** Direct: Claude, while building the batches (0104 §1–§3), 2026-11-08; confirmed by James, 2026-12-03
- **Change:** extends §1, §3, §6 and §8
- **Summary:** (1) `batch=` is taken by the entity write modules, `action=edit`, `action=move` and `action=delete`, and by the thread create and post routes as a `batch` field; the response carries the job as `batch`. The other writes (uploads, ACLs, settings, watches) do not take it yet, which coverage shows against §6. (2) The batch's job is opened in the write's own transaction, with `batch`, the hash, and `operator` in its parameters, source `batch` and graph `local` whatever it writes; `view.job` gains a `batch` column with an index for the write that looks the hash up. (3) A revert runs under the runner as the kind `revert`, so `POST /jobs/{id}/revert` answers with the queued revert job, and the records skipped are listed on that job's page, not in the response as §6 had it from 0012 §5; a running job is rejected or closed before it is reverted, and a rejection may queue the revert in the same call. (4) The inverses built: an entity record's state before it restored by the diff that interactive edits use, moved into `triplespace-api-ingest`; the deletion of an entity or page the job created; a page revision's previous text as an edit. A move, a deletion and a thread post are listed as having no inverse yet (Q1), as is a page's content-model change. A revert's `job/revert` on the reverted job names the revert as `reverted_by` and how many records were skipped. (5) A rejection notifies the job's owner as the `job` reason does its end. Chapter text: 16 §2.2; 05 §3.3; 03 §4.1; 18 §3.2 (`routes.toml`).

### A3. Calls made while building `Special:CreateEntities`

- **Date:** 2026-11-08
- **Source:** Direct: Claude, while building the table-based creation of items (SCA-277, SCA-281), 2026-11-08; confirmed by James, 2026-12-03
- **Change:** extends §11
- **Summary:** The table's columns are named by header convention rather than a mapping step: `label`, `description`, `aliases` with a language after a colon, else the wiki's; a property by ID. A cell is parsed in the plain forms the form takes (a number, a year or date, `text@lang`, `lat, lon`), shared with `Special:NewItem`, since `wbparsevalue` is not built. The rows are created as interactive writes under a keyed batch, one `wbeditentity` each, not as a queued `stream` job, so the report can name each row's ID at once; at most 500 rows a run. Match keys, references between rows, updating existing items and other entity types are left for the queued path. Chapter text: 21 §6.6; 05 §3.5.

### A4. A grid, drafts, matches, references between rows and new properties

- **Date:** 2026-11-08
- **Source:** 0106 §1, §2, §4, §5, §7, §8, §10
- **Change:** amends §11
- **Summary:** `Special:CreateEntities` keeps the pasted table as its canonical form and gains a grid over it, a mapping step for uploaded files, and drafts kept as Table pages with staged rows. A row that matches an existing item by a match key or by label and description adds to it; properties a table declares are created first, by holders of `property-create` only; rows are written in the order their references require; a statement's own reference replaces the default. Of what §11 left out, match keys, references between rows, updating (matched) items and properties are taken; qualifiers and Lua column transforms are not. Chapter text: 21 §6.6; 05 §3.5.

Replaced text: 21 §6.6.

Replaced text: 05 §3.5.

### A5. The page is named `Special:CreateManyEntities`

- **Date:** 2026-11-10
- **Source:** Direct: James, 2026-11-10 (review of SCA-307)
- **Change:** amends §11
- **Summary:** The page that creates items from a table is `Special:CreateManyEntities`, which says what it is for beside `Special:NewItem`. `CreateEntities` stays in the special-page registry as an alias: a GET of it is sent on to the new name with its subpage, so links and drafts' addresses written before the change still work. Earlier ADR text and log entries keep the name they were written with.

Replaced text: 21 §6.6.

### A6. Dumps join the queue, and a runner claims only its kinds

- **Date:** 2026-11-12
- **Source:** Direct: Claude, while building the dump job (SCA-309), 2026-11-12; confirmed by James, 2026-12-03
- **Change:** extends §4
- **Summary:** §4 has the runner run a dump, and A1 carried `import` alone, then `revert`. The calls made: (1) **`dump` is a kind of the queue**: its row names the tenant and, where it is not the tenant's `dumps.keep`, `keep`; the runner writes the job's `job/start` record in the tenant's `log`, with source `dump`, writes the tenant's dumps into `{dumps.dir}/{tenant}/` exactly as `triplespace dump` does, which stays, and writes `job/finish` naming the dump, its instant, its entity counts and each file with its size and digest; a dump that fails leaves no directory and gets its `job/fail`; (2) it is submitted by `triplespace job start dump --tenant {slug}`; **no route submits one and nothing schedules one**, since who may ask for a dump and how often one is made are not decided; (3) **a runner names the kinds it runs and the claim asks for those alone**: a row of a kind the runner does not run is never the row it looks at, where before such a row, once the oldest, kept every runner from every younger row; `triplespace-server`'s runners run `import`, `revert` and, into `--dumps-dir`, `dump`; this is also what will let adoption have a runner of its own (0013 A102); (4) `triplespace-api-ingest` depends on `triplespace-rdf` for the dump, an edge the crate map already allows; (5) **still not carried**: an export over `export.sync_revisions`, which waits on where a job's output is kept, for how long and who may fetch it; and the adoption, sync and follower jobs, which the command line runs: each reads a dump file or holds a session where the command runs, and how a server is given one is not decided.

### A7. Claims are one per partition and capped, and a job that fails before it starts is a failed job

- **Date:** 2026-11-13
- **Source:** Direct: Claude, after a review of the job queue (2026-11-13); confirmed by James, 2026-12-03
- **Change:** extends §4
- **Summary:** A review of the queue found three defects and two risks in what A1 built, and these are the calls made in mending them. (1) **One running job per partition is enforced between claimers.** The row lock alone did not: a claimer skipped the row another had locked and not yet committed as claimed, saw no running job in the partition, and claimed a second row of it, with `--job-runners` above 1 or two processes. A claimer now decides for a partition only under a transaction-scoped advisory lock on it, taken without waiting; the statement after the lock sees every claim of the partition committed before it, and a claimer that finds the lock taken passes on to the next partition with a job waiting, where before it had one candidate row and answered that nothing waited. (2) **A job is claimed at most `jobs.max_attempts` times**, a new instance setting, 3 by default. `attempts` was counted and never read, so a job that took its process down was run again every two minutes for ever. A stale claim on a job that has had its attempts is not run: the dead run gets its `job/interrupt` as before, naming as `by` a new job ID under which a start and a `job/fail` record are written, or, where the dead run wrote no start record, the start and fail records are written under the ID the job was submitted with; the row is removed. The error names the setting. (3) **An ID answered at submission is always a job.** A job that failed before its kind's work wrote the start record (a file that is not XML, a file with nothing this wiki can import, a revert of a job that does not exist) left no record, and its page answered 404 for an ID the caller had been given. The runner now writes a start record for it from the queue row (an import: the row's source and version, mode `import`, graph `pages`, the summary; a revert: source `revert`, mode `revert`, the job reverted and the reason; a dump: source `dump`), and then the `job/fail`, so the job shows as `failed` with its error. (4) **A runner whose claim was taken says so and writes nothing more to the queue for the row.** A heartbeat that updates no row means the row was claimed again under a new ID or removed; the runner logs it, and at the job's end, where the row is no longer its own, writes neither a fail record nor the row's deletion. The work itself is not stopped: nothing here can cancel a running job, so a run whose heartbeat stalled for two minutes may still write beside the run that replaced it, as before; the jobs carried are idempotent, which is what that leans on. A heartbeat that could not be written is logged, where it was dropped. (5) **A pass that cannot read `jobs.paused` claims nothing**, where it had run as if not paused. Not changed: an import's talk conversion runs after the job's finish record, so a store error there leaves the job `finished` with the error in the server's log alone; mending it means writing the finish record after the conversion in the import shared by the command line, the request path and the runner, which is left for a decision. Chapter text: 16 §2.2; [23](../architecture/23-configuration-and-registry.md) (`settings.toml`).

### A8. A job that lost its claim is stopped, and an import's talk pages are its own work

- **Date:** 2026-11-13
- **Source:** Direct: James, 2026-11-13, asked that the two things A7 left be fixed; the calls in how are Claude's, while fixing them; confirmed by James, 2026-12-03
- **Change:** amends §4
- **Summary:** A7 left two things. (1) **A job whose claim was taken is stopped.** The runner's heartbeat, on finding the row no longer its job's, ends the work where it stands; before, the work ran on beside the run that had taken the claim, each checking what the other had written in transactions of its own. What the stopped run had committed stays, and the other run goes on from it, as after a runner's death. (2) What made stopping safe: **a unit of work that is neither committed nor rolled back closes its connection**, where it had gone back to the pool still inside its transaction, for the next unit of work to run inside and commit with its own; this held for every unit of work an error returned past, not only for a stopped job. (3) A dump's files are written on a thread that is not stopped: it finishes them, and the stopped job records nothing of them; the run that took the claim writes the dump again. (4) **An import's talk pages are converted within the job**: after its pages, since a thread needs its subject page and authors, and before its finish record, which now carries the conversion's counts as `talk`; a conversion that cannot be written fails the job, with its `job/fail`, where it had left the job `finished` and the error in the server's log. This holds for `action=import`, the runner and `triplespace import` alike; an adoption converts after its job, as before. (5) A talk page whose unit of work is rolled back no longer leaves the surrogates it minted in the conversion's memory, where a later page would have attributed posts to an actor with no record.

Replaced text: 16 §2.2.

### A9. Exports, adoptions, syncs and followers join the queue

- **Date:** 2026-11-13
- **Source:** Direct: James, 2026-11-13, chose, of the options put to him: the blob store for a queued export's file; its submitter alone to fetch it, for seven days; a path on the server for an adoption's or a sync's dump; and one pass a row for a follower. The rest are Claude's calls, while building them (SCA-309); confirmed by James, 2026-12-03
- **Change:** extends §4
- **Summary:** A6 (5) left four kinds uncarried, each waiting on a decision. With James's four: (1) **the work of a kind may live above the queue's crate**: a runner is given it by the process that runs it, and claims the kind only then; the export's work is the REST API's, which reads a request as `POST /export` does, and the adoption's, the sync's and the follower's are the command line's own functions, run from a row whose parameters are the command's arguments; (2) **`export`**: `POST /export` over `export.sync_revisions` from a signed-in account on a server with a blob store answers `202` with the job and the URL of its file, where it answered `413`; the job reads as its submitter may read **when it runs**, not when it was asked for, and fails if the account is gone or may no longer read; it streams the XML, or writes the `records` document, to `{tenant}/job/{id}/` (0039 A16) and names the file, its size, what was missing and its notices in the finish record, which the job projection keeps; (3) **`GET /export/{id}`** answers the account that asked, and to anyone else that there is no such export: `202` while the job waits or runs, the file when it has finished, its error when it failed, and `410` once the file is older than **`export.keep_days`**, a tenant setting, 7 by default; the site serves the same at `Special:Export?job={id}`; (4) **an account has at most five exports queued or running** on a tenant; `POST /export` takes no token, as before, and is counted against no rate class, which is left as it was: whether a queued export should need a token, since a job is a write of a kind, is not decided; (5) **`adopt` and `sync`** are queued by an operator with `triplespace job start adopt` or `sync`, the dump a path the server process must be able to read; no route queues one; each runs under the ID the queue minted, which the job's header now carries to its start record; (6) **`follow`**: a row runs one pass and is put back, unclaimed, its attempts counted afresh, not to be claimed before `follow.interval` (or the row's own interval) has passed, which `ops.job_queue.not_before` holds; cancelling the row ends the following; the follower's records name its own daily job (0092 A6), not the row, whose ID `Special:Jobs` shows as queued for as long as the follower runs; (7) **followers have a runner of their own on the accounts login** (0013 A103); (8) work whose future cannot cross threads runs on a thread of its own and **is stopped there when its claim is lost**, which now holds for a dump too, where A8 (3) left its thread running; (9) the server takes `--blob-dir` (`TRIPLESPACE_BLOB_DIR`), the `fs` backend's directory, which every replica and runner must share. Not built: a route or a schedule that queues a dump, an adoption or a sync, and stopping a follower from the site.

### A10. Queuing an export needs the session's token

- **Date:** 2026-11-13
- **Source:** Direct: James, 2026-11-13: "Require a token to queue an export."
- **Change:** extends §4
- **Summary:** A9 (4) left open whether queuing an export should need a token. James decided that it does. `POST /export` is still a read where it answers in place, and takes no token then; where the selection is over `export.sync_revisions` and would be queued, a request made with a session must carry the session's CSRF token as `token` in the body, as every write with a session does, and is refused `403 badtoken` without it, nothing queued; a request made with a bearer key needs none. The token is the request's and is not kept in the queue row. `Special:Export`'s form carries the token of a reader who is signed in, as `wpEditToken`, and passes it on; an anonymous reader's form carries none, and stays as cacheable as it was.

### A11. `Special:CreateManyEntities` closes its batch when its run ends

- **Date:** 2026-11-15
- **Source:** Direct: James, 2026-11-15, after using the page: "The job finishes but keeps saying 'in progress' even after refreshing the page."; the closing as its remedy, Claude, while building it, 2026-11-15; confirmed by James, 2026-11-15
- **Change:** extends §11
- **Summary:** A keyed batch stays `running` until its submitter closes it (§1), and the page never did, so a finished run read as running for good. When its run ends the page closes the batch, as the submitter it acts for, and the job reads `closed`. A batch rejected during the run is left as it is. If the closing fails, the report says so and names the job, whose page can close it. A later run under the same batch value opens a new job, as §1 has it for a closed batch.

### A12. A follower's failed pass is tried again

- **Date:** 2026-11-21
- **Source:** Direct: Claude, while building `instance provider add` (0018 A40), 2026-11-21; confirmed by James, 2026-11-21, as amended by A13
- **Change:** extends §4
- **Summary:** A `follow` row whose pass fails is put back as a pass that succeeded is, not to be claimed before `follow.interval` has passed, and the failure is reported in the server's log; it is not failed and removed as other jobs are. A follower runs for as long as the instance mirrors the provider, and a failure that removed its row ended the following for good over a lagged replica or a dropped connection, which upstream wikis have daily; the next pass starts from the position the last good pass saved, so nothing is skipped. Cancelling the row stops a follower that keeps failing, since between passes the row waits unclaimed. This also answers how long a follower waits on a wiki lagged past its retries: it waits out its interval and tries again. Chapter text: 16 §2.2.

### A13. A failing follower backs off, and gives up after a number of failures

- **Date:** 2026-11-21
- **Source:** Direct: James, 2026-11-21, reviewing A12: "an exponential backoff with a configurable number of retries with some sensible default"; the doubling from `follow.interval`, the hour's cap, the default of 10 and the count kept in the queue row, Claude's proposal, approved by James the same day
- **Change:** amends A12
- **Summary:** A follower whose pass fails waits twice as long as after its last failure before the next pass, starting from `follow.interval` and capped at an hour (or the interval, where that is longer), and its job fails as other jobs do once `follow.max_failures` passes in a row have failed, a tenant setting, 10 by default, about six hours of failures at a one-minute interval. A pass that succeeds starts the count again. A12 retried at the interval for ever. The count of failures in a row is kept in the queue row, `ops.job_queue.failures`, which a failed pass raises and a successful one sets to 0. Chapter text: 16 §2.2; 23 (the setting).

Replaced text: 16 §2.2 ("put back the same way, so that a follower outlives a bad hour upstream; the next pass starts from the position the last good one saved, and cancelling the row stops a follower that keeps failing").

### A14. A revert hides posts, an idle batch closes itself, and processes share the queue as claimers

- **Date:** 2026-12-03
- **Source:** Direct: James, design discussion of 2026-12-03 (SCA-346, SCA-485)
- **Change:** amends §1, §3; extends §4
- **Summary:** Three open questions are settled. (Q1) A job's revert hides a post in a thread, as Nuke hides one (0047 §7), where the person reverting may hide posts, and lists it on the revert's page where they may not: hiding can be undone, and a revert that leaves a batch's posts standing has not undone the batch. (Q2) A keyed batch that has taken no write for a period closes itself, as its submitter would close it; the period is a setting, 24 hours by default and waivable, so that `Special:Jobs` does not fill with open batches. (Q3) Several server processes share the queue as claimers and nothing more: any of them claims any job its runners carry, and nothing divides the work between them. What keeps that safe is built: one running job per partition under an advisory lock and a cap on claims (A7), a job that lost its claim stopped (A8), and a stale heartbeat marking a dead run (A1). None of the three is built at this entry: the inverses are SCA-343, the two-process test SCA-344, and the idle period's setting is named and registered with its build. Chapter text: 05 §3.3; 16 §2.2.

Replaced text: 05 §3.3; 16 §2.2.

### A15. How a revert hides a post, and what it does with a thread's other records

- **Date:** 2026-12-04
- **Source:** Direct: Claude, while building the revert's post hiding (A14, SCA-343), 2026-12-04; confirmed by James, 2026-12-04
- **Change:** extends §3
- **Summary:** A14 has a revert hide a post as Nuke hides one, and Nuke is not built, so the build settles what hiding is. The revert writes an ACL on the post's record that restricts its `text` part to the tenant's deletion group, as revision deletion hides a revision's text; parts of the record hidden already stay hidden, under the group that hides them. The right is the one the ACL writer asks for such an ACL, `deleterevision`, and a reverter without it has the post listed with that right named. A post is hidden whatever was posted after it: the later posts are other people's replies, not changes to this post, so the changed-since rule does not apply. A post hidden already is listed, and nothing is written, which is what makes a second revert write nothing. A thread the job began is deleted, as a page it created is, and the changed-since rule does apply there: a thread someone else has posted in is listed and left. A page, entity or thread the revert would delete that is deleted already is listed too, where before this entry a second revert wrote the deletion again. A thread's other operations written under a batch, an edit to a post, a move, a status change, have no inverse yet and are listed. Chapter text: 05 §3.3.

Replaced text: 05 §3.3.

### A16. The idle period is `batches.idle_close`, and the server looks every minute

- **Date:** 2026-12-04
- **Source:** Direct: Claude, while building the idle batch's close (A14, SCA-346), 2026-12-04; confirmed by James, 2026-12-04
- **Change:** extends §1
- **Summary:** A14 left the idle period's setting to be named with its build. It is `batches.idle_close`, a tenant setting of type duration, `PT24H` by default, and `PT0S` waives the close, as `PT0S` turns off `follow.tail`. A running server looks once a minute for keyed batches whose newest record, the one that opened the batch where it has no other, is older than the period, and closes each in its own transaction, checking under a row lock that the batch is still running, so that two processes looking at once close it once. The `job/close` record is attributed to the batch's own actor, since the batch is closed as its submitter would close it, and carries `idle: true` so that a reader can tell it from a close the submitter made. A write that names the value before the server has looked joins the old batch, which is then no longer idle; the period is not enforced at the write. Nothing closes idle batches while no server runs. Chapter text: 16 §2.2.

Replaced text: 16 §2.2.

### A17. A revert's inverses name what they take back

- **Date:** 2026-12-05
- **Source:** Direct: James, confirmed 2026-12-06; Claude's call while building the reverted mark
- **Change:** extends §3
- **Summary:** The first record of each inverse a job revert writes for an entity record or a page revision carries `reverts` in its attestation, naming that record by its offset under the key, as a rollback's first record names its run (0117 A2). The activity view tags the named row `mw-reverted`. A record the revert skips is not tagged, and neither is one it answers with a deletion or by hiding a post, which write ACL records elsewhere. James asked for the key to be generic across rollback and jobs (2026-12-05). Chapter text: 05 §3.3; 09 §6.7.

### A18. A revert takes back moves, deletions and content-model changes

- **Date:** 2026-12-06
- **Source:** Direct: James, 2026-12-06, on SCA-343, and the same day on the conditions Claude proposed while building them
- **Change:** extends §3
- **Summary:** A job revert moves a page back to the title a move took it from, where no other page or reservation holds that title; the redirect the move left is a `create` of the same job, newer than the move, so the revert has deleted it by then. An edit to the page since does not hold the move back; a later move that neither job wrote does. The move back leaves no redirect, needs nothing beyond `ts-revertjob`, and carries `reverts`, as the other page inverses do (A17). A deletion of a page or an entity is lifted as `action=undelete` lifts one, whole, keeping the ACL's other restrictions, for a person who holds `undelete` and can read what was deleted; it is listed where they do not, where the ACL has a newer record from elsewhere, where the target is no longer deleted, and where the page's title has been taken. A page revision that changed the content model is taken back with the previous model and the previous text in one `edit`, without a test of `editcontentmodel`. A suppression, a restore, a protection and the hiding of a revision's parts stay without an inverse. Chapter text: 05 §3.3.

### A19. A revert displaces a move's own redirect under `delete-redirect`

- **Date:** 2026-12-06
- **Source:** Direct: James, 2026-12-06, settling Q4
- **Change:** extends §3
- **Summary:** The redirect a move of the reverted job left is deleted by the revert for a holder of `delete-redirect`, the right a move back over such a redirect needs (10 §2.5), and not only for a holder of `delete`: where the redirect has its one revision, still points at the page that moved, and nobody has moved that page again, so that the move is one the revert takes back. The permission model is unchanged: every registered user holds `delete-redirect` by default, and a wiki that takes it away takes it away from reverts and moves alike. Any other page the job created still needs `delete`. Chapter text: 05 §3.3.

### A20. A job's record and its revert tell and touch nothing the reader may not read

- **Date:** 2026-12-07
- **Source:** Direct: Claude, while testing the job routes against restricted pages, 2026-12-07; confirmed by James, 2026-12-07
- **Change:** extends §3; extends §6
- **Summary:** Two calls made while attacking the job routes. A revert reaches no further than its actor reads: a record whose target a confidential restriction keeps from the person reverting is listed and left as it is, whatever its inverse would be, as §3 already had it for an undeletion; before, a holder of `ts-revertjob` outside a page's group could put back text on that page, or take it away, by reverting a job. And a queued job's parameters are shown to its submitter alone: `GET /jobs` and `GET /jobs/{id}` answer `params: null` for a job that waits or runs under the runner to everyone else, since the parameters are the request as it was made and may name what only the submitter reads; before, a queued export listed its pages, restricted ones among them, to every reader. Chapter text: 05 §3.3; 18 §3.2.

### A21. A revert puts back no hidden text or state

- **Date:** 2026-12-30
- **Source:** Direct: Claude, while building the fixes of the 2026-12-29 review of 0126, 2026-12-30; unconfirmed
- **Change:** amends §3
- **Summary:** A job's revert skips a record whose previous text or state is hidden from anyone and lists it with that reason, as it does where the previous text is erased. It wrote the hidden text as a new, public edit. The previous state is read under the lock of the write, and a deletion it lifts or a post it hides is written over the restrictions that stand then (0023 A29). The reasons are 0126 A67. Chapter text: 05 §3.3.

Replaced text: none.

### A22. A revert deletes an entity only where the job created it

- **Date:** 2026-12-30
- **Source:** Direct: Claude, while building the fixes of the 2026-12-30 review of 0126's branch, 2026-12-30; unconfirmed
- **Change:** amends §3
- **Summary:** A job's revert took a record with no earlier state for the entity's creation and deleted the entity. There are three reasons for there being none, and the record's own operation tells the first from the rest. (1) The record is a `create` or an `adopt`: the job made the entity, and the inverse is its deletion, as before. (2) The wiki has earlier change sets of the entity and all of them are erased: the revert deleted an entity that the job had only changed. The record is now listed, with the reason a page's gets, that the previous state is erased. (3) The wiki has no earlier change set, and the entity is a mirror's or a source's: the job's was the first local statement about it, and the revert tried to delete an entity that is not the wiki's to delete. Now what the wiki said is taken back to nothing, by the operations that remove it, and the entity stays as its source has it. A record whose own content is erased is listed, since its operation is gone with it. An earlier state that is hidden was listed already (A21). Chapter text: 05 §3.3.

Replaced text: none.

### A23. A revert's edits need `edit`, and a key moves nothing back that its grants do not cover

- **Date:** 2026-12-30
- **Source:** Direct: Claude, while building the fixes of the second 2026-12-30 review of 0126's branch, 2026-12-30; unconfirmed
- **Change:** amends §3; extends A18
- **Summary:** A job's revert puts back a text or a state where the person reverting holds `edit` on the page or the entity, and `editinterface` for a page of the interface. What they may not write is listed with the right it needs, as a deletion without `delete` was. The edits had no test but reading. So a restriction of `edit` on the target holds against a revert as against an edit. A move back needs nothing beyond `ts-revertjob`, as A18 has it. A18 speaks of a person and not of a credential: where the request that asked for the revert had less than its account, by a key's grants or by a block on its address, a move back needs what `action=move` asks at both titles, so that a key does by a revert no more than its grants allow (0118 A36). 0118 §6, written two days after A18, has every record a job writes pass the checks of the write path, "the edits and moves a revert undoes" among them, which would ask for `move` in a session too. A18 is the more explicit of the two on this act and is kept; which of them is to hold for a session is James's to say. The rest of A18 stands as well: a revision that changed the content model is taken back without a test of `editcontentmodel`, and the move back leaves no redirect. Chapter text: 05 §3.3; 09 §9.5; `routes.toml`.

Replaced text: 05 §3.3, of the rights of a revert's records.

### A24. A job's deletions and undeletions ask what restricts the target

- **Date:** 2026-12-30
- **Source:** Direct: Claude, while building the follow-ups of 0126, 2026-12-30; unconfirmed
- **Change:** amends §3; extends A23
- **Summary:** A revert's deletions and undeletions, and a Nuke's deletions, need `delete` or `undelete` on the target and not only in the person's groups, as `action=delete` and `action=undelete` do. A23 did this for a revert's edits and left these with a test of the right alone, so a page whose `delete` is restricted to a group could be deleted by a revert or a Nuke of an administrator outside it, who could not delete it by hand. What encloses the target counts too: its namespace, a parent page, a set. With `deletetalk` a Nuke asks the same of the talk page, and leaves a page whose talk page it may not delete, as `action=delete` refuses the whole; a talk page the person may not know of is left where it is and nothing is said of it. The redirect a job's move left still goes with `delete-redirect` alone (A19), asked on the redirect's own restrictions. What is refused is left and listed with the reason, and the job goes on. What was deleted before is not looked for. Chapter text: 05 §3.3; 09 §9.5; 21 §4.1.

Replaced text: none.

### A25. A move is taken back by a person who may move pages

- **Date:** 2026-12-30
- **Source:** Direct: James, 2026-12-30, on the question A23 left to him
- **Change:** amends §3; amends A18, A23
- **Summary:** A revert moves a page back only for a person who may move it, in a session as with a key. A18 had a move back need nothing beyond `ts-revertjob`, and 0118 §6, decided two days later, has every record a job writes pass the checks of the same act made by itself, a revert's moves among them. A23 kept A18 for a session and asked which holds. James: "They should also need the right to move pages." The rights are those `action=move` asks at both titles: `move` and `edit` where the page is, `createpage`, `edit` and `move` where it goes back to, and what either namespace asks beside them, each on what restricts the title. What the person may not move is left where it is and listed with the right it needs. The redirect the move left stays with it: a revert takes records newest first, so it would delete the redirect and then be refused the move, and the old title would lead nowhere. So such a redirect (A19) goes only for a person who may also move the page back. Kept from A18, and not asked of James: the move back leaves no redirect without a test of `suppressredirect`, and a revision that changed the content model is taken back without one of `editcontentmodel`. Chapter text: 05 §3.3; 09 §9.5; `routes.toml`.

Replaced text: 05 §3.3 and 09 §9.5, of a move back in a session.

### A26. A content model is given back by a person who may change content models

- **Date:** 2026-12-30
- **Source:** Direct: James, 2026-12-30, on the question A25 left open
- **Change:** amends §3; amends A18, A25
- **Summary:** A revert that gives a page back the content model it had needs `editcontentmodel` on the page beside `edit`, in a session as with a key. A18 had a revert put the model back without a test of its own. Asked whether someone who reverts a content-model change also needs the right to change content models, James said yes. What the person may not take back is left and listed with the right it needs. The right is asked where the page's model would change, and not wherever a record changed it: where a job changed the model and changed it back, the text from before both goes back under the model the page has. A page left under its new model keeps its text too. A revert takes records newest first, so a text the job wrote before it changed the model would otherwise go back under the new one, wikitext under `json`; it goes back under the model it was written under, by a person who may change it, or not at all. Still kept from A18, and not asked of James: a move back leaves no redirect without a test of `suppressredirect`. Chapter text: 05 §3.3; 09 §9.5.

Replaced text: 05 §3.3, of a revision that changed the content model.

### A27. A redirect stays wherever its page does, and a scoped right holds for a job

- **Date:** 2026-12-30
- **Source:** Direct: Claude, while fixing the findings of the daily review of 2026-12-30, 2026-12-30; confirmed by James, 2026-12-30
- **Change:** amends §3; extends A24, A25
- **Summary:** A revert keeps the redirect a move left wherever it leaves the move, and a right held through a scoped group holds for a job as it does for the act. **(1) The redirect.** A25 kept it where the person may not move the page back, and 0126 A77 then had a move back to a hidden title left, without a word on the redirect: a revert came to the redirect first, deleted it, and left the move, so the old title led nowhere. Whether the page goes back is now asked in one place, for the move and before it for its redirect, and an erased title is a reason as a hidden one is. The redirect is listed with the reason the move is not taken back. The alternative was to take the move and its redirect back in one unit of work, which would close the moment between the two in which the title can still be hidden, and would change what a revert counts as one record; it is left. **(2) The scoped right.** A24 asks for `delete` and `undelete` on the target with what encloses it, and the writer of the record then asked for the right everywhere, so a revert or a Nuke by a person who holds `delete` within a namespace or a set was refused the page that `action=delete` lets them delete. The writer is given what encloses the target, for a revert's deletions, undeletions and hidden posts and a Nuke's deletions, hidden posts and summaries. What encloses a target is told by one function for requests and jobs. That function names what encloses an entity, which `action=delete` and the ACL routes did not, so a scoped right reaches an entity in its scope there too, as 09 §3.4 has it. Whether a scoped `delete-redirect` displaces a redirect stays as it was: it does not. Chapter text: 05 §3.3; 09 §9.5.

Replaced text: 05 §3.3, that the redirect stays where the person may not move the page back.
