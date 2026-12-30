# Access-control audit, 2026-12-08

A reading of every crate for how it reads and modifies state and where each access check sits, made after James's testing of the ACLs found things getting through. His brief, 2026-12-08: "Go through each crate, figure out how they read state and modify state, and see if there are any duplicative access patterns or ACL checks that could be enforced lower in the stack. The idea is that access control and enforcement should be as centralized as possible so that it's harder for something to leak by accident."

- **Made by** Claude Fable, on `main` at `69419253`, by reading. **Nothing was built, run or reproduced.** Seven independent passes read the crates in groups (the evaluator and the read models; the Action API's reads; its writes; the REST API; ingest and jobs; RDF, dumps and the stream; the database, notifications and the site), and the headline findings were then read again at the cited lines.
- **Confidence** is marked on every finding: **[V]** the cited lines were re-read after the pass that found them; **[A]** a pass read the whole path and it was not re-read; **[P]** plausible: the path exists and a precondition is inferred. A finding marked A or P is a place to look, not a demonstrated leak, until a test shows it.
- **What it led to.** [0118](../decisions/0118-enforcement-below-the-handler.md) moves the checks below the handlers, so that the class of fault found here, a route correct only if its author remembered, cannot recur. Twenty-one findings that were one missing call were fixed where they were the same day, each reproduced by a test first; §9 says where every finding stands.
- **Paths** are relative to the repository root, at the commit above. `AA` = `crates/triplespace-api-action/src`, `AR` = `crates/triplespace-api-rest/src`, `AI` = `crates/triplespace-api-ingest/src`, `PJ` = `crates/triplespace-projections/src`, `SI` = `crates/scatter-ingest/src`, `RDF` = `crates/triplespace-rdf/src`.

## Summary

1. **The evaluator is sound and single; what feeds it is not.** `scatter-actors` decides a read or a write correctly from an enclosure chain. Who builds the chain, and whether anyone does, is each handler's business (§3, §5).
2. **There are two read models and they disagree** in six cases (§4): the per-target chain and the per-tenant hidden set.
3. **The query layer is open.** About 140 SQL statements on `view` are written in the two API crates, each filtered by hand, and most content readers take no principal (§1). The one list whose filter is inside its query function, the activity feed, is the one list found sound.
4. **The append takes no principal** (§2). Authorization is written per handler, on a pooled connection, before the write's transaction opens.
5. **Twenty-two places where a restricted target can be read or confirmed** (§6) and **fourteen on the write side** (§7). Most are one missing call.
6. **The attack battery covers a private tenant across 17 routes** and leaves the surfaces of §8 unexercised.

## 1. How state is read

| Layer | What it does | Visibility contract |
|---|---|---|
| `scatter-actors` (`acl.rs`, `evaluate.rs`, `enclosure.rs`) | Pure evaluation: `check_on`, `read_decision`, `visibility`, `may_include`, `Effective` | Correct and single; takes a chain the caller assembled |
| `PJ/acl_read.rs` | Two models: per-target chains (`page_chain`, `entity_chain`, `thread_chain`, `title_chain`) and the per-tenant `Hidden` set (`hidden()`) | They disagree (section 4) |
| `PJ/feed.rs` | `feed::query(Viewer)`: recent changes, contributions, logs, watchlist, histories | The only list read where the filter is inside the query function |
| `PJ/read.rs`, `revisions.rs`, `pages.rs` (`text_at`, `latest_text`), `inverse.rs`, `identity.rs`, `watched.rs`, `threads.rs` | Content reads | Raw: no viewer argument; about 60 call sites rely on the caller having checked |
| `PJ/reports.rs`, `site_stats.rs`, `pages.rs::interface_pages` | Stored public forms | Evaluated for a fixed anonymous viewer that keeps only namespaces, page ids and entity ids |
| `AA`, `AR` handlers | `ctx.db()` raw client: about 105 and 34 statements on `view.*` written in handlers | Each handler filters by hand |
| `RDF` | Dumps, XML, bundles, update stream | `Reader` for XML/records/bundles (inside); stream read has no predicate |
| `triplespace-notify` | Addressing and inbox | Recipient checked at addressing for page/thread targets; inbox re-filtered by the one reader in `AA` |
| `triplespace-db` | Roles and grants | `ts_server`, `ts_accounts`, `ts_notify`, `ts_federation` all hold SELECT/INSERT/UPDATE/DELETE on all of `log`, `view`, `ops` (`crates/triplespace-db/src/grants.rs:65-73`) [V]. The only row-level security hides the accounts partition of `log.record` |
| Site crates (`triplespace-ui*`, `-client`, `-web`) | API only | Response cache skips any request carrying `Cookie` or `Authorization` [A] |

## 2. How state is modified

One append funnel: `PgIngest::{append, append_sealed, append_many, write_sealed}` (`AI/store.rs:534-629`).
Everything server-side reaches the log through it; only the CLI and restore bypass it [A].

What the funnel receives: a partition and a draft. `scatter_ingest::write::Request`
(`SI/write.rs:131-150`) carries a tenant and an attestation whose actor is a string [V]. No
`Effective`, no action, no target. The attested actor is not always the acting principal (imports
attest to the original author).

Writers that enforce their own right: `acl::write`, `blocks::write`, `groups::write`,
`membership::change`, `settings::save`, and per-item checks in `import`, `nuke`, `revert`.
Writers that trust the caller entirely: all of `scatter-ingest`, `AA/edit.rs::commit`,
`AI/threads.rs::write` (its `ThreadWrite` has no principal [V]), `AI/rollback.rs::rollback`,
`AI/accounts.rs`, `AI/jobs.rs::{submit, cancel}`.

Every handler's chain check runs on a pooled connection before the write's `BEGIN`
(`AA/modules/write.rs:81` vs `AA/edit.rs:362`; `editpage.rs:340` vs `:380`; `movepage.rs:207/284`
vs `:432`; `AR/threads.rs:125-235` vs `:536`) [A]. ACL records and content records lock different
partitions, so a protect or delete can race an edit.

## 3. What is and is not central at the request edge

Central: tenant resolution and `Caller::resolve` (blocks applied), the `read` rate class, the
`tenant:{slug}` cache tag (`AA/rate.rs`, `AA/lib.rs:186-193`).

Per handler: the `read` permission, the private-tenant check, POST-only, CSRF, cache class
(default `Public`, `AA/api.rs:273`), ACL chains.

- `pages::private_to` has two callers in the workspace: `AA/modules/write.rs:464` and
  `AA/modules/query.rs:1278` [V].
- The POST flag in `action_modules!` feeds `paraminfo` only; dispatch ignores it [A].
- REST: 13 copies of "tenant + caller + `read`"; 11 copies of "parse body + `check_token`" [A].
- No write rate class and no edit filter exist in code (`AA/lib.rs:18-20` says so) [A].

## 4. The two read models disagree

| Case | Chain + `read_decision` | `Hidden` |
|---|---|---|
| Principal without `read` | Absent | Nothing hidden |
| Moderation restriction on an enclosure | Removed | Not represented |
| User page of a hidden actor | Readable | Absent |
| Thread on a hidden actor's talk page | Removed, naming `acl:actor:{key}` | Absent |
| Subpage of a talk page taken by `talk: true` | Readable | Absent |
| Set membership source | `view.set_member` via L0 | The ACL row's `members`, read direct |

Source: `PJ/acl_read.rs:313-422, 675-727, 1012-1062`; `crates/scatter-actors/src/acl.rs:763-787` [A].

Both models share these omissions:
- `statement` and `property` targets (`PJ/acl_read.rs:149`). Latent: `/acl` refuses those kinds
  (`AA/acl_api.rs:72`), so none can be written through the API today [A].
- `confidential_talk` after a deletion (`PJ/acl_read.rs:354, 723`) [A].
- `entity_namespace` (`PJ/acl_read.rs:284-298`) does not strip a provider code containing `Q`,
  `P` or `L`: `LBQ5` (Librarybase, `docs/registry/providers.toml:151`) classes as a lexeme, so a
  restricted Item namespace does not cover it in `Hidden::entity` or `entity_chain` [V].

## 5. Duplicated sequences

| Pattern | Copies | Where they differ |
|---|---|---|
| Load target, build chain, `read_decision`, then `check_on` (writes) | `AA/modules/write.rs:74-103`; `moderation.rs:168-183, 271-284, 290-320, 744-782`; `acl_api.rs:176-187, 276-287`; `movepage.rs:120-126, 181-189, 207-213`; `AI/import.rs:394-441` | Absence mapping: `no-such-entity`, `ts-restricted-title`, `permissiondenied read`, or pass |
| Scope for scoped groups (`if who.scoped.is_empty()`) | `write.rs:94-100`; `moderation.rs:95-97, 311-317, 758-764`; `editpage.rs:159-171`; `rollback.rs:143-155`; `movepage.rs:273-279`; `AI/import.rs:416-430` | |
| Chain + `read_decision` (reads) | `AA/pages.rs:265-286, 816-824`; `talk_text.rs:214-218`; `dumps.rs:68-80`; `AR/entity_route.rs:138`; `AR/threads.rs:129, 149, 1057, 1155, 1276` | `page_readable`/`thread_readable` exist and are not used by these |
| Page-visible SQL predicate | `AA/modules/backlinks.rs:82-96`; `info.rs:487-516`; `search.rs:523-531, 851-878`; `PJ/reports.rs:364, 392, 530, 705, 962`; `PJ/site_stats.rs:85`; `PJ/feed.rs:539-560`; `PJ/pages.rs:932-936` | Tenant/all-pages honoured or not; namespace in SQL or Rust; caller or anonymous |
| Entity-visible SQL predicate | `AA/modules/search.rs:220, 224, 329`; `AR/suggest.rs:151, 155`; `AR/referrers.rs:122`; `PJ/resolvers.rs:135, 142`; `PJ/site_stats.rs:88`; `PJ/reports.rs:1074` | Graph filter present or not; id only in the last two |
| Serving graph of an entity | `view.entity_source` (`search.rs:170`); `log.partition.name` (`PJ/feed.rs:588`); `contributions.first()` (`pageset.rs:251`, `entities.rs:91`, `AR/entity_route.rs:127`); `None` (`pageset.rs:157`) | Four derivations; `None` skips graph restrictions |
| Hidden-username redaction | `PJ/feed.rs:1092-1147`; `AA/activity.rs:47-88`; `thread_html.rs:135-166`; `modules/notifications.rs:317-337`; `watching.rs:171-190`; `modules/block.rs:612-620`; `modules/userrights.rs:227`; `crates/triplespace-notify/src/lib.rs:244-254` | Tenant scope (`= $1` vs `IN ($1, '')`); the notify copy ignores expiry and reader |
| "Tenant readable by this reader" | `RDF/lib.rs:337-346`; `RDF/bundle.rs:225-235`; `RDF/updates.rs:308-319`; `AA/modules/dumps.rs:65-82` | `acl_read::tenant_hidden` exists |
| Revision ID to target | `AA/pages.rs:317-322`; `pageset.rs:171-178`; `compare.rs:139-147` | Miss shapes differ (gaps R8, R9) |
| Redirect following | `AA/modules/parse.rs:111-127`; `pageset.rs:194-228` | Hidden target handled differently |
| Attestation, begin, batch join, rollback on error | `AA/edit.rs:322-367`; `editpage.rs:359-384`; `movepage.rs:430-494`; `moderation.rs:207-222, 599-608`; `block.rs`; `group_api.rs:143-176`; `userrights.rs:134-156` | `restore` omits the batch join |
| Token check | `AA/auth.rs:193-223`; `issuers.rs:341-360`; `account.rs:302-318`; `AR/settings.rs:350-369` | Hand-rolled ones skip the body-only rule |
| `Hidden` fetched without the L0 memo | `AR/referrers.rs:205`, `resolve.rs:237`, `suggest.rs:279`, `labels.rs:390`, `reports.rs:58`, `activity.rs:547`; `AA/reports.rs:74`, `thread_html.rs:181`, `modules/notifications.rs:114`; `RDF/bundle.rs:236` | |

`Hidden::NONE` is passed to the checked page lookups at 11 sites, all on write paths:
`AA/modules/rollback.rs:123,135`; `moderation.rs:361,379,869`; `editpage.rs:133,149`;
`movepage.rs:106,173,338,353`; plus `AA/pages.rs:504` [A].

## 6. Read gaps

R1. **Entity labels of hidden entities in every render.** `Links::read` filters pages by
`hidden` and reads `view.entity` and `view.term` unfiltered (`AA/pages.rs:709-733`). Any `read`
holder: `action=parse&text=[[Item:Q5]]&prop=text|links` returns the label and `exists`. [V]

R2. **`meta=allmessages` on a private tenant or restricted `pages` graph.** No `private_to`
(`AA/modules/query.rs:470-504`); `interface_pages` tests `hidden.namespaces`/`hidden.pages` by
hand, not `Hidden::page()`, and `hidden()` returns before filling `pages` when everything is
hidden (`PJ/pages.rs:930-936`; `PJ/acl_read.rs:376`). [V]

R3. **`/jobs` and `/jobs/{id}`.** Only `read` is required (`AR/jobs.rs:184-215`); returns every
job's actor, params, counts, errors and rejects, with raw actor names. [V for the gate; A for the
payload]

R4. **Routes with no private-tenant check.** `/jobs*`, `/settings*`, `/entity-sources`,
`/provider/{code}/mirror`, `/updates*` call only `prelude` (`AR/settings.rs:51-79`), which tests
the `read` permission; a private tenant is a tenant ACL, which `require` never consults. [V for
`prelude`; P that an outsider keeps `read`]

R5. **Update stream.** Only an `entity` ACL requeues stream work
(`PJ/moderation.rs:132-145`; callers of `rdf_work::queue` are that and four sites in
`PJ/entities.rs`); a namespace, graph, tenant or set restriction does not, and `events()`
(`RDF/updates.rs:1293-1379`) has no visibility predicate. Triples already in `view.rdf_delta`
stay served and no delete is emitted. [V for the requeue and the predicate]

R6. **Dumps on disk.** Served on the tenant ACL alone, `immutable, max-age=31536000`
(`AA/modules/dumps.rs:46-84, 176-185`); nothing removes a dump when a restriction is written. [A]

R7. **Threads under a deleted talk page or board.** Deletion sets `view.page.deleted` on the
page and its companion only (`PJ/moderation.rs:373-429`); homed threads stay served through
`action=parse` (`AA/modules/parse.rs:128-150` into `thread_view::body`), `prop=revisions`
content and compare. The Action API calls `thread_chain` only at `talk_text.rs:214`. [A]

R8. **`revids=`/`pageids=` reveal a hidden entity's ID.** `{"title":"Q5","missing"}` against
`{"revid":N,"missing"}` for a true miss (`AA/modules/pageset.rs:171-238`). [A]

R9. **`action=compare` error codes differ** for a hidden entity (`missingtitle`) and a missing
revision (`nosuchrevid`/`nosuchpageid`) (`AA/modules/compare.rs:154-187`). [A]

R10. **Redirect to a hidden page** is dropped silently; one to a missing page yields `missing`
(`AA/modules/pageset.rs:209-222`). [A]

R11. **Reserved titles.** `prop=info&inprop=protection` on a missing title lists the
reservation's chain, including a confidential `read` group (`AA/modules/info.rs:235-271`). [A]

R12. **`/resolve` and `/suggest` by ID ignore graph restrictions.** `first_held` binds only
entity ids and types (`AR/suggest.rs:126-175`). [V]

R13. **`/labels`.** Cluster fallback returns a label from any cluster member while only the
asked ID is tested (`AR/labels.rs:232-240, 452`); `describe` serves a deleted entity's
description (`:555-566`). [A]

R14. **Site statistics and reports.** `Public::of` drops all-pages, graphs and entity types
(`PJ/reports.rs:289-293`): `siprop=statistics` counts hidden entities, `qppage=ListProperties`
lists a confidential Property namespace (`PJ/reports.rs:1069-1076`, `PJ/site_stats.rs:86-88`).
Stored report rows are read unfiltered until the worker catches up; DoubleRedirects exposes a
hidden redirect's target (`PJ/reports.rs:1022-1031`). [A]

R15. **`list=protectedsets`** evaluates the set's own ACL only; an outsider of a private tenant
sees set names (`AA/modules/protected.rs:242-272`). [A]

R16. **Thread `listings` name hidden talk pages** (`AA/thread_view.rs:173-208`,
`thread_html.rs:191-203`); **`importedFrom` name emitted when the author is hidden**
(`thread_view.rs:336-342`). [A]

R17. **Notifications.** Only page-target items are re-checked (`AA/modules/notifications.rs:91-97`);
`more`/`notcontinue` come from the unfiltered tail; the inbox purge handles `record` and `page`
ACLs only (`crates/triplespace-notify/src/lib.rs:646-698`). [A]

R18. **`list=blocks`**: blocker name and reason unchecked (`AA/modules/block.rs:598, 652-683`);
**REST diffs** omit hidden-actor redaction (`AR/diff.rs:61-82`); **`actor_by_name`** confirms a
suppressed username (`AR/threads.rs:686-694`). [A]

R19. **`/record` and bundles fail open** for a record with no `view.activity` row
(`RDF/bundle.rs:246-290, 381-391`; `AR/record.rs:240-256`). [P]

R20. **Fused entity checks one graph.** The gate tests the first contribution's graph
(`AA/modules/entities.rs:91-93`, `AR/entity_route.rs:127-135`, `RDF/lib.rs:551-557`) while the
resolved view merges all contributions. [P]

R21. **Composition is ACL-unaware.** `with_cluster` fuses every cluster member's contributions
(`PJ/entities.rs:461-507`); `read::current` may return a restricted member's statements under a
public member's ID; `canonical` exposes cluster member IDs (`AA/entity_json.rs:92-96`). [P]

R22. **Cache tags.** compare sets none; parse tags the main page only, never transcluded pages
(`AA/modules/parse.rs:525-527`). Bounded by 60 s plus 300 s stale-while-revalidate. [A]

## 7. Write gaps

W1. **No check runs inside the write's transaction** (section 2). A protect or delete can race
an edit. [A]

W2. **`threads::write` takes no principal**; REST `POST /thread` with an actor or page target
runs no read gate on the talk page the thread will be homed on (`AR/threads.rs:499-513`: `create`
has no thread ID, and `page_gate` runs for page targets on the subject's chain). An `edit` holder
outside a confidential talk page's group can create a thread there. [V for the shape of the gate;
A for the rest]

W3. **Job revert and nuke** write edit, move and rollback inverses after a read check only
(`AI/revert.rs:521-589, 755-775`; `AI/nuke.rs:739-755` into `AI/rollback.rs:164`). Their deletes
reach `acl::write` with an empty enclosing list (`revert.rs:292, 363`). [A]

W4. **Jobs drop credential narrowing.** The queue row keeps only `actor_key`; the runner calls
`effective_of`, documented as "with no credential narrowing it"
(`crates/triplespace-accounts/src/identity.rs:286`; `AI/nuke.rs:600`, `revert.rs:428`,
`import.rs:489`, `AR/export_job.rs:327`). Revert and import do not recheck their entry right;
`jobs::submit` accepts any actor string (`AI/jobs.rs:282`). [V for the doc; A for the call sites]

W5. **Change tags are unvalidated.** `tags` goes into the attestation (`AA/edit.rs:329`), and the
feed treats tag `bot` as the bot flag (`PJ/feed.rs:1028-1029`): `tags=bot` marks an edit as a
bot's without the `bot` right. [V]

W6. **Entity creation and `createpage`.** `require("createpage").or_else(require("edit"))`
always passes after the earlier `require("edit")` (`AA/modules/write.rs:462, 511-513`); the chain
is then checked under `edit` when the caller holds no `createpage` (`:532-537`). The comment says
this is intended; the effect is that a `createpage` restriction on the Item namespace does not
stop a caller without `createpage`. The ID is minted and committed before the check
(`:519-528`). [V]

W7. **`action=edit` answers before the chain check.** The page is fetched with `Hidden::NONE`
(`AA/modules/editpage.rs:133, 146`); `createonly` (`articleexists`), unchanged text (`nochange`
with page ID and title) and `appendtext` answer before `:347`. A content-guessing oracle on a
confidential page. [A]

W8. **`action=move`.** Parameter errors precede the read test (`AA/modules/movepage.rs:336-375`
vs `:211`); a `move` restriction on the destination chain is never checked (`:290`); namespace
rights are tested on the source scope for a destination trigger (`:253-264`). [A]

W9. **Moderation on threads uses `page_chain`**, which has no home leg
(`AA/modules/moderation.rs:273`, `rollback.rs:156`, `acl_api.rs:99`): a sysop outside a
confidential board's group can delete or protect a thread by page ID. [A; P that thread pages
have `view.page` rows]

W10. **`revisiondelete` discards a refusal.** `record_of` and `record_of_event` test only
`Ok(Admit::Absent)`; an `Err` from `check_on` is dropped (`AA/modules/moderation.rs:1090-1106,
1136-1150`). Each ID commits in its own transaction. [V]

W11. **Scoped rights through sets.** Adding a member needs `protect` on the set and only `read`
on the member (`AA/acl_api.rs:451-461, 557-561`); the member's scope then includes the set
(`PJ/acl_read.rs:732-749`), so a group scoped within the set gains its rights on any readable
page it adds. [A, not exercised]

W12. **`protect` on a free title** has no chain check (`AA/modules/moderation.rs:882-901`);
**`deletetalk`** takes the talk page with no check on its chain (`:431`). [A]

W13. **Fail-closed inconsistencies.** `wb*` uses unscoped `require("edit")`, so scoped editors
cannot use it; `held` closures answer `permissiondenied` where `Caller::denied` would say
`blocked`; page undelete does not require deletion-group membership while entity undelete does
(`AA/modules/moderation.rs:767-774`). [A]

W14. **REST post edit** looks up the author before the thread gate: 403 if the post exists and
is someone else's, 404 otherwise (`AR/threads.rs:824-866`). [A]

## 8. What the attack battery does not exercise

`tools/acl_check.py` runs a private tenant across 17 routes (`:2682-2713`) [V]. Not covered
anywhere [A]: `/dumps/*` under any restriction; `/updates` after a set, namespace, graph or
tenant restriction; `/jobs`; `meta=allmessages`; `list=protectedsets`; `/.well-known/tlog` under
restriction; bundles during projection lag; inbox rows after a set or namespace restriction;
statement and property ACLs in any emitter.

**Each of the nine has a section since 2026-12-10** (SCA-694), run against a real server both ways, with the site embedded and through the web tier, and each section first sees a reader who may read the data be given it. Two of them found something, the longer run found a third thing in a check the battery already had, and all three are fixed with a case that fails without its fix.

- **Dumps** (`dumps`). A dump and its bundle hold nothing of an entity under its own restriction or a set's, whoever asks; a restriction written later leaves the earlier dump and shows in the next; a suppression withdraws the dumps taken while the record stood, by every name they are asked by, and the next dump deletes their files; a private tenant serves none. **Found:** lifting a suppression withdrew the dumps taken while it stood, which hold none of the record, because the lifting is logged under `suppress` too. Fixed ([0118](../decisions/0118-enforcement-below-the-handler.md) A18; `a_suppression_withdraws_the_dumps_taken_before_it`).
- **The update stream** (`updates`). An entity put in a restricted set, or in a set restricted afterwards, leaves the stream with the deltas stored for it, and returns when it leaves the set or the set is retired; a private tenant's stream is refused to a reader without credentials and read by its users. After the entity's namespace is restricted the stream still holds its triples: that is the rest of R5, decided (0118 A11) and not built, and the section lists the probe as owed.
- **Jobs** (`jobs`). A job's row reaches every outsider in its public form, with `withheld` saying what is left out, on the job's route and in the listing; its submitter reads its parameters while it waits, and a holder of `ts-viewrejects` the whole row once it is done; a private tenant's job routes are refused to a reader without credentials.
- **Interface messages** (`messages`). An override under a restriction of its page or of the Interface namespace overrides nothing, for its group either, through `meta=allmessages`, `meta=siteinfo` and `Special:AllMessages`; an outsider of a private tenant is given the shipped message and a user the override.
- **Sets** (`protectedsets`). A confidential set is listed for its group alone and its route answers an outsider as for a set that does not exist; an outsider of a private tenant lists none.
- **The tlog** (`tlog`). On a private tenant every path answers a reader without credentials as a log that does not exist does, the key chain included, and a user reads a proof and the keys.
- **Records with no activity row** (`lag`). A load's records, which have none, and a confidential page's record whose row is taken away, as a record looks before its projection runs: the record route gives an outsider the leaf alone, in JSON and in CBOR, and a member the record; an export bundle holds neither.
- **Inboxes** (`inbox`). After a page and its talk page go into a restricted set, or their namespaces are restricted, the notifications delivered before are in no list, count or page of the site for an outsider, and stay in a member's. **Found:** the list's continuation was made of the last row read, so with every item left out the answer was an empty page and a `continue` that gave a hidden row's number and the second it was written. This was the second clause of R17. Fixed ([0021](../decisions/0021-notifications.md) A29; `an_inbox_pages_over_what_its_reader_may_see`).
- **Statement and property ACLs** (`statements`). The route refuses both kinds; `triplespace acl set` writes both, and no emitter reads either: `wbgetentities`, the entity routes, `Special:EntityData`, the item's page and a revision's content give the statement to every reader with the restriction in force. The section lists these 24 probes as owed. Whether the command should refuse the kinds until an emitter reads them is 0118 Q13.

**The longer run found a stale answer in the web tier.** `meta=siteinfo` asked for alone is kept by the web tier for a minute without asking, as what no purge changes, and that held for the reduced answer a private tenant gives an outsider too. With these sections the run through the web tier is long enough for the kept answer to be that one when the `cache` section makes the tenant public again, and its site then told a reader without credentials that the tenant's pages did not exist, while the API served them. Nothing leaked; a wiki made public stayed shut for up to a minute. The reduced answer is now revalidated ([0057](../decisions/0057-web-tier.md) A25; `a_private_tenant_is_absent_for_outsiders`). The other direction is open: after a tenant is made private, or an `Interface` page restricted, the web tier draws its frame from the public answer for up to a minute, the wiki's namespaces and interface overrides with it (0057 Q7). No section probes that, since the battery's needles are in content and the frame carries none of them.

**What still has no probe.** Nothing served writes a `read` restriction on a graph: the route refuses the kind and the command refuses the record, and the in-process tests write `view.acl` themselves. So the stream, the interface messages and the tlog under a restricted graph are not exercised against a real server; each of those sections checks that the restriction is still refused, and that check fails on the day it is not. An owed probe is no finding while it leaks and becomes one when it stops, so neither list can outlive its reason.

## 9. Where each finding stands

*Closed by* names the section of [0118](../decisions/0118-enforcement-below-the-handler.md) that removes the finding's cause once built, or the open question it waits on. *Fixed* is the point fix made where the finding is, ahead of that work: blank means none yet.

**Twenty-one findings were fixed where they were, on 2026-12-08, and each was reproduced first.** Every row marked *Fixed* has a case in `crates/triplespace-server/tests/moderation.rs` (`a_restriction_reaches_labels_lookups_counts_and_the_routes_with_no_target` for the reads, `a_write_meets_the_restriction_on_what_it_writes_to` for the writes; the namespace of a foreign ID has a unit test in `acl_read.rs`), and each case was run with its fix taken out and seen to fail, then with it and seen to pass. Those findings are therefore demonstrated, whatever their mark in §6 and §7; the rest are still as marked there. Three fixes were made in the layer below the handlers and so cover callers the audit did not list: the namespace of an entity ID, a thread's home in `page_chain`, and a thread under a deleted home in the page lookups.

**Five more were decided and built the same day**, each with a case that fails without its fix: a job's row has a public form, with its parameters and errors for its actor and `ts-viewrejects` (R3; 0118 A5, A9; `batches.rs`); a suppression withdraws the dumps that could hold its target (R6; 0118 A6, A8; `a_suppression_withdraws_the_dumps_taken_before_it`); a member under a `read` restriction leaves its identity cluster (R13, R21; 0118 A7, A10; `sources.rs`); a new entity needs `createpage` as well as `edit` (W6; 0016 A54, A56) and adding a member to a set needs `protect` on the member (W11; 0016 A55; both in `a_create_and_a_set_ask_for_what_they_take`). Four of the entries named (0118 A8, A9, A10; 0016 A56) are calls made while building and wait for confirmation, with a fifth the creation check forced: a key issued with the `editentity` grant alone no longer creates entities, and takes `createeditmovepage` as well (0024 A29). All five are in `docs/decisions/OPEN.md`. Building the cluster rule found a fault that was not an access-control one: a source's entity named by a local link took its entity type from its ID when resolved outside a cluster, and dropped out of search; it is fixed with it.

**Three more were fixed on 2026-12-09** (SCA-696), each reproduced first and each with a case that was run without its fix and seen to fail. A thread leaves out a listing on a talk page its reader may not read, and an imported post whose author is hidden from the reader carries none of the fields made of the author's name, its DiscussionTools name and ID among them, with the IDs of a reply to it (R16; `a_thread_names_no_listing_and_no_imported_author_hidden_from_its_reader`; the second is a call made while building, 0090 A15, in `docs/decisions/OPEN.md`). Both REST diffs give a revision by an account whose name is hidden with `actor` null and `userhidden`, as the change lists do, and a thread addressed to such an account by its name is answered as one addressed to a name nobody holds (the rest of R18; `a_hidden_account_is_not_named_by_a_diff_or_found_by_its_name`). R19 was real: a record a load wrote into a tenant's entity source has no activity row, and `GET /record` and an export bundle gave it whole while its entity was confidential. The bundle reader now decides such a record by the target its header names (`a_loaded_record_follows_its_entity` in `sources.rs`, for the route and for a bundle of the whole partition). Left of R19: the attestation of a load's records where the name of the account that ran the load is hidden, which would name every record of the load. The marker test's fixtures gained a thread listed on a confidential talk page and an imported post signed by the hidden account; with the thread fix taken out it finds both, in `GET /thread/{id}`, `prop=revisions` and `generator=allpages`. The rest of R18 and R19 answer in keys, statuses and record parts, which carry no token, so they stay with their cases.

**The one viewer was built on 2026-12-10** (SCA-691; 0118 §3, A19), and with it the six disagreements of §4, R20 and the rest of R7, each reproduced first. The chain and its index are now built from one statement of what encloses what (`acl_read.rs`), and `the_chain_and_its_index_agree_on_every_target_of_the_battery` holds them to each other: every page, thread and entity the marker test's fixtures make, with a target for each case of §4, decided both ways for seven principals, as the restrictions were written and again under a namespace's, a graph's and the tenant's restriction as moderation and as confidential. Its first run found a seventh difference, beside the one in §4's first row: under a moderation restriction the chain answered a principal with no `read` *removed*, a notice that the target exists, and now answers *absent*. R20 was real: a loaded item with a local description was served to an anonymous reader, with the source's label, while the source's graph was the group's (`a_fused_entity_answers_to_every_graph_that_contributes`, which fails without the fix at `wbgetentities`). A thread under a deleted home was still named by `allpages`, search, backlinks, recent changes, contributions and `GET /activity`, for every reader (`a_thread_under_a_deleted_home_is_in_no_list`, likewise). Of §5: the serving graph of an entity has one derivation (`Held`), the home of a thread one predicate (`home_stands!`), and every fetch of the hidden set goes through the viewer and L0's memo. The twelve calls made while building are 0118 A19, unconfirmed, with two questions it opened (Q14, Q15), in `docs/decisions/OPEN.md`. Of the omissions §4 lists as shared, `confidential_talk` is honoured by both; `statement` and `property` targets are still 0118 Q13.

**The query layer was closed for the API crates on 2026-12-11** (SCA-690; 0118 §4, A20). `triplespace-api-action` and `triplespace-api-rest` hold no statement on `view` or `log`; each is a function of `triplespace_projections::queries`, and `cargo xtask sql` fails in CI on a new one, with `xtask/sql-remaining.toml` listing the 164 table names in 55 files that the other crates still hold. Of §5's rows: the page-visible predicate is `page_visible!`, in every list and in the reports' and statistics' builds; the entity-visible predicate is `queries::entities::readable`, and the lookup by identifier behind `GET /resolve` gained the graph test by using it; the serving graph is `Held` (0118 A19); a hidden name is `acl_read::hidden_actors` at every site but the addressing projection's, which is left; "tenant readable by this reader" is `acl_read::tenant_readable` at its four sites; a revision ID is one statement and a redirect one function. Of the ten sites that fetched the hidden set without the L0 memo, nine read it through the viewer; a bundle's is left, since the memo lives in `triplespace-api-action`. The marker test and the attack battery were run before and after. What §4 asks and this does not do: the handlers still hold a database connection, which they pass to the functions.

**What is not fixed** waits on 0118's layers; no finding waits on a decision since 2026-12-09, when James settled the update stream after a namespace's or a graph's restriction (0118 A11), dumps written before an erasure (A13), a restriction that expires (A14), and what a report says of a confidential target (0056 A35), none of them built. On the read side: the update stream after a namespace's or a graph's restriction (the rest of R5), notifications (R17) and cache tags (R22). On the write side: the check outside the transaction (W1), job inverses and job authority (W3, W4) and the inconsistencies of W13.

| Finding | Closed by | Fixed |
|---|---|---|
| §4, the six disagreements | 0118 §3, A19 | Fixed (2026-12-10), with `confidential_talk`; the two forms are held to each other by the agreement test |
| §4, `entity_namespace` and a provider code | 0118 §3 | Fixed; unit test |
| R1 labels of hidden entities in renders | 0118 §4 | Fixed |
| R2 `meta=allmessages` | 0118 §2, §4 | Fixed |
| R3 `/jobs` shows every job | 0118 A5, A9 | Fixed |
| R4 routes with no private-tenant check | 0118 §2 | Fixed for `/jobs`, `/entity-sources`, the mirror route and `/updates`; `/settings` left (0118 A1) |
| R5 update stream | 0118 §8 | Fixed for a set's restriction and its members (§10); a namespace's begins a new epoch of the stream (0118 A11, A29; `updates.rs`, `updates_shared.rs`), and a graph's would by the same code, which no route writes yet (09 §4.6). Read again on 2026-12-30 |
| R6 dumps on disk | 0118 A6, A8, A13, A18 | Fixed for a suppression, and for the lifting of one, which withdrew the dumps taken under it (§8); an erasure is decided (A13) and not built |
| R7 threads under a deleted home | 0118 §3, A19 | Fixed: at lookups by title and page ID, and in every list (2026-12-10) |
| R8 `revids=`/`pageids=` | 0118 §4 | Fixed |
| R9 `action=compare` error codes | 0118 §4 | Fixed |
| R10 redirect to a hidden page | 0118 §4 | Fixed |
| R11 reserved titles' protection | 0118 §4 | Fixed |
| R12 `/resolve`, `/suggest` and graphs | 0118 §4 | Fixed |
| R13 `/labels` | 0118 §4, A7, A10 | Fixed |
| R14 statistics and reports | 0118 §4, §8 | Fixed for entity types and the `local` graph, and for DoubleRedirects (§10); stored rows awaiting the worker are not read while a restriction's work waits (0047 A49; 0126 A51, A80; `reports.rs`). Read again on 2026-12-30; `WantedPages` and `BrokenRedirects` leave out a reference to a confidential page, which 0056 A35 decides and nothing builds yet |
| R15 `list=protectedsets` | 0118 §2 | Fixed |
| R16 thread listings, `importedFrom` | 0118 §4; 0090 A15 | Fixed (2026-12-09) |
| R17 notifications | 0118 §4, §8; 0021 A29 | Fixed for the list's pages and continuation (2026-12-10, §8); an item about anything but a page or a thread is not checked again, and a set's or a namespace's restriction deletes no row |
| R18 `list=blocks`, REST diffs, `actor_by_name` | 0118 §4 | Fixed: the blocker's name and a block's reason in the log (M3, §10); the REST diffs and the lookup by name (2026-12-09) |
| R19 `/record` and bundles fail open | 0118 §4, A15 | Fixed (2026-12-09) for a record's target; a load's attestation under a hidden account not |
| R20 a fused entity checks one graph | 0118 §3, A19 | Fixed (2026-12-10); a list and a cluster the shared view decides is 0118 Q15 |
| R21 composition is ACL-unaware | 0118 A7, A10 | Fixed |
| R22 cache tags | none; bounded staleness | |
| W1 no check inside the transaction | 0118 §5 | |
| W2 thread creation on a restricted home | 0118 §5 | Fixed |
| W3 job inverses | 0118 §5, §6 | |
| W4 jobs drop credential narrowing | 0118 §6 | |
| W5 change tags | none; a point fix | Fixed (0030 A14) |
| W6 entity creation and `createpage` | 0016 A54, A56 | Fixed |
| W7 `action=edit` answers before the check | 0118 §5 | Fixed |
| W8 `action=move` | 0118 §5 | Fixed |
| W9 moderation on threads | 0118 §3, §5 | Fixed, in `page_chain` |
| W10 `revisiondelete` discards a refusal | 0118 §5 | Fixed |
| W11 scoped rights through sets | 0016 A55 | Fixed |
| W12 `protect` on a free title, `deletetalk` | 0118 §5 | Fixed (0023 A24) |
| W13 fail-closed inconsistencies | 0118 §5 | |
| W14 REST post edit | 0118 §5 | Fixed |

## 10. What the marker test found

The marker test ([09](../architecture/09-security-and-moderation.md) §9.8 rule 4; `crates/triplespace-server/tests/moderation/marker.rs`) was built the same day, after the fixes of §9. It requests every operation the server serves, 89 reads and every write, in about 18,000 requests, as three readers who may not read its fixtures, and looks for the fixtures' tokens in the answers. On its first runs it found four things the reading above had not:

| Finding | What | Stands |
|---|---|---|
| M1 | `action=query&prop=info&inprop=protection` on the title of an entity that is missing, or that its reader may not read, panicked the handler: a missing entity's entry has no `ns`, and the code indexed it. Any reader could send it. | Fixed |
| M2 | `action=edit` with the `pageid` of a page its caller may not read refused with `ts-restricted-title` and named the title: a page ID gave its title, a confidential thread's subject among them. | Fixed (0023 A25) |
| M3 | The log event of a block on an account whose name is hidden named nobody and still gave the block's reason, in `list=logevents`, `list=recentchanges` and `GET /activity`, to every reader. `list=blocks` withholds the whole block, because its reason describes the person. This is the block's reason of R18. | Fixed: an event about a hidden account is shown without its comment (0023 A26) |
| M4 | `GET /entity/{id}/changes/{partition}/{offset}` answered 500 where the record at the position is a log event about the entity (a protection) and no change set. Not a leak. | Fixed: 404 `change-not-found`, as for any record that is not a change set of the entity |

With the fix of R1 taken out, the test finds R1 again with no case written for it, and with the fix of M2, M3 or M4 taken out it finds that one. Its lists of known leaks and known errors are empty.

**What the test covers.** Of the 89 reads, 41 are live: a reader inside the group is answered with a token by them, so an outsider's clean answer means something. 45 return no text of a target to anyone: the caller's own account, an ACL, a hash, settings, and the two stored public forms, the reports and the update stream, which are kept as an anonymous reader is sent them, so a reader inside the group is sent no more there. 3 could and are not reached by the fixtures, and are the test's gaps: the mirror, since no provider is mirrored, and two routes that answer in IDs. The lists are in the test, with the reason for each, and the test fails when one of them is out of date.

**Filling the gaps found two leaks** (2026-12-08, later the same day). The first run left 16 reads unreached. The fixtures now run two exports as jobs, deliver notifications about a confidential thread, delete a confidential page, turn the update stream on before anything is written, resume the activity stream from before its first event, run the worker between writing an item and restricting it, and put a confidential redirect behind an open one. Two reads then sent a token to every outsider, and both are fixed: `DoubleRedirects` gave where a confidential redirect leads (the rest of R14's report rows; `PJ/reports.rs`), and the update stream kept the triples of an item made confidential by the set it was put in (R5 for sets: a set's restriction and a change to its members now queue the member entities for the stream, as an entity's own restriction does; `PJ/actors.rs`, `PJ/moderation.rs`). A namespace's or a graph's restriction still queues nothing for the stream.

**The last three reads were reached on 2026-12-10** (SCA-695), and none of them leaks. The test now looks for IDs as it looks for tokens ([0118](../decisions/0118-enforcement-below-the-handler.md) A17): the fixtures' items and pages are numbered from floors that no other number in an answer comes near, and the ID of a confidential one that no open content names is looked for in every answer, whole. Two confidential items refer to an open one, a confidential page is in the main namespace, and an entity source is loaded with a confidential item in it. Of the 89 reads, 45 are now live and 44 are quiet; none is unfilled.

- `GET /entity/{id}/referrers` and `GET /resolve` are live, and answer an outsider with no confidential ID. With the referrers' filter taken out, the test reports both confidential items in the open item's referrers, the one restricted itself and the one a set restricts.
- `GET /provider/{code}/mirror` is quiet: it answers in settings, positions and sizes. A size counts every entity the mirror holds, a confidential one among them, the same number for every reader. Whether it should is [0070](../decisions/0070-shallow-entity-mirroring.md) Q8; nothing was changed.
- `GET /entity/{id}/provenance` and `GET /purges`, listed as quiet until now, are live: the first gives an entity's page ID and the second names targets by ID in its cache tags, each to a reader inside the group only.
- The update stream names an entity in the delta that withdraws it, to every reader, when the entity becomes confidential after the stream held its triples. That is the stream's work, and the test lists it as a read that names an entity by design and looks there for tokens alone.
- The ID check found one thing it was not built for. A thread on an open page that is also listed on a confidential page keeps a `thread/attach` event and a revision that name that page, and its talk page, by page ID, in recent changes, the thread's history, contributions, the logs and the activity stream, for every reader. This is R16 again without the title. [09](../architecture/09-security-and-moderation.md) §5.3 lets a readable thing show its reference to a restricted one, so the test leaves that page's ID out of what it looks for, and whether an attachment is such a reference is [0056](../decisions/0056-security-model.md) Q8. Not fixed.

**What it cannot see.** It sees text and IDs. A status, an error code or a count that differs for a hidden target and for one that is not there carries neither, so the findings of §6 and §7 that are of that kind (R9, R10, W7, W8) stay with the cases written for them. It now sends the requests of R8 (a page ID and a revision ID of a confidential item, with the item's ID looked for in the answer); that it would find R8 again was not tried by taking R8's fix out.
