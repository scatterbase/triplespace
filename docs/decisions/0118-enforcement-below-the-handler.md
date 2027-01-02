# 0118. Enforcement below the handler

- **Status:** Proposed
- **Date:** 2026-12-08
- **Updated:** 2027-01-01 (A38)
- **Author:** James Hare / Claude Fable
- **Uses:** [0016](0016-permissions-and-access-control.md), [0023](0023-moderation.md), [0104](0104-batches-and-the-job-runner.md)

## Context

[0056](0056-security-model.md) says what a principal may read and write: nothing leaves the instance that the principal receiving it may not read, a target under a confidential restriction is absent, and the write path is authentication, grants, rate limit, ACLs, filters, append. It does not say where in the code each of those is decided. As built, each is decided by the handler that serves the route.

James's testing of the ACLs found things getting through, and on 2026-12-08 the code was read crate by crate for how it reads and modifies state and where each check sits. Nothing was run; the findings are from reading. What the reading found:

- **The request edge decides little.** The tenant and the caller are resolved once for every request. The `read` permission, the test of a private tenant's ACL, the method and the token of a write are each handler's. The private-tenant test had two callers in the workspace. The REST crate repeated its opening steps in 13 handlers, and those steps test the `read` permission, which an outsider of a private tenant still holds, since a private tenant is an ACL and not a missing permission ([09](../architecture/09-security-and-moderation.md) §4.7).
- **Two read models, which disagree.** A read of one target builds the enclosure chain and calls `read_decision`. A list filters by the per-tenant hidden set of 0056 A19. For a principal without `read`, for a moderation restriction on an enclosing target, for the pages of a user whose name is hidden, for the subpages of a talk page a `talk` restriction takes, and in where set membership is read from, the two gave different answers.
- **The query layer is open.** The two API crates held about 140 SQL statements on `view`, each filtered by hand, through a database client every handler can reach. Most content readers in `triplespace-projections` took no principal. The activity feed was the one list whose filter is inside the function that runs the query, and it was the one list the reading found sound on every dimension.
- **The append takes no principal.** Every server write reaches the log through one function of `triplespace-api-ingest`'s store, which receives a partition and a draft. Authorization was written per handler, eight times for the sequence "read, then check the action", each with its own mapping of absence to an error, and run on a pooled connection before the write's transaction opened. The thread writer, the rollback writer and the entity commit took no principal at all. [03](../architecture/03-storage-caches-and-search.md) §6.2 already places the ACL check inside the appending transaction; the code did not.
- **Jobs widen.** A queued job kept its actor's key; the runner evaluated that account's rights with no credential, so a job submitted through a narrowed key ran with the account's full rights, and the inverses a revert or a nuke writes were checked for reading only.
- **Stored public forms do not all follow.** Reports and site statistics were computed for an anonymous viewer that kept namespaces, page IDs and entity IDs and dropped the tenant, the graphs and entity types. The update stream re-rendered an entity when its own ACL changed and not when its namespace, graph, tenant or a set did.
- **The database is no second line.** Every service role reads and writes all of `log`, `view` and `ops`. 0056 Q2 had left row-level security open.

The reading listed some thirty-six places where a restricted target could be read, confirmed or written. Most are one missing call. They share a cause: the function that hands out the data, or accepts the write, does not ask who is asking, so a route is correct only if its author remembered.

### Direction

James's direction, asking for the reading, 2026-12-08:

- **"One thing I've observed in testing the ACLs is that there are various gaps in which things get through. Go through each crate, figure out how they read state and modify state, and see if there are any duplicative access patterns or ACL checks that could be enforced lower in the stack. The idea is that access control and enforcement should be as centralized as possible so that it's harder for something to leak by accident."**

His choices among the options the reading put to him, the same day:

- **Which of the two read models defines "may read": "Chain defines."** The hidden set becomes the chain's index, behind one type, with a test that the two agree.
- **How far to close the query layer: "Move and lint."** Reads on a principal's behalf move into functions that require the viewer, handlers lose the raw client, and CI fails on SQL naming `view` or `log` in the API crates.
- **Whether to order ACL writes against content writes: "In-transaction only."** One authorize step inside the unit of work and no new lock; a write that began before a protect committed may still land, as on MediaWiki.
- **A database backstop: "Settle Q2 with RLS."** Row-level security on `view`, keyed on a session variable carrying the principal's groups.

His answers to the calls the draft made, reviewing it the same day:

- **"Confirmed"**, to each of four: the names (`ts_reader`, `TRIPLESPACE_READER_DATABASE_URL`, `view.read_restriction`, `Viewer`, `authorize`, `cargo xtask sql`); what the database's policy covers and what it leaves to the viewer alone (§7, Q1, Q2); that a route whose registry entry says nothing is absent to an outsider of a private tenant (§2); and that each of the disagreements between the two read models is settled by the text [09](../architecture/09-security-and-moderation.md) §4 to §6 already had, with no new rule (§3).
- **"Verify, then confirm"**, to the one sentence of §5 that rested on a part of the reading not checked twice: that the ACL projection runs inside the transaction that writes an ACL. It does. The projection's step is the registry step, which every backend applies inside the appending transaction, and the ACL writer appends through the call that applies those projections on the unit of work's own connection (`AclProjection` in `triplespace-projections`, `acl::write` in `triplespace-api-ingest`, `Pipeline::apply_inline` in `scatter-projection`).

His question once the point fixes were made, 2026-12-08, and his answer to the four rules it was answered with:

- **"In the future there will be future expansions. How do we future-proof this system so that future expansions inherit secure access controls?"**
- **"Confirmed"**, to each of four: that a `view` table with no policy must fail a check unless a registry entry says it is public and why; that a target or record kind no rule names is refused or absent; that every output declares its audience, the public form or per-viewer; and that a generated test plants a marked secret and requests every registered route and module as an outsider. Then: **"Add 'what an expansion inherits' section and commit once finished."** They are §12. The registries' names and the details of the marker's fixtures are the draft's, and not yet confirmed.

His answers once the marker test was built and its findings fixed, 2026-12-08:

- **"Confirmed"**, to the three calls of that work: that an event about a hidden account stays listed and loses its comment (0023 A26); that an edit by the ID of a page its caller may not read answers `nosuchpageid` (0023 A25); and how the marker test is built (A3).
- **"Confirm all five"**, to what was still open, each put to him with the call made, the alternative and a recommendation: 0030 A14, 0023 A24 and A1 as they stand; the names of the two registry files of §12, their fields left as drafts until the files are written; and the first half of Q11 as it proposed, the second left open until the queue of §8 exists.

His answer to the five decisions the remaining findings waited on, each put to him with its options and a recommendation, 2026-12-08:

- **"accept all recommendations"**: a job's row has a public form, with its parameters and errors for its actor and `ts-viewrejects` (A5, settling Q9); a suppression withdraws the dumps written before it and an ordinary restriction does not (A6, settling Q5); a cluster's public form leaves out a restricted member (A7, settling Q8); a new entity needs `createpage` as well as `edit` (0016 A54, settling Q7); and adding a member to a set needs `protect` on the member (0016 A55).

The reading itself, with each finding and where it stands, is [`../audits/access-control-2026-12-08.md`](../audits/access-control-2026-12-08.md).

## Decision

### 1. A check a caller can forget is not a check (extends 0056 §1)

*Current text: [09](../architecture/09-security-and-moderation.md) §1.2, §9.*

### 2. The request edge

*Current text: [09](../architecture/09-security-and-moderation.md) §9.1.*

### 3. One viewer: the chain defines, the hidden set indexes (extends 0056 §2)

*Current text: [09](../architecture/09-security-and-moderation.md) §5.1, §9.2.*

### 4. The query layer is closed (extends 0005 §3)

*Current text: [09](../architecture/09-security-and-moderation.md) §9.3; [22](../architecture/22-crates-and-stack.md) §1.2.*

### 5. Authorization in the appending transaction (extends 0056 §9; extends 0083 §1)

*Current text: [03](../architecture/03-storage-caches-and-search.md) §6.2; [09](../architecture/09-security-and-moderation.md) §5.5, §9.4.*

### 6. A job's authority (extends 0024 §6)

*Current text: [07](../architecture/07-actors-and-accounts.md) §4.6; [09](../architecture/09-security-and-moderation.md) §9.5.*

### 7. The database's second line (settles 0056 Q2; extends 0013 §4)

*Current text: [03](../architecture/03-storage-caches-and-search.md) §1.2; [09](../architecture/09-security-and-moderation.md) §9.6.*

### 8. Stored public forms follow a restriction (extends 0056 §7)

*Current text: [03](../architecture/03-storage-caches-and-search.md) §9.6; [09](../architecture/09-security-and-moderation.md) §9.7.*

### 9. The enforcement tests (extends 0056 §15)

*Current text: [09](../architecture/09-security-and-moderation.md) §5.8.*

### 10. Storage (extends 0056 §14)

*Current text: [03](../architecture/03-storage-caches-and-search.md) §4.14.*

### 11. Crates (extends 0005 §2)

*Current text: [22](../architecture/22-crates-and-stack.md) §2.1.*

### 12. What an expansion inherits

*Current text: [09](../architecture/09-security-and-moderation.md) §9.8.*

## Alternatives considered

- **Fix each gap where it is.** Each is a few lines, and the attack battery (0056 A25, A33) would grow a case for each. It leaves the cause: the next route is again correct only if its author remembers, and the battery tests the routes someone thought to add. Rejected as the whole answer; the gaps are still fixed, and §9 keeps the battery.
- **The hidden set as the definition.** One model instead of two forms of one. It would have to carry moderation and the `read` permission, which it does not, and a point read would enumerate every subpage and thread of the tenant's restricted pages to answer about one target. The chain is also how [09](../architecture/09-security-and-moderation.md) §4.4 states the rule.
- **Shared predicates, SQL left in the handlers.** A smaller change that removes the copies and their differences. A handler can still omit the predicate, which is the fault being removed.
- **A capability in the types rather than a refusal at the append.** The unit of work could be opened only with a value that `authorize` returns, so that an unauthorized write does not compile. It fits a write of one record; a job, a move and a deletion that takes a talk page with it write several keys in one unit of work, and the admission has to be per key. The append's refusal covers those, and a type can be added over it where it fits.
- **A lock between ACL writes and content writes.** A per-tenant advisory lock, shared by content writes and exclusive to ACL writes, so that no write commits after a restriction it did not see. Every interactive write would take one more lock and an ACL write would wait behind the writes in flight. James chose the in-transaction check alone; the lock is Q4.
- **A read-only role with no policy.** It would keep a read handler from writing and filter nothing by principal.
- **The database as the first line.** Policies on every table and no evaluator in the server. Enclosure by title and by a thread's home, the predicate axis, redaction of parts and the difference between absent and removed do not fit a row predicate, and MediaWiki's answers for a deleted page are the server's to give.

## Consequences

- **The reading's gaps close by construction where they were a missing call.** A list or lookup cannot be run without the viewer; a write cannot be appended without an admission; a job cannot write wider than its submitter. The gaps that were a wrong rule rather than a missing call (which permission a new entity needs, Q7; a cluster that spans a restricted member, Q8) do not.
- **It is a large change to the API crates.** About 140 statements move into the crates that own the tables, the request context loses its raw client, and every write handler's own "read, then check" goes. It lands crate by crate behind the lint's allowlist, which only shrinks (§4).
- **Two evaluations of the containment axis.** The server's and the database's must agree, and a difference shows as rows missing for someone who should see them. §9 tests each line alone for that reason.
- **Another role, pool and URL for a deployment to set.** A deployment that sets none keeps working and has no second line, which the server says when it starts and `instance check` reports (§7).
- **The policy's cost is not measured.** Every row a reader connection returns from a table with a policy is tested against `view.read_restriction`. On a tenant with no confidential restriction the table has no row for it; what that costs on a long list is Q3, and it is measured before the reader role becomes what a deployment is told to use.
- **System work becomes the place to look.** Every read or write that applies no rule names itself and gives a reason. Reviewing what bypasses the rules is reading that list.
- **An expansion is reviewed by what it registers.** A table, a kind and an output added later each fail a check until someone says what they are, and the marker test probes a route from the day it is registered (§12). The cost is two more registry files to keep, and a build that fails on a new `view` table until its entry is written.
- **0056 Q2 is settled** and its "duplication for the containment axis alone" is accepted: the policy names a row's own enclosures and probes one table; it holds no other rule.

## Open questions

- **Q1. Enclosures no row names, at the database.** A subpage is enclosed by title, a hidden user's pages by the actor, a talk page by its subject's `talk`. The policy of §7 covers none of them; the viewer alone does. Whether the pages projection should store a reference to the restricted root that encloses a page, so that the policy can cover them, and what keeps that reference current across moves. Kept open on 2026-12-09 until the one viewer of §3 is built: if it keeps a stored index of enclosures the policy can read it, and if it does not, a reference kept for the policy alone would be a second mechanism.
- **Q2. The `log` schema.** *Settled by A15.*
- **Q3. The policy's cost.** Unmeasured. What it costs on recent changes, a large category and a search over a tenant with none, a few and thousands of confidential restrictions, recorded in `docs/testing/performance.md`; and what is done if a list regresses. Kept open on 2026-12-09: it is a measurement, and waits for the policy of §7.
- **Q4. A lock between ACL writes and content writes.** *Settled by A12.*
- **Q5. Dumps already written.** *Settled by A6.*
- **Q6. How the principal is set on a connection.** *Settled by A16.*
- **Q7. The permission a new entity needs.** *Settled by [0016](0016-permissions-and-access-control.md) A54.*
- **Q8. A cluster that spans a restricted member.** *Settled by A7.*
- **Q9. Who may list jobs.** *Settled by A5.*
- **Q10. A restriction that expires.** *Settled by A14.*
- **Q11. An output nobody registered.** How one is caught is settled by A4: its system entry point's reason names an entry of `outputs.toml` or a projection, and a check fails on one that names neither. Still open: whether a per-viewer output that is stored (an inbox, a response cache) needs a check of its own. Left until the queue of §8 exists, which is where such an output is written.
- **Q12. Dumps written before an erasure.** *Settled by A13.*
- **Q13. A `read` ACL on a statement or a property, which no emitter reads.** `triplespace acl set` writes a `read` restriction on a `statement` or a `property` target and `view.acl` holds it, while nothing that gives a statement reads it: `wbgetentities`, the entity routes, `Special:EntityData`, RDF, the item's page and a revision's content give the statement to every reader, the restriction in force (the attack battery's `statements` section lists each as owed). The `/acl` route refuses both kinds as not served yet. Until the emitters read these ACLs, should the command refuse them as the route does, so that no operator takes a statement for hidden when it is not? Refusing costs the work on the emitters its way of writing one in a test; leaving it costs a restriction that is recorded, logged and without effect.
- **Q14. The talk page of a confidential page's subpage.** A restriction with `talk` takes the page's talk page, and the page encloses its subpages, but nothing takes a subpage's talk page: `Project talk:Foo/bar` stays open while `Project:Foo` and `Project:Foo/bar` are the group's, since a talk namespace has no subpages for the talk page of `Foo` to enclose it by (only `Query talk` has them), and the subpage is under the restriction by enclosure, which carries no `talk`. Both forms of §3 agree on it. Whether `talk` should reach the talk pages of the subpages too is not decided; it would be the rule a deletion with `talk` then has to follow or leave.
- **Q15. A list of entities and a cluster the shared view decides.** An entity's chain names every graph whose record is in its view, the other members' of its cluster among them (§3). A list is filtered by the entity's own records. The two differ in one case: a mirrored member in a graph the tenant restricts stays in a cluster the shared view decides (A10), so the other members are refused at their own address and still named in a list. No route writes a `read` restriction on a graph, and `triplespace acl set` can. The choices: the list reads the cluster too, which is a join on every filtered entity list while any graph is restricted; or such a member leaves the tenant's view of the shared cluster, as it does a cluster the tenant decides.

## References

- [09](../architecture/09-security-and-moderation.md) §1.2, §4.4, §4.7, §5: the rules this ADR places.
- [03](../architecture/03-storage-caches-and-search.md) §1.2, §4.14, §6.2: the roles, the hidden set and the write path as they stood.
- [`../audits/access-control-2026-12-08.md`](../audits/access-control-2026-12-08.md): the reading of 2026-12-08, finding by finding.
- `tools/acl_check.py`: the attack battery of 0056 A25 and A33.
- PostgreSQL documentation, *Row Security Policies*: https://www.postgresql.org/docs/current/ddl-rowsecurity.html

## Amendment log

### A1. Until the edge is built, four routes refuse an outsider with 403

- **Date:** 2026-12-08
- **Source:** Direct: James, confirmed 2026-12-08; Claude's call while building the point fixes of the access-control audit
- **Change:** extends §2
- **Summary:** Ahead of §2's edge, `/jobs`, `/jobs/{id}`, `/entity-sources`, `/provider/{code}/mirror` and the `/updates` routes refuse an outsider of a private tenant with `403 permissiondenied`, through one helper beside the REST crate's shared opening steps. The audit of 2026-12-08 (R4) found them answering anyone who holds `read`, which an outsider does; a test reproduced it. The calls made: `403`, as `/reports` already answers an outsider, where §2 has the edge answer as a route the tenant does not have; and that `/settings` is left serving, since the site reads it to draw the login page. Chapter text: 09 §9.1.

Replaced text: none.

### A2. What an expansion inherits

- **Date:** 2026-12-08
- **Source:** Direct: James, design discussion of 2026-12-08
- **Change:** extends §3, §7, §8, §9
- **Summary:** An expansion must do something to open access and nothing to keep it closed, and four rules hold that where the layers of §2 to §8 do not: a `view` table fails a check unless it has a policy or a registry entry that says it is public and why (§7 left a table with no policy readable); a branch on the kind of a target or record names every kind and has no catch-all arm, and an unknown kind arriving as data is refused (the hidden set of §3 passed over five kinds with one such arm, so a sixth would have joined them unseen); every output declares its audience, public or per-viewer, in a registry that §8's queue and its test read; and the battery of §9 plants a marker in its confidential fixtures and fails on it anywhere, so that it names no field and no route. James asked how later expansions inherit the access controls and confirmed the four. The text is the new §12, in 09 §9.8. The registries' names (`view-tables.toml`, `outputs.toml`) and the fixtures' details are the draft's, and how an unregistered output is caught is Q11.

Replaced text: none.

### A3. The marker test as built

- **Date:** 2026-12-08
- **Source:** Direct: James, confirmed 2026-12-08; Claude's call while building the marker test
- **Change:** amends §12
- **Summary:** The marker test of §12 rule 4 is built (`crates/triplespace-server/tests/moderation/marker.rs`), and the rule's text now says how. The calls made: a token for each text of a fixture where the rule had one marker, since a token a request carries cannot be looked for in its answer and a title sent is echoed back; the operations read from the router's own table and from `action=paraminfo` where the rule named the two registry files, whose Built columns are derived from those tables; an insider sent every read as a control, with every read that is not live listed as quiet or unfilled and a read that is neither failing the test, which is how a route that cannot be filled fails where filling its path is not enough; writes sent by the outsiders with their own tokens; a second pass on the tenant made private; and lists of known leaks and known server errors, checked both ways. Not built: reading the stored outputs of rule 3, which have no registry yet. The rule now also says what the test does not see: an answer that differs for a hidden target without carrying its text. Its first runs found a handler that panics, a title given for a page ID, a block's reason shown under a hidden account, and a server error, all four since fixed; the audit of 2026-12-08 records them in its §10. Chapter text: 09 §9.8.

Replaced text: 09 §9.8.

### A4. An unregistered output is caught at its system entry point; the two registry files are named

- **Date:** 2026-12-08
- **Source:** Direct: James, design discussion of 2026-12-08
- **Change:** amends §12
- **Summary:** An output nobody registered is caught where it reads: an output reads with no principal, so it reads through a system entry point (§1), and the reason that entry point gives must name an entry of `outputs.toml` or a projection; the check of §4 lists every entry point that names neither, and fails on one. This is the check Q11 proposed, and it settles the first half of the question. The second half stays open, by the same decision: whether a per-viewer output that is stored needs a check of its own waits for the queue of §8, where such an output is written. The same discussion confirmed the names of the two registry files of §12, `view-tables.toml` and `outputs.toml`; their fields (`read = "policy" | "public"` with a reason, `audience = "public" | "viewer"` with where it is stored) stay drafts until the files are written, with the policy of §7 and the queue of §8, which are what read them. Nothing is built by this entry: the check is written with §4's. Chapter text: 09 §9.8.

Replaced text: 09 §9.8.

### A5. A job's row has a public form

- **Date:** 2026-12-08
- **Source:** Direct: James, design discussion of 2026-12-08
- **Change:** extends §6
- **Summary:** Anyone with `read` sees a job's kind, status, times, counts and actor; its parameters and errors go, with its rejects file, to the job's own actor and to holders of `ts-viewrejects` alone. This settles Q9, which the audit of 2026-12-08 raised as R3: `GET /jobs` and `GET /jobs/{id}` gave the whole row to anyone with `read`. The parameters and errors are the part that can name a confidential target; the rest is what a public list of jobs is for, and `Special:Jobs` keeps it. The other choice was to make the whole row the submitter's and `ts-viewrejects` holders', as the question proposed, which leaves most readers a job list of their own jobs only. The actor's name is hidden as anywhere else. Not built. Chapter text: 09 §9.5, §5.4.

Replaced text: none.

### A6. A suppression withdraws the dumps written before it

- **Date:** 2026-12-08
- **Source:** Direct: James, design discussion of 2026-12-08
- **Change:** extends §8
- **Summary:** A suppression deletes the dumps written before it that could hold its target; a `read` restriction that is not a suppression leaves them to age out under `dumps.keep`. This settles Q5, which the audit raised as R6. A dump is what was public on its date, and an ordinary restriction does not unpublish it; withdrawing on every restriction would have one protected page delete every kept dump of a large wiki. Suppression is the case where what was published must stop being served. Rewriting a dump was rejected: it is costly and changes a file published as immutable. No choice recalls a copy already downloaded. Whether an erasure withdraws dumps too was not decided and is Q12. Not built. Chapter text: 09 §9.7.

Replaced text: none.

### A7. A cluster's public form leaves out a restricted member

- **Date:** 2026-12-08
- **Source:** Direct: James, design discussion of 2026-12-08
- **Change:** extends §8
- **Summary:** A cluster is composed over the members anyone may read: a member under a `read` restriction gives nothing to another member's body and is not the canonical ID, and its group still reads it as itself. This settles Q8, which the audit raised as R13 and R21: composition fused every member with no regard to ACLs. It is the include rule of 0056 §6 applied to composition, and what 0116 §2 has for a hidden entity's projections. The other choices were to restrict the whole cluster when one member is restricted, which hides the fused entity from everyone outside the group, and to compose per viewer, which stores a form per visibility. The costs taken: composition reads ACLs, a restriction on a member queues a recompose, and a cluster's canonical ID changes while its canonical member is restricted. Not built. Chapter text: 09 §9.7.

Replaced text: none.

### A8. Which dumps a suppression withdraws, and how

- **Date:** 2026-12-08
- **Source:** Direct: Claude, while building the dump withdrawal of A6, 2026-12-08; confirmed by James, 2026-12-09
- **Change:** amends §8
- **Summary:** A suppression withdraws a dump by refusing to serve it at once, and its files are deleted when the next dump is written. A6 said a suppression deletes the dumps that could hold its target and left both halves open. Which dumps: for a suppressed revision or log event, those taken from the second the record was written to the second it was suppressed, since an older dump never held it; for any other target (a hidden username, a page, an entity), every dump taken before the suppression. How: the dump routes read the suppression log, so a withdrawn dump is unlisted, passed over by `latest` and 404 on every server from the transaction that applies the suppression, with no server needing to reach the directory; `triplespace dump` deletes the files before it prunes to `dumps.keep`. Deleting at the moment of suppression was the other choice: the write path would then need the dumps directory, which only the dump writer and the serving process are given, and a server that failed to delete would go on serving. A suppression lifted later brings no dump back, because its files may already be gone and a dump served on some days and not others is worse than one withdrawn. A dump is named to the second, so a dump taken in the same second as the record or the suppression counts as reached. Chapter text: 09 §9.7.

Replaced text: 09 §9.7.

### A9. A row in its public form says what it leaves out

- **Date:** 2026-12-08
- **Source:** Direct: Claude, while building the job row of A5, 2026-12-08; confirmed by James, 2026-12-09
- **Change:** extends §6
- **Summary:** A job's row given in its public form carries `withheld`, listing the fields left out (`params`, `error`, `rejects`); `params` and `error` are null and `rejects` is absent. A5 said who reads which part and not how the row shows it. Without the marker a client cannot tell a job with no rejects from one whose rejects it may not see, and `Special:Jobs` would show "no errors" for a failed job. `rejects` is left out and not nulled because the client's type for it is a list. The OpenAPI contract has the field. A job that waits or runs keeps the narrower rule of 0104 A20, its parameters for its submitter alone: A5 names `ts-viewrejects` holders for a job's row and did not say it widened that, and a first build that widened it failed the test that holds 0104 A20. Chapter text: 09 §9.5.

Replaced text: none.

### A10. A restricted member leaves its cluster

- **Date:** 2026-12-08
- **Source:** Direct: Claude, while building the cluster rule of A7, 2026-12-08; confirmed by James, 2026-12-09, but for a restriction that lapses by its expiry, which A14 changes
- **Change:** extends §8
- **Summary:** A member some readers may not read leaves its cluster while the restriction holds, by the mechanism a deleted member already leaves by (0023 §4; 04 §4.4). A7 said the cluster is composed over the members anyone may read and that the restricted member's group reads it "as itself"; this entry takes that to mean alone, without the other members' statements and terms. The other reading keeps the restricted member's own row fused with the public members, which needs membership that differs by direction, and nothing stores that. Four things follow from the mechanism and are calls of this entry. The tenant's own restriction moves nothing. A restriction on a namespace or on the `local` graph counts as one on the entity does, and writing or retiring one recomputes every linked entity's cluster. A restriction that lapses by expiry puts the member back at the next recompute of its cluster and not at the moment it lapses, since nothing runs then. A cluster only the shared view decides is not changed by a tenant's restriction on one of its mirrored members; no local entity is in such a cluster. Building it showed a fault in resolution that a deleted member already met: a source's entity that a local link names took its entity type from its ID (`lb:Q1` as `lb`) when resolved outside a cluster, and so dropped out of search; the graph that holds an entity now gives its type. Chapter text: 09 §9.7; 04 §4.4.

Replaced text: none.

### A11. A namespace's or a graph's restriction begins a new epoch of the update stream

- **Date:** 2026-12-09
- **Source:** Direct: James, design discussion of 2026-12-09
- **Change:** amends §8
- **Summary:** A `read` restriction written, changed or retired on a namespace or a graph queues a fill of the tenant's update stream, which begins a new epoch, and queues no entity for the stream. §8 had one queueing by enclosure that reached every consumer alike, and for the stream that is a work row and an overlay for every entity under the namespace or graph: millions on a tenant that mirrors a large provider. The purge already takes these targets coarsely, by the tenant's visibility epoch and no entity's generation, and the stream already has the mechanism: one work row that empties what the stream stored for the tenant, records what each of the tenant's own entities shows now and begins an epoch, as the end of a bulk load does (0032 A18). The cost taken is that every consumer of the tenant's stream is answered `410 Gone` and reloads from the next dump. The other choices were to queue each entity, and to refuse such a restriction while the stream is on, which leaves an administrator unable to restrict. An entity's own restriction and a set's stay queued by entity. This was the rest of the audit's R5. Not built. Chapter text: 09 §9.7; 02 §6.4.

Replaced text: 09 §9.7.

### A12. No lock orders ACL writes against content writes

- **Date:** 2026-12-09
- **Source:** Direct: James, design discussion of 2026-12-09
- **Change:** extends §5
- **Summary:** No lock is added between ACL writes and content writes; this settles Q4. A write that began before a restriction committed may land after it, and what it appends is read under the restriction from then on, as everything on the target is, so nothing is shown that the restriction hides: the only effect is one write by an actor who lost the right a moment before, as on MediaWiki. The lock considered, per tenant, shared by content writes and exclusive to ACL writes, would be taken by every write, and would have an ACL write, a suppression among them, wait for every write transaction open on the tenant. Chapter text: 09 §9.4.

Replaced text: none.

### A13. An erasure withdraws the dumps written before it

- **Date:** 2026-12-09
- **Source:** Direct: James, design discussion of 2026-12-09
- **Change:** amends §8
- **Summary:** An erasure withdraws dumps as a suppression does; this settles Q12. An `erase` of a record reaches the dumps taken from the second the record was written to the second it was erased, by the rule and the mechanism of A8: refused at once, deleted when the next dump is written. Dumps that a suppression of the same record already withdrew stay withdrawn. An erasure is a suppression's irreversible form (0023 §5), and a record that is erased and still served in a dump while a suppressed one is not would have the stronger act do less. Not built. Chapter text: 09 §9.7.

Replaced text: 09 §9.7.

### A14. A restriction that expires is queued by a sweep

- **Date:** 2026-12-09
- **Source:** Direct: James, design discussion of 2026-12-09
- **Change:** amends §8
- **Summary:** The projection worker looks periodically for `read` restrictions whose expiry has passed since it last looked and queues what each encloses for the stored public forms, as the record that retired it would have; this settles Q10. An expiry has no record, so nothing in the log queues it, and the work queue holds no work for a later time, so it is a sweep and not a timed row. A10 had a member return to its cluster when the cluster was next recomputed; it returns when the sweep queues it. An expiry releases, so until the sweep runs the stored forms go on leaving out what the lapsed restriction hid: the delay withholds and never shows. How often the sweep runs is left to the build. The same gap in 0116 A4 is closed by 0116 A7. Not built. Chapter text: 09 §9.7; 06 §7.2.

Replaced text: 09 §9.7.

### A15. The `log` schema has the viewer alone

- **Date:** 2026-12-09
- **Source:** Direct: James, design discussion of 2026-12-09
- **Change:** extends §7
- **Summary:** `ts_reader` keeps `SELECT` on `log`, and no database function stands between it and `log.record`; this settles Q2. §4 already confines SQL on `log` to the query layer's functions, each of which takes the viewer, and what the audit found leaking from log reads (R18, R19) was parts of a record and hidden names, which no policy on rows can say. Functions that take the target would be the viewer's check written a second time in SQL. The cost taken is that a record's content has no second line: a fault in one of those functions shows it. Chapter text: 09 §9.6.

Replaced text: none.

### A16. The principal is set for a transaction

- **Date:** 2026-12-09
- **Source:** Direct: James, design discussion of 2026-12-09
- **Change:** amends §7
- **Summary:** The edge sets the principal's groups for a transaction, in which the request's reads run, and not for the session; this settles Q6. A setting local to a transaction ends with it, so a connection returned to the pool cannot carry one request's principal to the next, which is the one failure of this line that would show a reader what another may read; a session setting relies on a reset when the connection is returned. The costs taken: a request's reads run in one read-only transaction, and a response that streams opens a transaction for each batch it reads and holds none between them. Not built. Chapter text: 09 §9.6.

Replaced text: 09 §9.6.

### A17. The marker test looks for IDs, and none of its reads is unfilled

- **Date:** 2026-12-10
- **Source:** Direct: Claude, while filling the marker test's last three reads (SCA-695), 2026-12-10; confirmed by James, 2026-12-11
- **Change:** amends §12
- **Summary:** The marker test of §12 rule 4 looks for the confidential fixtures' IDs as it looks for their tokens, and the three reads it had left unfilled are covered. The calls made: the fixtures' items and pages are numbered from floors, so that an ID is a string an answer holds or does not, matched whole; only an ID that no open content names is looked for, by 0056 §5 (a readable thing shows its reference), which leaves out the item an open item names and the page an open thread is listed on (0056 Q8 asks whether the second should be shown); a read that names an entity to every reader by design is listed with its reason and searched for tokens alone, which today is the update stream, whose delta withdrawing an entity names it; and an entity source is loaded into the fixtures, with a confidential item. `GET /entity/{id}/referrers` and `GET /resolve` are live and answer an outsider with no confidential ID; with the referrers' filter taken out the test finds both of the confidential items that refer to an open one. `GET /provider/{code}/mirror` is listed as quiet: its sizes count every entity the mirror holds, whoever reads them (0070 Q8 asks whether they should). The rule's text on what the test does not see now names a count, and no longer an ID in a list. Chapter text: 09 §9.8.

Replaced text: 09 §9.8.

### A18. Lifting a suppression withdraws no dump

- **Date:** 2026-12-10
- **Source:** Direct: Claude, while adding the dumps section to the attack battery (SCA-694), 2026-12-10; confirmed by James, 2026-12-11
- **Change:** amends §8
- **Summary:** The lifting of a record's suppression withdraws no dump. A8 said a suppression lifted later brings no dump back, and not what the lifting does to the dumps taken while the record was suppressed. The lifting is logged under `suppress` as the suppression is, with no restriction left, and the dump routes read it as one: every dump taken between the record's writing and the lifting was withdrawn, those taken under the suppression among them, which hold none of the record. The battery's dumps section found it. Those dumps now stay, as a dump stays when a hidden username is shown again; the ones taken before the suppression were withdrawn by it and stay withdrawn. Reading every `suppress` event as a suppression is the other choice, and costs a wiki its dumps each time a suppression is put right. Chapter text: 09 §9.7.

Replaced text: 09 §9.7.

### A19. The one viewer as built

- **Date:** 2026-12-10
- **Source:** Direct: Claude, while building the one viewer (SCA-691), 2026-12-10; confirmed by James, 2026-12-11
- **Change:** amends §3; amends §8
- **Summary:** The chain and its index are built from one statement of what encloses what, and each case where §3 left the answer to the builder has one. Twelve calls. (1) A principal with no `read` is shown no notice either: `read_decision` answered *removed* for it under a moderation restriction, which says the target exists, and now answers *absent* for everything; the index marks the whole tenant. The agreement test found it. (2) The index carries what a moderation restriction on the tenant, a graph, a namespace or a set removes, tagged apart from what is absent. A page's deletion is not in it: it is the row's own `deleted` and, for the threads the page is home to, a condition on the home's row, the same for every viewer, so a list leaves both out for the deletion group as well, as lists already left a deleted page out, and only an address answers the group. That keeps the index empty on a wiki with deleted pages and no other restriction. The other choice, deleted pages in every viewer's index, grows it with every deletion. (3) The user page and user talk page of a hidden account, and their subpages, are under its `actor` ACL read as a confidential restriction, so they are absent, the account's own reading included; a thread homed there is under the ACL as it stands, and removed. (4) The subpages of a talk page a `talk` restriction takes are under it in the chain; of the registry's talk namespaces only `Query talk` has subpages, which Q14 is about. (5) `confidential_talk` is honoured by both, which neither did: a deleted confidential page's kept restriction takes the talk page where the restriction had, and the deletion takes it where the deletion did, each by its own flag. (6) The tenant's enclosing ACLs and each set's members are L0 entries under the epoch, and both forms read those. (7) An entity's namespace is that of its type as the instance holds it, and the ID's letters decide only for an ID nothing holds; §3 said the registry's type for its ID, which a source's ID (`lb:Q5`) does not give. (8) An entity's chain names every graph that holds a record of it or of another member of its cluster, and a list is filtered by the entity's own records (Q15). (9) Whether a member leaves its cluster (A10) is decided by its own records, in whichever graph, where A10 counted the `local` graph alone; by the fused view's graphs every member would leave with it. (10) A write is gated by every graph that holds the entity, so an `edit` restriction on a source's graph stops a local addition to its entity. (11) An export bundle withholds a record of an absent entity whichever graph the record is in. (12) The viewer is built on a request's first read and kept for the request, since the edge of §2 is not built; "nothing is hidden" is remembered only for a principal no enclosing ACL refuses, and its key gained the principal's excluded groups and whether it holds `read`. Fixed with it: an entity held in two graphs was decided by the first alone (the audit's R20), and a thread under a deleted home stayed in `allpages`, search, backlinks, category members, the reports, the statistics, recent changes, contributions and `GET /activity` (the rest of R7). Chapter text: 09 §9.2, §9.7; 03 §4.14, §12.2.

Replaced text: 09 §9.2, §9.7; 03 §12.2.

### A20. The query layer for the API crates, and the check

- **Date:** 2026-12-11
- **Source:** Direct: Claude, while building the closed query layer (SCA-690), 2026-12-11; confirmed by James, 2026-12-11
- **Change:** extends §4; extends §11
- **Summary:** The two API crates hold no statement on `view` or `log`: every one they held is a function of `triplespace_projections::queries`, and `cargo xtask sql` holds the rule in CI. §4 is not built in full, and the code does not claim it. Twelve calls. (1) The marks: `scatter-log-postgres` owns `log`; `triplespace-db` owns `view`, `log` and `private`, whose migrations it holds; `triplespace-projections` and `triplespace-rdf` own `view`; `triplespace-accounts` and `triplespace-notify` own `private`. A statement of one of these on a schema it does not own (the projections' reads of `log.partition`, the accounts' and notify's reads of `view`) is on the list like any other. (2) The list is `xtask/sql-remaining.toml`, a count for each file and schema, 164 table names in 55 files on this date: `triplespace-api-ingest`, `triplespace-cli`, `triplespace-accounts`, `triplespace-notify`, and the reads of `log` in `triplespace-projections` and `triplespace-rdf`. A count its file no longer reaches fails until `--shrink` lowers it, so that the list cannot keep room for a new statement. (3) The check reads string literals and takes one for a statement when it holds an SQL keyword; without that rule an encryption context (`private.inbox`) and a file name counted. A statement assembled from parts with no keyword is not seen. (4) `ops` is not checked, as rule 13 names three schemas: the handlers keep their statements on the job queue and the purge queue. (5) The functions take the connection they run on and, where they answer a principal, the viewer's index (`Hidden`), not the `Viewer`. The sentence of 09 §9.3 that the API crates receive no database client is therefore **not built**: a handler still holds the pooled connection and passes it, and removing it needs the unit of work of §5 for the writes. (6) A function without the index says which of three kinds it is: a write's read of its target, a row read for a caller that decides the chain next (a deleted page and its deletion group, a thread and its home), or a read with no principal. (7) One statement resolves a revision ID, and where two rows carry the ID it answers with the newest; the copies it replaced refused with an internal error. (8) The lookup by identifier (`resolvers::lookup`, behind `GET /resolve`) now tests the graphs that hold each entity, because it uses the one entity predicate; it tested the ID and the type only. (9) `page_visible!` is the one page predicate, and the reports' and the statistics' builds use it; their reduced copy of the index (`Public`) stays, which is §8's. (10) `acl_read::tenant_readable` is what a dump, a bundle and the update stream ask; `tenant_hidden` stays beside it, because the two differ for a principal without `read`. (11) A thread's body and its rendering take the request's index, read through L0, where each fetched its own; a bundle's viewer is still built without the memo, which lives in `triplespace-api-action`. (12) The addressing projection's own test of a hidden name (`triplespace-notify`) is not moved: it is a projection's read, with no principal, and it still ignores a restriction's expiry. The serving graph of an entity needed nothing: `Held` (A19) is its one derivation. Folded into 09 §9.3 and 22 §1.2 rule 13; the `sql` mark is in `crates.toml` and the pending allocation is removed.

### A21. Erasure and hiding in the declarations, and the erasure battery

- **Date:** 2026-12-20
- **Source:** 0126 §1, §3
- **Change:** extends §12
- **Summary:** The entries of `view-tables.toml` and `outputs.toml` that rule 1 and rule 3 ask for, whose fields are still the draft's, also say what erasure and hiding do to the table or output (`holds`, `erase`, `hide`), and the tables of `private` are declared beside them; the marker battery of rule 4 gains a counterpart that erases and hides the same fixtures and then searches every table and cache for their tokens. Chapter text: 09 §9.8; 03 §9.9, §9.11.

Replaced text: none.

### A22. An actor reaches a row as the viewer may see it

- **Date:** 2026-12-20
- **Source:** 0128 §1
- **Change:** extends §3, §4
- **Summary:** Redaction of a hidden name is held by a type: the viewer turns an actor's key into a `ShownActor`, which holds no key or name when the name is hidden, and the functions that return actors for a request take the viewer. Chapter text: 09 §9.3, §9.9.

Replaced text: none.

### A23. Each table has one owning module

- **Date:** 2026-12-20
- **Source:** 0129 §1
- **Change:** extends §4
- **Summary:** Rule 13 names an owning module for each table of `view` and `private`, inside the crate that owns its schema, and `cargo xtask sql` checks writes against it; an owner's exported fragments carry their checks as types. Chapter text: 22 §1.2 rule 13.

Replaced text: none.

### A24. A confidential restriction withdraws the dumps taken before it; withdrawing starts no dump

- **Date:** 2026-12-25
- **Source:** Direct: James, design discussion of 2026-12-25
- **Change:** amends §8
- **Summary:** A confidential `read` restriction withdraws the dumps taken before it, as a suppression does, and a withdrawal starts no dump. A6 had every restriction that is not a suppression leave the dumps to age out, for the reason that one protected page would delete every kept dump of a large wiki. That reason holds for a deletion and for a hiding, which are routine and reversible, and they still leave the dumps. A confidential restriction is not routine: it exists to stop its target being read, and a dump that goes on serving the target defeats it. The second half answers what a tenant has after a withdrawal: nothing until the next dump, which may be written at once or on its schedule, allowed and never required. Decided with the outputs of 0126 A20. Chapter text: 09 §9.7.

Replaced text: 09 §9.7.

### A25. Which dumps an erasure, a takedown and a confidential restriction withdraw

- **Date:** 2026-12-25
- **Source:** Direct: Claude, while building the dump withdrawal of A13 and A24, 2026-12-25; call (3) confirmed by James, 2026-12-28, as it applies to a tenant made private (A34), the rest unconfirmed
- **Change:** amends §8
- **Summary:** The withdrawals of A13 and A24 are built on the mechanism of A8, with four calls. (1) An erasure that names several records reaches back to the earliest; one by a subject's key, or one that names a record with no activity row to say when it was written, reaches every dump before it, which withdraws more than it must and never less. (2) A takedown of a mirrored entity withdraws the dumps of every tenant taken before it. A13 spoke of an `erase` of a record, and a takedown is one, in a partition no tenant owns; a dump holds the shared view, so any tenant's could hold the entity. A takedown has no activity row, and a mirror partition is too large to search for `erase` records at each request, so the routes read the hold it writes, and a released hold keeps its row, marked (0013 A128). Withdrawing only for the tenants that mirror the provider was the narrower choice, and needs the routes to know which those are. A takedown that erased nothing withdraws too, since the hold does not say. (3) An ACL record withdraws for a confidential restriction when it puts something behind one that was not behind one before: the restriction is new, it is written over one that had lapsed by then (the target was public in between), it newly takes the talk page, or a set under it gained a member. Reading every record of a confidential ACL as a withdrawal is the other choice, and is what A18 undid for a suppression's lifting: a wiki would lose its dumps each time a confidential page's group is changed. (4) The activity row of such a record says `confidential` among its parameters, which the routes read; a row projected before this has none, so a restriction older than the change withdraws nothing until the activity projection is rebuilt. Chapter text: 09 §9.7.

Replaced text: 09 §9.7.

### A26. A dump is compared by its place in the log; an erasure of records no dump holds withdraws none

- **Date:** 2026-12-25
- **Source:** Direct: James, design discussion of 2026-12-25
- **Change:** amends §8
- **Summary:** Two decisions on the dump withdrawal of A8, A13 and A25, each on a finding of the review of 2026-12-25. First, whether a dump predates what withdraws it is decided by position in the log and not by the clock. A8 compared a dump's name, the second its snapshot shows, with the second of the record that suppressed or erased. A record's time is set before its transaction commits, so a dump begun while an erasure was uncommitted was named after it, held the erased text, and stayed available. Second, the erasure of a page's revision or of a post withdraws no dump: A13 had every erasure withdraw, and a dump holds no page and no thread, so such an erasure cost a wiki its dumps for a text none of them had. How each is built is A27. Chapter text: 09 §9.7.

Replaced text: 09 §9.7, the sentence on a dump's name in the paragraph on a suppression, and the last sentence of the paragraph on an erasure.

### A27. What a dump says it saw, and which erasures reach a dump

- **Date:** 2026-12-25
- **Source:** Direct: Claude, while building A26, 2026-12-25; unconfirmed
- **Change:** amends §8
- **Summary:** A26 is built with six calls. (1) A dump's manifest gains `seen`: for each of the tenant's partitions and each mirror's, by its ID, how many records the snapshot held, read from the partition registry inside the dump's snapshot. The instance's other partitions are left out: nothing that withdraws a tenant's dump is written in them, and their lengths are not the tenant's to publish. The manifest's format number is unchanged, since the field is an addition. (2) A record withdraws a dump that did not see it and that saw what it reaches. What it reaches is the record a suppression names, the earliest record an erasure names, the first record of its partition for an erasure by a key and for a takedown's hold, and anything for a target of any age; a partition a dump does not name is one it saw nothing of. So a takedown no longer withdraws the dump of a tenant whose snapshot held no record of the mirror's partition, and an erasure that names a record with no activity row is placed by the record's offset, where A25 had it reach every older dump. (3) A dump written before this, whose manifest has no `seen`, is held to the clock as A8 has it. Withdrawing every such dump was the other choice: it is the safer one against the fault A26 closes and costs every instance its kept dumps on upgrade. (4) Which erasures withdraw is decided by partition: a dump holds the records of `local`, in its bundle and as the states its entities are composed from, and an erasure of a record of any other partition withdraws none. The list is the dump writer's (`triplespace_rdf`), passed to the read of the activity table, and grows when a dump comes to hold more, as with page statements (02 §5.4). An erasure of `local` withdraws whichever part it takes, the bundle carrying comments and attestations. (5) The same reasoning applies to a suppression of a page's revision and to a confidential restriction on a page, which reach nothing a dump holds either. They are left withdrawing: A26 speaks of erasures, and a restriction's target may be a set, a namespace or a graph, whose members would have to be read to know whether a dump holds any of them. Whether to narrow these too is for James to decide. (6) The dump routes read the records from the fewest any kept dump saw of each of the tenant's partitions, in place of the instant of the oldest dump; the holds are read whole, the table being one row for each entity taken down. Chapter text: 09 §9.7.

Replaced text: 09 §9.7, the paragraph on a takedown, its sentences on which dumps go and on what the dump routes read.

### A28. A dump's files carry a tag naming their dump, which the server queues when it finds the dump withdrawn

- **Date:** 2026-12-26
- **Source:** Direct: James, confirmed 2026-12-26; Claude's call while building the dump tag of 0126 A20, 2026-12-26
- **Change:** amends §8
- **Summary:** Every file of a dump is served with the tag `dump:{tenant}:{name}`, and withdrawing the dump queues it, as James decided on 2026-12-25 (0126 A20); how long the files are kept is 0127 A10. Four calls were made in building it. (1) Nothing happens at the moment a dump is withdrawn: which dumps a record withdraws is worked out from the dumps' manifests when a dump is asked for (A8, A26), the names are on disk and not in the database, and a proxy that holds a file does not ask. So the server looks without being asked: a dump worker reads, every 30 seconds, which dumps of each tenant under `dumps.dir` are withdrawn, and queues the tag of each it has not queued before. A proxy may therefore serve a withdrawn dump's file for up to 30 seconds more than the purge hook's own delay. Queuing one tag for all of a tenant's dumps in the unit of work of each record that could withdraw one was the other choice: it is immediate and needs no worker, and it departs from a tag that names the dump and purges dumps the record does not withdraw. (2) `ops.dump_withdrawn` records which dumps have had their tag queued; a backup leaves it out, and each is then queued once more. (3) The purge's reason is `withdraw`, a fourth beside `acl`, `erase` and `purge`, and it names no record, since several may withdraw one dump. (4) A file carries its dump's tag whether asked for by name or as `latest`, and keeps its tenant's tag. The sentence of 09 §9.7 that no restriction recalls a copy held by a cache no longer holds of a proxy that is purged. Chapter text: 09 §9.7; 03 §9.9, §10.4, §10.5.

Replaced text: 09 §9.7, the last sentence of the paragraph on a suppression's dumps, and its words that a dump is served as immutable.

### A29. The new epoch of A11 is built: the stream is unserved from the restriction's commit

- **Date:** 2026-12-26
- **Source:** Direct: James, confirmed 2026-12-26; Claude's call while building A11, 2026-12-26
- **Change:** extends §8
- **Summary:** A11 is built as decided, with three calls. (1) The transaction that applies the restriction marks the tenant's stream as not filled and queues the fill, so the stream is not served for the tenant from that commit until the fill has begun the new epoch: no delta stored before the restriction is read in between, where queueing the fill alone would have left them readable until a worker ran it. (2) A fill that was under way starts over, since what it had recorded may hold what the restriction hides. (3) A record on a namespace or a graph that leaves the `read` restriction as it was, a protection for one, begins no epoch. A stream that a load has switched off is left to the fill the load's end queues, and a tenant whose stream is off is not touched. A restriction on the tenant itself is as it was: the consumer stores nothing for a tenant an anonymous reader may not read. Chapter text: 09 §9.7.

### A30. A suppression or a confidential restriction of what no dump holds withdraws none

- **Date:** 2026-12-26
- **Source:** Direct: James, design discussion of 2026-12-26
- **Change:** extends §8
- **Summary:** The rule A26 gave an erasure holds for a suppression and for a confidential restriction: one whose target no dump holds (a page's revision, a thread's post, a file's version, or a page, thread or file under a restriction) withdraws no dump, and one that reaches a record of `local`, or a target whose content a dump is composed from, withdraws as before. A27 had left the two withdrawing whatever they named, which costs a wiki its kept dumps for a text none of them has. James also confirmed A28 and A29 as built. The narrowing is not built: until it is, a suppression and a confidential restriction still withdraw for any target. Chapter text: 09 §9.7.

### A31. The dump writer queues a withdrawn dump's purge before it deletes the dump

- **Date:** 2026-12-26
- **Source:** Direct: Claude, while fixing what a review of the branch found, 2026-12-26; unconfirmed
- **Change:** extends §8
- **Summary:** The dump writer, which deletes the withdrawn dumps of its tenant when it has written a new one, first queues the tag of each, as the server's pass of A28 does, and records it in `ops.dump_withdrawn` so that it is queued once. The pass reads the dumps on disk, so a dump deleted between two passes was never queued, and a proxy kept its files for their whole life. A review of the branch found it. Chapter text: 09 §9.7.

### A32. The feed holds only the public parameters of a job's event

- **Date:** 2026-12-27
- **Source:** Direct: Claude, while closing what 0126 A33 found, 2026-12-27; unconfirmed
- **Change:** extends §6
- **Summary:** The row `view.activity` keeps for a job's event holds, of the event's parameters, only those everyone may read: `counts`, `by`, `reason`, `revert`, `reverted_by`, `skipped` and `idle`. The job's own parameters (a start's source, graph, adapter and options), a failure's `error`, a finish's `heads` and `hash_mismatches`, and the rejected lines are not copied, so `list=logevents`, recent changes and the feeds show them to nobody; the job's actor and holders of `ts-viewrejects` read them from the job, as A5 says. 0126 A33 found that the feed copied the parameters whole and so gave everyone what A5 withholds. The list names what is shown, not what is withheld, so a parameter added to a job's event later is withheld until it is listed. The other choice was to keep the row whole and filter on read by the reader's right, which leaves the restricted text in a table every feed query reads and makes each reader of it apply the rule. A row written before this keeps its parameters until the tenant's `view` is rebuilt. James agreed on 2026-12-27 to close the leak; filtering at the write and the list of seven are Claude's. Chapter text: 09 §9.5; 16 §2.2.

Replaced text: none.

### A33. A migration brings the feed's older rows of job events to the public form

- **Date:** 2026-12-27
- **Source:** Direct: James, design discussion of 2026-12-27
- **Change:** amends §6
- **Summary:** A migration, `0087_activity_job_params`, removes from each row `view.activity` holds of a job's event every parameter outside the public list of A32, so that the rows written before A32 show no more than the rows written since, with no rebuild. James decided it when a review found that those rows kept a start's parameters, a failure's error and the rejected lines until a rebuild, which A32 had left so. The migration names the list as the projection does, and a parameter added to the list later is restored to older rows by a rebuild only. Chapter text: 09 §9.5.

Replaced text: 09 §9.5 said nothing of older rows; A32's Summary said that a row written before it keeps its parameters until the tenant's `view` is rebuilt.

### A34. A tenant made private withdraws its dumps, and a withdrawal takes nothing from the log

- **Date:** 2026-12-28
- **Source:** Direct: James, design discussion of 2026-12-28
- **Change:** extends §8
- **Summary:** A tenant's own `read` restriction is a confidential restriction for the dumps as any other is (A25, call 3): making a tenant private withdraws every dump taken before it, and making it public again brings none back, so the tenant has no dump until the next is written. James confirmed it when the permission battery, which had expected a private tenant's dumps to be served again on its return, was changed to expect this: someone may make a tenant private in order to scrub private information that was there, and a dump from before must not bring it back. He adds that the log's integrity is to be preserved through it, which is how it is built and is now said: a withdrawal stops a dump's files being served and deletes them and touches nothing of the log; the restriction is a record appended to the log, the records it hides stay, and what is scrubbed meanwhile goes by an erasure, after which the root, the headers and every checkpoint still verify (01 §5.1). Chapter text: 09 §9.7.

Replaced text: none.

### A35. The feed holds no comment of a job's event

- **Date:** 2026-12-29
- **Source:** Direct: Claude, while building the fixes of the 2026-12-29 review of 0126, 2026-12-29; unconfirmed
- **Change:** amends §6; extends A32
- **Summary:** The row of a job's event in `view.activity` holds no comment, whoever asks for it. Since 0126 A60 the comment of a job's start record says why the job is run, the summary or the reason its submitter gave, which A5 gives to the job's own actor and to holders of `ts-viewrejects` with the job's other parameters; every reader of the row shows its comment to everyone who may read the event. The reason is read from the job, as before. A moderator who hides the comment of the start's event hides it there too, from everyone, the job's actor included: a hidden comment is withheld wherever it is shown. Changed: 09 §9.5; 16 §2.2.

Replaced text: none.

### A36. The queue keeps what the request that submitted a job had less than its account

- **Date:** 2026-12-30
- **Source:** Direct: Claude, while building the fixes of the second 2026-12-30 review of 0126's branch, 2026-12-30; unconfirmed
- **Change:** extends §6
- **Summary:** The row of a submitted job keeps, in `ops.job_queue.authority` (migration `0098_job_authority`), the grants of its credential, what each block that held for its address took, and the right it was submitted under; the runner evaluates the account anew, narrowed by them. §6 decided the grants and was not built: the runner evaluated the account with no credential, so an export, a revert or a Nuke queued with a key ran with all the account's rights. The second review of 2026-12-30 found it for the export (0126 A78), and a probe found it for the other two: a key with `ts-jobs` alone took back every record of a batch, its deletions, its edits and its moves among them. (1) One place. Every job that acts or reads for its submitter asks `triplespace_api_ingest::authority::submitter`: the import, the revert, the Nuke and the export. An adoption, a sync, a follow and a dump act for the instance and evaluate no account; an operator's submission from the command line is narrowed by nothing. (2) What is kept is what was taken and not what was left. The rights left at submission would give a job a right the account has lost since, and withhold one it has gained and the key covers. (3) A block on the address is kept as it was at submission, since the runner has no address to look one up by and an address is not a thing to keep in a queue; the row names neither the address nor the key. A key revoked after it queued a job does not stop the job, as it takes back nothing else the key did; cancelling the job does. (4) The rights of each write. §3's authority is not built, and until it is each writer of a job asks for the rights of its act itself. A deletion, a hiding and an import's pages did; a revert's edits (0104 A23) and a Nuke's rollbacks (`edit` and `rollback`) asked for reading alone, for a session too, and now ask for what the same act asks when it is made by itself. A revert's moves back need nothing more in a session (0104 A18), and what `action=move` asks where the request had less than its account. What may not be written is listed with the right it needs. (5) Rows queued before the migration do not say what their request could do. The safe reading is taken: an import, a revert and a Nuke fail and ask to be submitted again, and an export reads as a key with `basic` does. The other reading, the account's own rights, would leave the gap open for as long as such a row waits. (6) No grant covers `import`, so no key queues an import; an import queued in a session from a blocked address is narrowed by the block. What stays as it was: a deletion a revert or a Nuke writes asks for `delete` and not whether a restriction of `delete` on the target's chain admits the actor. Changed: 09 §9.5; 03 §4.12; 07 §4.6; 16 §2.2; 21 §4.1; `job_queue` in `ops-tables.toml`.

Replaced text: none.

### A37. A revert's moves back ask for `move` in a session too

- **Date:** 2026-12-30
- **Source:** 0104 A25
- **Change:** amends A36
- **Summary:** A36 (4) had a revert's moves back need nothing more than `ts-revertjob` in a session. They need what `action=move` asks, as §6 says of every record a job writes. Chapter text: 09 §9.5.

Replaced text: 09 §9.5, of a move back in a session.

### A38. Every entity is in a namespace

- **Date:** 2027-01-01
- **Source:** Direct: Claude, while building the type of a source's entity, 2027-01-01; unconfirmed
- **Change:** amends §3; amends A19
- **Summary:** An entity is in the namespace of its type, and where no type with a namespace is known, in the one the letter before its number names: `P` Property, `L` Lexeme, and Item for any other. Both forms of the read model take the first of four that gives one: the entity's row, the record of its erasure, its source's declaration (0078 A13), the letter. Its talk page is in the talk namespace of that one. A19 (7) read the letter only for an ID nothing holds, and an ID with a colon or a row whose type has no namespace was in none, so that no restriction on a namespace reached it. An ID whose prefix nothing declares is refused in a write; where the log has one all the same, it is now under the restriction its letter names, and so is a type with no namespace of its own, `mediainfo` or `entityschema`, which the site titles as an item. The other reading, that such an entity is under every restriction on an entity namespace, would hide on a wiki that restricts Lexeme what anyone may read there as an item. §3 was checked against A22 when its `implements` claim was moved to this entry: A22 is 0128 §1, which is built. Chapter text: 09 §9.2.

Replaced text: 09 §9.2, of the namespace of an entity.
