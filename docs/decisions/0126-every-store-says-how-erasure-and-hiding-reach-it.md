# 0126. Every store says how erasure and hiding reach it

- **Status:** Proposed
- **Date:** 2026-12-18
- **Updated:** 2026-12-26 (A28)
- **Author:** James Hare / Claude Opus
- **Uses:** [0013](0013-postgres-storage.md), [0023](0023-moderation.md), [0039](0039-files-and-media.md), [0119](0119-the-shared-cache-in-valkey.md)

## Context

03 §9.6 says that erasure, hiding and a visibility change reach every layer, and 01 §5.3 that the writer brings the views to what a rebuild derives, in the unit of work that appends the `erase` record. Neither says how a table or a cache added later joins that path. As built, each is joined by hand: `rederive` in `triplespace-projections`' `erasure.rs` calls a fixed sequence of functions, one written for each table someone remembered, and the moderation projection does the same for hiding. The only part that finds tables by itself is the VACUUM queue, which reads `pg_stat_xact_user_tables` for `log` and `view` and passes over `private`.

The daily reviews of 2026-12-16 to 2026-12-18 found the same gap five times, each in a table or cache the sequence did not name:

- An erasure did not purge a record's kept diff, the `d:` keys of L1 (fixed in PR 491; 0119 A10).
- Erasing an upload left `view.file`, `view.file_version` and `view.blob`, so the bytes stayed served; `files.rs` said so in its own header. Fixed by hand in PR 530 (0039 A23).
- Erasing a post's text left it on the cached talk pages that list the thread; only a whole-thread erasure reached them (fixed by hand in PR 530; 0019 A45).
- An erasure reached no `sug:` key, the suggestion lists (0119 A11).
- The erasure of an account's binding and of a link call `append_erase` directly, and so reach neither `rederive`, the purge queue nor VACUUM (`accounts.rs`, `links.rs` of `triplespace-api-ingest`).

Reading the code for this ADR found more of the same kind, untested: `ops.blob_delete` had no writer, so no byte was ever freed, until PR 530 and PR 533 (0039 A25) added one by hand; nothing queues the `file:` and `blob:{scope}:{h}` tags media responses carry, though 03 §9.6 says each erasure, hiding and takedown of a file purges them; `view.post.hidden` is written by no code; and erasure reaches none of `view.job`'s parameters, `view.report_entry`'s detail, or the `private` tables that keep a name or a reason (`private.account_request`, `private.ip_block`, `private.api_key`). Some of these may hold nothing a record's erased part held; nothing in the code says which.

0014's Consequences promise "a test runs an erasure end to end and checks every layer". The test that exists (`tests/moderation/erasure.rs`, `views()`) compares 17 hand-listed queries against a rebuild, so a table added later is not in it, and it reads no cache.

[0118](0118-enforcement-below-the-handler.md) §12 met the same shape of problem for reading, and answered it with declarations that a check compares with the database (`view-tables.toml`, `outputs.toml`) and a battery that plants markers. Neither file is written yet (registry README, *Pending allocations*), and their fields are the draft's until they are. This ADR adds the erasure and hiding columns to those declarations before they are written, and the erasure counterpart of the marker battery.

### Direction

James's question, after the daily review of 2026-12-18: **"Are there architectural changes you would make that would prevent these kinds of leaks and gaps?"** To the four changes proposed in reply, of which this is the first: **"Draft the ADRs"**.

## Decision

### 1. Every content table and output declares its erasure and hiding (extends 0118 §12)

*Current text: [03](../architecture/03-storage-caches-and-search.md) §9.9; [09](../architecture/09-security-and-moderation.md) §9.8.*

### 2. One entry point applies an erasure (extends 0006 §7)

*Current text: [01](../architecture/01-log-and-records.md) §5.3; [03](../architecture/03-storage-caches-and-search.md) §9.10.*

### 3. The erasure battery (extends 0118 §12)

*Current text: [03](../architecture/03-storage-caches-and-search.md) §9.11; [09](../architecture/09-security-and-moderation.md) §9.8.*

## Alternatives considered

- **A test per finding.** What the fixes so far have done. Each test proves the table it names; none finds the next table, which is where every finding above was.
- **Only the battery, with no declaration.** The battery finds a marker in a table nobody listed, which is its point; but it finds it after the fact, in CI, with no record of what each table is meant to do, so a reviewer cannot tell an intended `expires` from a forgotten purge. The declaration makes the intent reviewable and the battery proves it.
- **A trait implemented by every table's module.** Enforces the handler at compile time, but a table has no Rust type to hang it on until it has an owner (0129 §1), and the database, not the code, is where a new table appears first. The dispatch list checked against the migrated database catches a table whose author wrote no Rust at all.

## Consequences

- **A table or output added without saying what erasure and hiding do to it fails the build,** as one added without a read policy will under 0118 §12 rule 1. Review reads the declaration.
- **The five findings above would each have failed the battery** on the change that introduced the table or the cache, and two of them (the file tables, the binding and link erasures) would also have failed the declaration check.
- **The erasure path becomes data-driven.** `rederive` stops being a sequence to keep in order by hand; what it bumps, tags and vacuums comes from what the handlers report.
- **Cost.** The two registry files gain three fields (73 table entries across `view` and `private`, about a dozen outputs). The dispatch is a refactor of `rederive` and of the moderation projection's `apply`, with no change to what either does where it already works. The battery is the largest piece: it reuses the fixtures and the request generator of 0118 §12 rule 4 and adds a stub purge hook and a scan of every text column.
- **Migration.** In three steps, each landing alone: the declarations and their check, with a list of tables not yet declared that only shrinks; the battery, with its list of known leaks, which starts with what the reading above found and only shrinks; the dispatch, which empties the binding and link exceptions.
- **PR 530, now merged, fits without change.** Its handlers for the file tables and the talk pages become those tables' entries in the dispatch; the battery would have found both.

## Open questions

- **Q1. Where `private`'s tables are declared.** 0118 A4 confirmed `view-tables.toml` for `view`. The draft adds `private-tables.toml` beside it, with no `read` field, since the reader role reads no `private` table. The alternative is one file for both schemas under a new name.
- **Q2. Whether `ops` is declared.** Its tables hold queue rows and positions. The draft leaves it out and lets the battery's scan cover it, so a queue that copies a part of a record is found without a declaration.
- **Q3. Whether erasing an upload's version reaches the page's creation record.** A first upload writes two records in one request: the description page's creation and the version. Both carry the upload's comment, and where the upload gave no `text` the comment is the page's text as well (12 §3.1). Erasing the version's record, as 12 §5.2 has it, erases that record's parts and leaves the same words in the other, where the battery found them (A8). The choices are to leave it so, since each is a record of its own and the page's record can be erased in its turn; to have the page's creation record carry no comment of its own, and the history show the version's; or to have the erase route offer both records when it is given a first version. The draft leaves it so and has the test say where the comment stays.
- **Q4. Whether the purge queue keeps an erased hash.** The tag that purges a file's bytes from the caches is `blob:{scope}:{sha256}`, so the purge queue's row for an erased version holds the hash that the erasure took out of the log, and nothing takes a row of `ops.purge` away (A8). A hash is not the bytes, but it lets someone who holds the same file show that the instance held it. The choices are to prune the queue behind its slowest consumer once a row is older than some age; to tag the bytes by something that does not name them; or to accept it, as the log's own leaf for the erased part is accepted. The draft changes nothing and has the test name the column.
- **Q5. Whether the records of accounts, groups, ACLs and jobs are erased.** Thirteen tables of `view` are written by records that no entry point erases: an actor's, a group's, a membership's, a block's, an ACL's, a signing key's, a config, a keyed mapping, a hold and a job's events (A18). Their entries name the module that applies the record, and three of those modules write nothing for an erased record, so a rebuild and an incremental replay would disagree if one were erased. The question is which of these records an erasure may take (an account's vanishing empties its name, 0010 A6, and has no route), and whether their handlers are then called in the erasure's unit of work as a revision's are (§2).
- **Q6. What is done about the outputs that erasure or hiding does not reach.** *Settled by A20.*

## References

- `docs/audits/access-control-2026-12-08.md`, the reading 0118 rests on.
- The daily reviews of 2026-12-16, 2026-12-17 and 2026-12-18, and the pull requests that fixed their findings: 491, 494, 498, 508, 530.

## Amendment log

### A1. The table declarations and their check, with a list of what is not declared yet

- **Date:** 2026-12-22
- **Source:** Direct: Claude, while building 0126 §1, 2026-12-22; unconfirmed
- **Change:** extends §1
- **Summary:** `view-tables.toml` and `private-tables.toml` are written with `holds`, `erase` and `hide`, and `triplespace-db` checks them against a migrated database. Four calls were made. Each file opens with `undeclared`, the tables with no entry yet, checked both ways so that it only shrinks: the migration's first step asked for the declarations of every table at once, and what a table holds and how it is reached is a statement about privacy that is better made table by table and reviewed than written for seventy tables in one change. Two tables of `view` and four of `private` are declared. A handler is named inside the value, `erase = { rederive = "activity" }` and `hide = { flag = "moderation" }`, where the text had the word and the name apart. An entry that holds nothing must say `why` and may say neither `erase` nor `hide`. And the files follow the draft answers to Q1 and Q2: `private` has its own file, and `ops` is not declared. `view-tables.toml` has no `read` field yet (0118 §12), since the parser rejects a field it does not know and neither the reader role nor its check is built. Chapter text: 03 §9.9, 09 §9.8.

Replaced text: 03 §9.9.

### A2. The tables of a page, of a thread and of an entity's revisions are declared

- **Date:** 2026-12-22
- **Source:** Direct: Claude, while building 0126 §1, 2026-12-22; unconfirmed
- **Change:** extends §1
- **Summary:** Eleven more tables of `view` have entries: `entity_revision`, `page`, `page_text`, `page_link`, `page_category`, `redirect`, `thread`, `post`, `thread_attachment`, `talk_page` and `talk_page_thread`, each with the function that already brings it to what a rebuild would leave. Three calls were made. A handler is named for the module of `triplespace-projections` that does the work today, since §2's dispatch has no names yet; they will be renamed to its names when it is built. A table that holds only IDs, offsets and times drawn from a record's operation, such as `talk_page_thread`, is declared as holding `content` rather than nothing, because the row exists only while the record's content does and an erasure by subject must take it. And `page` and `post` are declared as hidden by a flag, as `activity` is, though every list also filters them by the viewer; an entry has one `hide`, and the stored flag is the one an erasure battery has to find set. Chapter text: 03 §9.9.

Replaced text: 03 §9.9.

### A3. The tables of an entity and of a file are declared

- **Date:** 2026-12-23
- **Source:** Direct: Claude, while building 0126 §1, 2026-12-23; unconfirmed
- **Change:** extends §1
- **Summary:** Eleven more tables of `view` have entries: `graph_state`, `entity_source`, `entity`, `term`, `identifier`, `entity_ref`, `entity_ref_delta`, `entity_ref_count`, `file`, `file_version` and `blob`, each with the function that already brings it to what a rebuild would leave. Two calls were made. The tables an entity's composition writes (`entity`, `term`, `identifier` and the three of `entity_ref`) name `entities` or `refs` as their handler, though an erasure only queues the composition and the worker writes the rows after the erasure's unit of work has committed; so does `entity_ref_count`, which the worker folds later still. §1 has `rederive` mean the erasure's own unit of work, so these seven are declared for what reaches them and are not yet what the rule asks: §2's entry point is where the composition would have to run, or the value would need a second form. And a count of referring entities is declared as holding `content`, as A2 declared a table of IDs, since the target it counts for is named by a statement. What each entry says of hiding is the mechanism the design gives the table; that every read of it filters by the viewer was not audited table by table, which is §3's battery. Chapter text: 03 §9.9.

### A4. An erasure composes the entity in its own unit of work

- **Date:** 2026-12-23
- **Source:** Direct: James, design discussion of 2026-12-23
- **Change:** extends §2; amends §1
- **Summary:** An erasure that folds an entity again composes it in the erasure's unit of work, and does not queue the composition for the worker. A3 found that the tables a composition writes were reached only when the worker ran, so that a search, a label lookup or a suggestion read between the erasure and the worker still found an erased label; the alternative, a second value in the registry for a table reached by a queue, was not taken, since §1 already promises the erasure's unit of work. `erasure::rederive` composes each entity after its states are folded and its cursor set back, and `rederive_mirror` each tenant's overlay of a mirror's entity. One call was Claude's, while building, and is unconfirmed: the composition takes the order of the tenant's graphs from the registry with the tenant's sources, as a dump's does, and not from the server's configured projection, which the erasure's functions are not handed. `entity_ref_count` is still folded by the worker from the deltas the composition appends. 0119 A13 drops the second purge of a tenant's suggestion lists, which waited for the queued composition. Chapter text: 03 §9.9, §9.10; 01 §5.3.

Replaced text: 03 §9.9.

### A5. Twelve tables of `private` that hold no part of a record are declared

- **Date:** 2026-12-23
- **Source:** Direct: Claude, while building 0126 §1, 2026-12-23; unconfirmed
- **Change:** extends §1
- **Summary:** `account_request`, `api_key`, `autoblock`, `email`, `ip_block`, `oauth_flow`, `preference`, `rate_event`, `session`, `tenant_invitation`, `upstream_login` and `watch` have entries with `holds = []` and why: each is written by the accounts service from a request and is in no record, so an erasure of a record has nothing of its own to take from them. One call was made, and it is the reading of `holds` that these entries rest on: `holds` names the parts of a record, so a table that keeps a person's data that was never in a record (an address, a watchlist, an account request's name and statement, the reason of a block on an address) holds none of them, though erasing that person's data is a question such a table still raises, which §1 does not ask. Four tables of `private` are left undeclared because each does keep something a record holds and nothing is known to bring it to what an erasure leaves: `login` (a login record's name), `binding` (a binding record's issuer and subject), `inbox` (the records a notification is about) and `name_tombstone` (the HMAC of a released name). Chapter text: 03 §9.9.

### A6. A binding and a link are erased through the entry points, and the append is private

- **Date:** 2026-12-23
- **Source:** Direct: Claude, while building 0126 §2, 2026-12-23; unconfirmed
- **Change:** extends §2
- **Summary:** `append_erase` is private to `triplespace-api-ingest`'s `erasure` module, and an account's binding and a link are erased through `erase_own_record` there, which appends the `erase` record, erases the record's three core parts and then brings the views to what a rebuild derives, with the purges and the VACUUM an edit's erasure queues; before, the two appended and erased and did nothing else, so the erased record's cached answers and its dead row versions stayed. Two calls were made. The entry point is the module, not one function: it has one function for each thing erased (a record, a subject, a thread, a mirror's entity, a service's own record), since their checks differ, and nothing outside the module can append. And `erase_own_record` applies no route's check, since the record is its holder's own to take: the partitions the erase route reaches, and the rule that a page's latest text is not erased, do not bind it. The row the service keeps for the record (`private.binding`, `view.account_link`) is still deleted by the caller, not by a handler the registry names. Chapter text: 03 §9.10.

### A7. The battery searches the stores, and an erasure recomputes the stored reports itself

- **Date:** 2026-12-23
- **Source:** Direct: Claude, while building 0126 §3, 2026-12-23; unconfirmed
- **Change:** extends §1, §2, §3
- **Summary:** An erasure that takes a page's rows, a thread's links or a talk page recomputes the stored reports' entries for every title and category those rows named, in its own unit of work, and no longer leaves them to the worker. This is A4's rule applied to `view.report_entry`: until the worker ran, Special:WantedPages and the wanted categories still listed a title that only the erased text named. Before, a page erased whole queued nothing for the reports at all, so its entries stayed until something else touched the same title, and a thread's erasure queued its keys. The first part of §3's battery found it: three tests plant an item, a page and a thread with a marker in every text, erase a comment, a content and a text, and the three subjects whole, and search every column of every table of `view`, `private` and `log`, read from `information_schema`, when the erasure answers and again after the worker has run; each marker is looked for before the erasure too, so a marker the search cannot see fails the test. Three calls were made. The recomputation costs a few statements for each title and category the erased page named, inside the erasure's transaction, which a page of many thousands of links makes slow; the alternative, queueing, leaves the titles listed until the worker runs. An attestation's actor key is not searched for, since the actor's own rows hold it, and the comparison with a rebuild stays the check of it. And `report_entry` and `report_state` are declared, the first with `hide = { flag = "reports" }` for the exclusion the report projection keeps for a reader with no account, which the worker applies after a restriction and not with it. Not built of §3: the fixtures of 09 §9.8 rule 4 and its request generator are not reused; nothing is planted through an upload, a link, an account's binding or a job; no hiding is tested; L1's values are not searched; and steps 1 and 4, the outputs, are not built. Chapter text: 03 §9.6, §9.9, §9.11, 21 §2.3.

Replaced text: 21 §2.3.

### A8. Three more writers are searched, the queues with the stores, and what an erasure leaves is named

- **Date:** 2026-12-23
- **Source:** Direct: Claude, while building 0126 §3, 2026-12-23; unconfirmed
- **Change:** extends §3
- **Summary:** The battery's search of the stores is one function of the server tests' shared module, and an upload, a link and a sign-in method are searched through it, in the tests of their own routes: a file uploaded twice loses its old version, then a comment, then its page; a link is moved to a new name and then unlinked; a sign-in method is removed. Four calls were made. The search reads `ops` with `view`, `private` and `log`, which is the draft of Q2, so that a queue that copies a part of a record is found with no declaration; no queue holds a text. It reads a byte column as hexadecimal digits as well as text, so that a hash is a marker whether it is kept as digits or as bytes, and a partition through its parent. And where an erasure is meant to leave something, the test names the columns that still hold it, and the search fails on any other column and on a named one that holds it no longer, so that what stays is written down and the list only shrinks. Three things are named so, and none is fixed here. Unlinking leaves the sign-in method the link was made through (0122 A5), whose row of `private.binding` keeps the profile's username and display name (07 §2.7); that is as decided. Erasing a first version's record leaves the upload's comment in the record that created the page, written by the same request, until that record's comment is erased too; whether one erasure should reach both is Q3. And an erased version's hash stays in `ops.blob_delete` until the job has destroyed the bytes, and in `ops.purge`, whose tag for the bytes is the hash and whose rows nothing removes; whether it should is Q4. Not built of §3: the fixtures of 09 §9.8 rule 4 and its request generator are not reused; nothing is planted through a job; no hiding is tested; L1's values are not searched; and steps 1 and 4, the outputs, are not built. Chapter text: 03 §9.11.

### A9. A link's row and a binding's go with their record, and three more tables of `private` are declared

- **Date:** 2026-12-24
- **Source:** Direct: Claude, while building 0126 §1 and §2, 2026-12-24; unconfirmed
- **Change:** extends §1, §2
- **Summary:** The erasure of a link's record deletes its row of `view.account_link`, and the erasure of a binding record deletes the row of `private.binding` that points at it, each in the erasure's unit of work; the callers that deleted them (`unlinkaccount`, `DELETE /account/links`, `logins migrate`) no longer do. `account_link`, `binding`, `inbox` and `name_tombstone` have entries. Five calls were made. The handler of `private.binding` is a function of `triplespace-accounts`, which owns the schema, and it is called by the entry point of `triplespace-api-ingest`, not by `triplespace-projections`, which may not depend on the accounts service; it is called for a binding record alone, because a link is erased on a connection that may not write `private`. It finds the row by the record's partition and offset, for which `private.binding` gains an index (migration 0079). `binding` says `hide = "read-time"`, read as: only the accounts service reads a row, and only for its holder, so nobody is shown the bindings of a hidden account. `inbox` holds none of a record's parts: a row is a position, a reason and a target's ID, what it says is read from `view.activity`, and the notifier already deletes the rows delivered for an erased or hidden record, though in its own unit of work and not the erasure's. `name_tombstone` holds none either, though a keyed hash is derived from a name: it is kept on purpose when the account's records are erased, and an entry that said it held a name would have to name a handler that takes it. `login` stays undeclared, and this is a gap in what can be erased and not in the declarations: a login's record holds its private name, and no route or command erases one, so the name outlives every account the login held. Chapter text: 03 §9.9, §9.10.

### A10. A login's row goes with its record, and every table of `private` is declared

- **Date:** 2026-12-24
- **Source:** Direct: Claude, while building 0089 A9, 2026-12-24; unconfirmed
- **Change:** extends §1, §2
- **Summary:** `login` has its entry, so `private-tables.toml` lists nothing as undeclared. Deleting a login (0089 A9, James's decision) erases every record under its key through `erase_own_record`, and the erasure of the record its row points at, the newest, deletes the row of `private.login`, by a handler of `triplespace-accounts` called for a login record alone, as a binding's is. Two calls were made. The row goes with the newest record and stays when an older one is erased, since it indexes the newest; a rename that erases the old record (0089 A9, not built) therefore keeps the row. And `login` says `hide = "read-time"`, read as it is for `binding`: a login is in no public record and only its holder is shown it. Chapter text: 03 §9.9, §9.10.

### A11. The update stream's tables are declared, and an erasure reaches them in its unit of work

- **Date:** 2026-12-24
- **Source:** Direct: Claude, while building 0126 §2, 2026-12-24; unconfirmed
- **Change:** extends §1, §2
- **Summary:** `rdf_delta` and `rdf_shown` hold an entity's public form as text and have entries naming a handler of `triplespace-rdf`; `rdf_node` and `rdf_overlay` hold a hash, an ID and positions, and say why. The handler is called by the entry points of `triplespace-api-ingest` after the re-derivation, for the entities it composed again, since `triplespace-projections` may not depend on `triplespace-rdf`; what it does is 0032 A23. Found while declaring: nothing in an erasure touched these tables, so an erased label stayed in the stream's stored rows for the retention window, and the battery could not see it, because its instance has no stream. A test of the battery now turns one on. Still found and not yet built, for the tables left undeclared: the rows of `link`, `cluster`, `cluster_member`, `different_from` and `retired` that an erased same-as or different-from change set wrote stay until a rebuild; and an entity that an erased statement was projected onto by an inverse rule is composed again by the worker, not in the erasure's unit of work. Chapter text: 03 §9.9, §9.10; 02 §6.3.

### A12. An erased link leaves the identity tables in the erasure's unit of work

- **Date:** 2026-12-24
- **Source:** Direct: Claude, while building 0126 §2, 2026-12-24; unconfirmed
- **Change:** extends §1, §2
- **Summary:** The re-derivation calls the identity projection for a change set whose content was erased: the rows of `link`, `different_from` and `retired` that the record wrote are deleted, the clusters around their ends are worked out again and their members resolved. It is the code the projection already ran for an erased record on a replay, so the live views now match what a rebuild derives; before, the link and the cluster it made stayed until one. The five tables have entries. Two calls were made. IDs taken from a change set count as its content, so each table says it holds content though most rows hold no text; a mirror-derived or inferred link's `source` can hold a statement's value. And the members the recomputation reaches are resolved by the projection as they are when a link is removed by an edit, which queues them for the update stream and leaves their cache tags to that path. Still not built: an entity that an erased statement was projected onto by an inverse rule is composed again by the worker, not in the erasure's unit of work. Chapter text: 03 §9.9, §9.10.

### A13. The entities an erased statement was projected onto are composed in the erasure's unit of work

- **Date:** 2026-12-24
- **Source:** Direct: Claude, while building 0126 §2, 2026-12-24; unconfirmed
- **Change:** extends §1, §2
- **Summary:** The re-derivation reads the entities an erased entity's statements are projected onto before it composes that entity again, then composes each of them, bumps its generation, queues its tag and its place in the update stream, and counts it among the entities composed again. Before, composing the source deleted its rows of `projected_statement` and only queued the targets, so a target's composed row kept the inverse statement, naming the erased entity, until a worker ran. Every target the source had is composed, not only those whose rows changed: the set is small, and it needs no second reading of what changed. `projected_statement` and `projection_rule` have entries. Chapter text: 03 §9.9, §9.10.

### A14. The battery's fixtures have a stream, a same-as and an inverse rule; an erased link's other end leaves the work queue

- **Date:** 2026-12-24
- **Source:** Direct: Claude, while building 0126 §3, 2026-12-24; unconfirmed
- **Change:** extends §2, §3
- **Summary:** The battery's tenant has its update stream on, an item minted as the same thing as an entity source's item, and an inverse rule that projects the planted item's statement onto another item, so the search of every column covers the stream's tables, the identity tables and the projected statements (A11, A12, A13). The same-as's marker is the source item's number, since those tables hold IDs; a projected statement holds only the erased item's own ID, which the erase record names too and so is no marker, and the test reads the other item's composed row for it instead. The run found one thing left: working the clusters out again queues the other end of the erased link for the update stream, and that ID stayed in `ops.projection_work.key` until a worker ran. The call made: the erasure deletes, of the stream work its own transaction queued, the rows whose ID names no entity on the tenant or shared, since such an ID shows nothing in the stream. Work for an ID that does name an entity stays queued, and that entity's ID is then in a queue until the worker runs; it is an entity the tenant still holds, so its ID is not what was erased, though that it was linked is. Not planted: a mirrored provider, whose takedown is a different entry point with its own tests. Chapter text: 03 §9.10, §9.11.

### A15. An erased entity's cluster partners are composed and withdrawn with it, and the VACUUM queue is read last

- **Date:** 2026-12-24
- **Source:** Direct: Claude, while building 0126 §2, 2026-12-24; unconfirmed
- **Change:** extends §2
- **Summary:** Two gaps a code review of the branch found are closed. The other members of an erased entity's identity cluster hold its fused body, so the re-derivation now counts each among the entities it composed again: it is bumped, tagged, queued for the update stream and withdrawn from it as the erased entity is, where before its rows of `rdf_delta` and `rdf_shown` kept the erased text. And the tables an erasure touches after the re-derivation (the update stream's, a page's own rows cleared with a subject) are queued for VACUUM: the queue is read again after each of those steps, where it was read once, before them. Chapter text: 03 §9.10; 01 §5.2; 02 §6.3.

Replaced text: 01 §5.2, the sentence on an erased entity's later composition.

### A16. Erasing the record that removed a link puts the link back

- **Date:** 2026-12-24
- **Source:** Direct: James, design discussion of 2026-12-24
- **Change:** extends §2
- **Summary:** When the content of a record that removed a same-as, an equivalent-property or a different-from is erased, the link or block an earlier record wrote stands again, in the erasure's unit of work: an erased record says nothing, a replay therefore keeps the earlier record's row, and the live views are to equal a replay (01 §5.3). Two alternatives were not taken: leaving the link removed, which needs the replay to learn what an erased record removed, and refusing such an erasure. Built with it: a link and its removal are records of one key, the higher-ranked of the two IDs, so the handler folds the records left under the erased record's key in their order and inserts what they say and the tables lack. A retired ID is the key of the redirect that retired it and of the whole state that brought it back, so the same fold retires it again where the state that brought it back is the record erased. One thing was left, and is Claude's call, unconfirmed: a link written by a conversion, whose record is under the foreign ID where its removal is under the local one, is not put back, though a rebuild derives it. Chapter text: 03 §9.10.

### A17. A takedown works an entity's inferred links out again, and deletes none by position

- **Date:** 2026-12-24
- **Source:** Direct: James, design discussion of 2026-12-24
- **Change:** amends §2
- **Summary:** The erasure of a mirror record no longer deletes inferred links by the record's position; it works out again the inferred links of every value the entity held, from who holds the value now. An inferred link's row holds the position of whichever record last changed who holds its value, so deleting by position on a takedown removed links between two other entities and left a stale link to the entity taken down; and a value the entity had made ambiguous in its namespace links the others once it is gone, which no deletion gives. The alternative, a row that holds the positions of both entities' records, is a change of the table and was not taken. Built with it: the entity's values are read from its shared identifier rows and from the links it is an end of, and it is left holding what the newest record under its key says, which is nothing after a takedown. A projection's reset of a partition still deletes the links by the partition, which is sound where it is used: a rebuild resets every partition before it replays any. Chapter text: 03 §9.10.

Replaced text: 03 §9.10, the sentence on a change set's rows of the identity tables, as it applied to inferred links.

### A18. Thirteen more tables of `view` are declared, and one is left that nothing writes

- **Date:** 2026-12-24
- **Source:** Direct: Claude, while building 0126 §1, 2026-12-24; unconfirmed
- **Change:** extends §1
- **Summary:** The tables that an account's, a group's, a membership's, a block's, an ACL's, a set's, a signing key's, a config, a keyed mapping, a mirror's put of a keyed entity, a hold and a job's records write are declared: `actor`, `group`, `membership`, `block`, `acl`, `set_member`, `signing_key`, `registry`, `keyed_surrogate`, `keyed_map`, `mirror_hold`, `job` and `job_reject`. Each holds content, and `actor` a name too. Three calls were made. No entry point erases a record that writes any of them, so each entry names the module that applies the record and says what replaying an erased one does, and that no erasure reaches it yet; the alternative, declaring that they hold nothing, would have been untrue, and building handlers for erasures no route can ask for was left to Q5. `match_key` stays in the list of undeclared tables, since nothing writes it and an entry would have to guess what its writer will hold. And a table read by the code that applies it and not through a viewer (`registry`, `mirror_hold`) says `read-time`, the nearer of the two values, with the entry saying who reads it. Chapter text: 03 §9.9.

### A19. `outputs.toml` is drafted, with a field for what is not reached

- **Date:** 2026-12-24
- **Source:** Direct: Claude, while building 0126 §1, 2026-12-24; unconfirmed
- **Change:** extends §1
- **Summary:** The registry of outputs is written as a draft that no crate embeds: sixteen entries, each saying its audience, where it is stored, what it holds and how an erasure and a hiding reach it, from a reading of the code. Four calls were made. The list is what the code has, so a search index is two entries for its two tables, an operator's query store, an export job's files, the label cache and the web tier's cache are entries the earlier lists did not name, and feeds, sitemaps and federation, which are not built, have none. `hide` takes `purge` and `expires` as `erase` does, which 03 §9.9 already says. An entry says `stored` in words, since 0118 A4 left the field a draft. And an entry may say `gap`, what does not reach the output yet: six do, and writing them as reached, or leaving the outputs out, would have hidden what the file is for; what is done about each is Q6. The file is not embedded and no check reads it, because its fields and its list are James's to confirm first (0118 A4). Chapter text: 03 §9.9.

### A20. What is done about each output that is not reached

- **Date:** 2026-12-25
- **Source:** Direct: James, design discussion of 2026-12-25
- **Change:** extends §1
- **Summary:** Each gap the draft of `outputs.toml` records is to be closed, and one entry is not an output. An erasure withdraws the dumps that could hold its record, as 0118 A13 already has it, and starts no dump: a new one is allowed at any time and not required. A confidential `read` restriction withdraws older dumps too, which changes 0118 A6, where a restriction that is no suppression leaves them; an ordinary deletion or hiding still does, being routine and reversible. The update stream after a restriction on a namespace or a graph stays as 0118 A11 has it, a new epoch of the tenant's stream: James first answered that every member be queued, asked without A11 in front of him, and confirmed A11 once shown it, for its cost on a tenant that mirrors a large provider. The query store follows from the stream and has no rule of its own. An erasure deletes its tenant's kept export files in its unit of work, and a hiding leaves them, since the submitter could read the content when the job ran and the file expires. The cache of labels fetched from other sites is taken out of the file: it holds no part of a record of this instance. Media has the long life at a proxy only where a purge address is set, and otherwise the short `s-maxage` of other answers; a browser's day is accepted. A dump's files carry a tag naming their dump, which withdrawing queues, with the long life at a proxy only where a purge address is set and a day at most in a browser. This settles Q6. None of it is built by this entry: each is folded into its own chapter (09 §9.7, 03 §9.6) and logged in its own ADR (0118 for the dumps, 0127 for the lifetimes) by the change that builds it, and an entry of `outputs.toml` keeps its `gap` until then. Chapter text: 03 §9.9.

### A21. The dumps are withdrawn, and `withdrawn` is a value of `erase` and `hide`

- **Date:** 2026-12-25
- **Source:** Direct: Claude, while building the dump withdrawal of 0118 A13 and A24, 2026-12-25; unconfirmed
- **Change:** extends §1
- **Summary:** The first of A20's decisions is built: an erasure, a mirror's takedown and a new confidential restriction withdraw the dumps that could hold what they reach (0118 A24, A25). One call was made here. The dumps' entry of `outputs.toml` could not say how it is reached with the three values §1 gives: a dump is not rewritten from the log, not dropped through the purge queue, and not left to a ceiling. `erase` and `hide` therefore take a fourth, `withdrawn`: refused from the moment the record that reaches the output is applied, and deleted later. Calling it `purge` was the other choice and would have the word mean two mechanisms. The entry keeps a `gap` for the lifetime its files are sent with, which is A20's last decision and not built. Chapter text: 03 §9.9.

### A22. An erased entity's partners are those of its cluster before the erasure, and a takedown's are brought along

- **Date:** 2026-12-25
- **Source:** Direct: Claude, while fixing what a review of the branch found, 2026-12-25; unconfirmed
- **Change:** extends §2
- **Summary:** The partners of A15 are read before the erasure changes the cluster, and a mirror's takedown treats what it composed again as it treats the entity. A15 read the cluster after the identity tables were worked out again, so an erasure that took the link itself, which an erasure of a subject always does where the subject's own record made it, found no partner: the entities that had shown the erased content were composed by the recomputation and neither bumped, tagged nor withdrawn from the update stream, and kept the text in `rdf_delta` and in caches. The re-derivation now remembers each entity's partners before each erased link goes and counts them with the ones that are left. A former partner that names no entity is left out, as A14 takes its ID off the stream's queue: it has no rows to compose, and its ID is what the erased link said, which the erasure battery found in the work queue and the purge queue when it was not. A takedown had the same gap twice over: of what the shared re-derivation composed again (a partner of the shared view, a target of a rule) only the entity itself was composed on the tenants that overlay it, tagged for every tenant and withdrawn from the streams; and a tenant's own entity that the tenant had linked to the mirror's was not reached at all. Each shared entity is now handled as the entity is, and each tenant's partners of it, read before and after, are composed, bumped, tagged and queued on that tenant and named in the result (`Rederived::partners`) for the route to withdraw from that tenant's stream. A review of the branch found both. Chapter text: 03 §9.10.

### A23. What an erasure composes again brings its cluster, and is composed after the last source

- **Date:** 2026-12-25
- **Source:** Direct: Claude, while fixing what a review of the branch found, 2026-12-25; unconfirmed
- **Change:** extends §2
- **Summary:** An entity that an erasure composes again because a statement of the erased entity was projected onto it (A13), or because it was the erased entity's partner until the erasure (A22), brings the other members of its own cluster: each is bumped, tagged and withdrawn from the update stream with it. A15 did this for the erased entity's partners alone. A member of a cluster holds the cluster's fused body, and a statement projected onto one member is in it, so the partner of a rule's target went on being served from the caches, and kept its rows of the update stream, with the erased statement in them; the review of 2026-12-25 found it. A second fault of the same function was found with it and is closed here: a rule's target that an earlier entity of the same erasure had already composed was passed over, so where one erasure took two sources of a target, or a source and then an entity it projects onto, the target's row was written while the later source's rows were still there and kept its statement. A target is now composed for each erased entity whose statements reached it. Chapter text: 03 §9.10.

### A24. The as-built text of the registry no longer says the outputs' file is not written

- **Date:** 2026-12-25
- **Source:** Direct: Claude, while fixing what a review of the branch found, 2026-12-25; unconfirmed
- **Change:** corrects §1
- **Summary:** The as-built paragraph of 03 §9.9 says what is not built as it stands since A19: nothing reads `outputs.toml`, and the handlers' names are not compared with a dispatch. It had gone on listing the file itself, and the `purge` and `expires` values, as not built, two paragraphs above the description of the draft that holds them. No decision changes.

Replaced text: 03 §9.9, the last sentence of the first as-built paragraph.

### A25. An erasure takes the kept export files by moving an export epoch; the last of A20 is built

- **Date:** 2026-12-26
- **Source:** Direct: Claude, while building what A20 decided for export files, media and dump files, 2026-12-26; unconfirmed
- **Change:** extends §1
- **Summary:** An erasure takes its tenant's kept export files with it, by moving an epoch in its unit of work that a file is served under, and a hiding leaves them, as A20 decided. Five calls were made. (1) A20 has the erasure delete the files in its unit of work. The files are in the blob store, which no database transaction reaches, so a deletion there could neither roll back with the erasure nor be known to have happened when it commits. What the unit of work does is move the tenant's export epoch (`ops.export_epoch`); an export job reads the epoch before anything it writes from and keeps it in its finish record; and `GET /export/{id}` refuses a file whose job read another. From the erasure's commit no file from before it is served, which is what deleting them was for, and it also covers a job that was reading while the erasure ran, which a deletion at the erasure would have missed. The bytes are removed by the blob worker within seconds of an epoch moving, by each export job, and by a fetch. Queuing the keys in `ops.blob_delete` was the other choice: that queue is of hashes with no reference, and it would not have covered the job still reading. (2) An erasure of anything takes every kept file of its tenant, whether or not the file held what was erased, since which records a file holds is not kept. A submitter asks again. (3) A takedown in a mirror's partition moves an epoch that every tenant's is read with, so it takes every tenant's kept files. (4) A file of a job that finished before this was built has no epoch and is read as 0, so it is served until its tenant's first erasure. (5) `ops.export_epoch` is carried by a backup, as the other epochs are. With this, with the lifetimes of 0127 A10 and with the dump tag of 0118 A28, everything A20 decided is built but the update stream's new epoch, which 0118 A11 holds; the `gap` of the entries for the dumps, the export files and the proxy is gone from `outputs.toml`, the export files' `erase` is `withdrawn`, and two entries keep a `gap`. Chapter text: 03 §9.9, 16 §2.2, 21 §4.2.

### A26. No output has a gap left

- **Date:** 2026-12-26
- **Source:** Direct: Claude, while building 0118 A11, 2026-12-26; unconfirmed
- **Change:** extends §1
- **Summary:** With the update stream's new epoch built (0118 A11, A29), nothing A20 decided is unbuilt, and no entry of `outputs.toml` says `gap`. The stream's entry loses its `gap`. So does the query store's, on one call: its `gap` described that an operator's store holds only what the stream sends it, which A20 decided is no rule of its own, so the sentence is part of the entry's `why` and no longer a gap. The file is still a draft that no crate embeds (A19). Chapter text: 03 §9.9.

### A27. `triplespace-db` embeds and checks the outputs' file, which has no `gap` field

- **Date:** 2026-12-26
- **Source:** Direct: Claude, while building §1's check of the outputs, 2026-12-26; unconfirmed
- **Change:** extends §1
- **Summary:** `outputs.toml` is embedded by `triplespace-db` and read by `stores::outputs`, which refuses an entry that breaks §1, so the file is no longer a draft that nothing reads (A19). Four calls were made. (1) The fields and values are kept as A19 drafted them and A21 extended them: `audience`, `stored`, `holds`, `erase`, `hide`, `why`, with `purge`, `expires` and `withdrawn` beside a table's values. They are still to be confirmed under 0118 A4; embedding them makes a later change to a field a change to the parser too. (2) The field `gap` is removed and the parser refuses it. It marked an output that was not reached yet, and none is left (A26); keeping it would let an output be added without saying how it is reached, which is what §1 forbids for a table. (3) The check also refuses an erasure that is a flag or a read-time filter, since erased content must go, a hiding that is a re-derivation, and an empty handler, ceiling, place or `why`; `why` is required of every output, where a table says it only when it holds nothing. (4) Nothing holds the list against the running system: a table can be compared with the schema and an output cannot, so an output that nobody lists is for the battery of §3 to find. The handlers an entry names are not compared with a dispatch, as for the tables. Chapter text: 03 §9.9.

### A28. The handlers an entry names are held against a list of handlers

- **Date:** 2026-12-26
- **Source:** Direct: Claude, while building §1's check of the handlers' names, 2026-12-26; unconfirmed
- **Change:** extends §1
- **Summary:** A handler that a registry entry names and that does not exist is a check failure, as §1 has it, and so is a handler that no entry names. Three calls were made. (1) §1 compares the names with the dispatch of §2, which is not built: the erasure calls its handlers by name. The check is built against a list of the handlers in `triplespace-projections`' `erasure` module, with each one's crate and whether it re-derives, flags or both, which the dispatch can be built from when it is. Building the dispatch first was the other choice; it rewrites the order in which an erasure's steps run and is a change of its own. (2) A name is tied to code by its module, as 03 §9.9 has a handler's name be the module that does the work: the fifteen of `triplespace-projections` are imported by the list, which does not compile without them, and the three of the crates above it (`bindings`, `logins`, `updates`) are imported by a test of `triplespace-server`, since `triplespace-projections` cannot name a crate that depends on it. A module that exists and no longer does the work is not found by this. (3) The check covers `outputs.toml` with the two tables' files, and reads the embedded files with no database, where §1 speaks of a check run against a migrated one: nothing in it needs the schema. Chapter text: 03 §9.9.
