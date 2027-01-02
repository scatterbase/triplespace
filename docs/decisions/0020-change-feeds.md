# 0020. Change feeds: recent changes, related changes and watchlists

- **Status:** Proposed
- **Date:** 2026-09-27
- **Updated:** 2027-01-02 (A28)
- **Author:** James Hare / Claude Fable
- **Uses:** [0002](0002-source-graphs-and-mass-ingest.md), [0004](0004-identity-clusters-and-equivalence.md), [0006](0006-log-integrity-and-erasure.md), [0011](0011-logs.md), [0018](0018-tenants.md), [0022](0022-federation.md)

## Context

MediaWiki has four features that list changes: page history, recent changes, related changes (`Special:RecentChangesLinked`) and the watchlist. It implements them with three tables and two joins: history reads `revision`, recent changes reads `recentchanges`, related changes joins `recentchanges` to `pagelinks`, and the watchlist joins it to `watchlist`. They are one feature with four target sets.

Triplespace has already folded the tables. [0012](0012-api-requirements.md) §3 gave history, recent changes, contributions and the log one row shape; [0013](0013-postgres-storage.md) §5 made `view.activity` one table, indexed by time, actor and target; [0010](0010-site-ui.md) §5 defined a history as every record keyed to a target or a member of its cluster. What is left is to name the abstraction, add the two target sets that do not exist yet, and answer the two questions the earlier ADRs left open: how watchlists work, and whether a watch on a mirrored entity covers its syncs ([0010](0010-site-ui.md)); and whether there is a change feed for downstream consumers ([0012](0012-api-requirements.md)). [0019](0019-discussions.md) §8 also promised that watching a talk page covers its threads.

One constraint is fixed by James: **whether a user is watching something is private and is not part of the graph.** It is not a record in any partition, logged or otherwise.

## Decision

### 1. A feed is activity rows filtered by a target set

*Current text: [16](../architecture/16-logs-feeds-and-notifications.md) §4.1.*

### 2. Target sets

*Current text: [16](../architecture/16-logs-feeds-and-notifications.md) §4.2.*

### 3. The watch set is private state, not records (extends 0007 §8, 0013 §4)

*Current text: [16](../architecture/16-logs-feeds-and-notifications.md) §4.3.*

### 4. Delivery: page, Atom, stream (settles 0012 Q6)

*Current text: [16](../architecture/16-logs-feeds-and-notifications.md) §4.4.*

### 5. API (extends 0012 §4 and §5)

*Current text: [18](../architecture/18-api.md) §2.3, §3.1, §3.2.*

### 6. Storage and cost (extends 0013 §5)

*Current text: [03](../architecture/03-storage-caches-and-search.md) §4.6.*

### 7. Permissions (extends 0016 §2)

*Current text: [09](../architecture/09-security-and-moderation.md) §2.2, §8.2.*

### 8. Crates

*Current text: [22](../architecture/22-crates-and-stack.md) §2.1.*

## Consequences

- ~~**One query path.** History, recent changes, related changes, the watchlist, contributions and the downstream stream are one code path over one table with one row shape, and they cannot disagree about what a change is or who may see it.~~ *A mirrored entity's history and its sync rows in a watchlist are read from `view.entity_history`, not `view.activity`, and the stream is ordered by commit where a page is ordered by source time (A15, A16).*
- **A watch is a private filter, never data.** Nobody, including the instance's own graph, records who watches what. The price is that the watch set is not rebuildable from the log and does not follow a tenant when it moves.
- **Watching a mirrored entity includes its upstream changes,** by default, which is the answer 0010 was waiting for.
- **No watcher counts,** which MediaWiki tools occasionally use to gauge attention. Here attention is private.
- **The downstream feed exists without a new model**, and it carries erasures, so a consumer can be as faithful to this instance as this instance is to Wikidata.
- **Related changes for entities are new territory.** MediaWiki's are link-based; here the outward relation is the statement graph, which is what a Wikibase editor actually means by "related".

## Open questions

- **Q1. Notifications.** *Settled by [0021](0021-notifications.md), which adds a `notify` flag to `private.watch`.*
- **Q2. Patrolling.** *Settled by [0023](0023-moderation.md) §6.*
- **Q3. Preferences.** *Settled by [0027](0027-preferences-and-portability.md) §1.*
- **Q4. Provider-to-tenant sync over the stream.** *Settled by [0028](0028-tenancy-policy.md) §5 and [0022](0022-federation.md) §2.*
- **Q5. Rate limits.** *Settled by [0024](0024-subsidiary-accounts.md) §5 and [0027](0027-preferences-and-portability.md) §1.*
- **Q6. Watching a namespace or a query.** Dynamic watch sets defined by a SPARQL query or a search, as some wikis have wanted.
- **Q7. Related changes for keyed types.** Whether a domain's related set is its DNS parents and children ([0009](0009-keyed-entity-types-and-domain.md)).

## References

- [Help:Watchlist](https://www.mediawiki.org/wiki/Help:Watchlist), [Help:Watchlist expiry](https://www.mediawiki.org/wiki/Help:Watchlist_expiry) and [Help:Related changes](https://www.mediawiki.org/wiki/Help:Related_changes)
- [API:Watchlist](https://www.mediawiki.org/wiki/API:Watchlist), [API:Watch](https://www.mediawiki.org/wiki/API:Watch) and [API:Watchlistraw](https://www.mediawiki.org/wiki/API:Watchlistraw)
- [Manual:Watchlist table](https://www.mediawiki.org/wiki/Manual:Watchlist_table)
- [Wikimedia EventStreams](https://wikitech.wikimedia.org/wiki/Event_Platform/EventStreams)
- [Server-sent events](https://html.spec.whatwg.org/multipage/server-sent-events.html) and [Atom (RFC 4287)](https://www.rfc-editor.org/rfc/rfc4287)

## Amendment log

### A1. Crate table

- **Date:** 2026-09-27
- **Source:** 0005 §2
- **Change:** supersedes §8
- **Summary:** 0005 §2 is the one crate table CI checks, and carries every change this section listed (0005 A16).

Replaced text: §8 of this ADR.

### A2. Notifications

- **Date:** 2026-09-27
- **Source:** 0021 §2, §7
- **Change:** extends §3, §5
- **Summary:** `private.watch` gains `notify`, which delivers a watched target's changes as notifications; `uiprop=hasmsg` is defined there. The SQL had been given the column in place. This settled Q1.

### A3. Patrolling

- **Date:** 2026-09-27
- **Source:** 0023 §6
- **Change:** extends §1
- **Summary:** A `patrolled` filter on every feed. This settled Q2.

### A4. Rate limits

- **Date:** 2026-09-27
- **Source:** 0024 §5
- **Change:** amends §7
- **Summary:** Streams and Atom fetches are rate-limited in the `stream` and `atom` classes. This settled the rate-limit half of Q5.

Replaced text: §7 of this ADR.

### A5. Preferences and portability

- **Date:** 2026-09-27
- **Source:** 0027 §1, §3–4
- **Change:** amends §3
- **Summary:** The four auto-watch flags move into the preference store, with `autowatch.notify`; the watch set is portable in the user data bundle and the private extract of a move; the period window is the `feeds.period` preference. This settled Q3 and the period half of Q5.

Replaced text: §3 of this ADR.

### A6. Farm-wide feeds and the stream across instances

- **Date:** 2026-09-27
- **Source:** 0028 §5, §9
- **Change:** extends §2, §5; amends §4
- **Summary:** An all-tenants target set, served at the farm base under `feeds.farm_wide`. Cross-instance provider-to-tenant sync follows the stream, filtered to `source = local` and verified (0022 §2); same-instance reading is direct. This settled Q4.

Replaced text: §4 of this ADR.

### A7. The filter log is a feed

- **Date:** 2026-09-27
- **Source:** 0030 §6
- **Change:** extends §2
- **Summary:** Filter hits are a target set, delivered as a page, Atom or stream like any feed.

### A8. The SPARQL Update stream

- **Date:** 2026-09-27
- **Source:** 0032 §6
- **Change:** extends §4
- **Summary:** The activity stream is for consumers of change sets and events. A triplestore that wants to follow the resolved view as triples uses the SPARQL Update stream, `GET /updates/stream`, which shares this route's transport and `Last-Event-ID` discipline and carries `DELETE DATA`/`INSERT DATA` bodies instead of activity rows.

### A9. Boards

- **Date:** 2026-10-01
- **Source:** 0049 §7
- **Change:** amends §2
- **Summary:** A talk page's one-target set includes every thread attached to it, home or listing, and a board's is the board and its threads. A thread that is listed or detached joins or leaves the set at query time, as a moved one does.

Replaced text: §2 of this ADR.

### A10. Converted to the 0050 format

- **Date:** 2026-10-01
- **Source:** 0050 §13
- **Change:** consolidates §1–8
- **Summary:** A1–A9 were folded into the Decision. The open questions were numbered. No decision changed. Before this, A8 and A9 were blockquotes, A2's column had been added in place, and the other entries were recorded in the header, the open questions or other ADRs. The file before conversion is commit `0b26a3a`.

### A11. Scopes as target sets and watches

- **Date:** 2026-10-04
- **Source:** 0060 §7
- **Change:** extends §2, §3
- **Summary:** A Scope target set, joined against `view.scope_member` and bounded by `scopes.max_members`; `scope` and `rows` watch kinds, expanded at query time.

Replaced text: §3, in part of this ADR.

### A12. Followed talk pages

- **Date:** 2026-10-06
- **Source:** 0069 §8
- **Change:** extends §2
- **Summary:** A talk page that follows upstream includes the followed page's `put` rows in its one-target set; a foreign thread is a target of its own.

### A13. `notify` is refused on `scope` and `rows` watches

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** amends §3
- **Summary:** `notify` is refused on a `scope` or `rows` watch, with the error `ts-watch-notify-unsupported`: those watches are feed filters that expand at query time, not subscriptions to a target, so the generalization of DiscussionTools' topic subscription stops at the four target kinds that name one thing (`entity`, `page`, `thread`, `actor`). 0060 §7 says the same of its side. (PENDING E31)

Replaced text: §3 of this ADR.

### A14. Current text relocated to the architecture chapters

- **Date:** 2026-10-09
- **Source:** 0050 §14
- **Change:** relocates §1–§8

### A15. The stream's resume token is a vector of per-partition high-water marks

- **Date:** 2026-10-09
- **Source:** 0083 §7
- **Change:** amends §4; extends §1
- **Summary:** A page and a stream carry the same rows in different orders. The stream is therefore ordered by commit, and its resume token is a vector of per-partition high-water marks, `{partition: offset, …}`, since within a partition offsets are commit-ordered under the append lock; `Last-Event-ID` carries that vector, opaquely encoded, and the continuation token of a page carries the sort key, the two never interchanged. Chapter text: 16 §4.4. (REVIEW G14)

Replaced text: 16 §4.4.

### A16. A history's sync rows come from `view.entity_history`

- **Date:** 2026-10-09
- **Source:** Direct: James, design review of 2026-10-09
- **Change:** amends §2
- **Summary:** A history and a watchlist draw a mirrored entity's sync rows from `view.entity_history (tenant, canonical_id, time, partition, offset, kind, member)`, the one backing of a mirrored entity's history, written by composition; upstream log events are rows of it and never of `view.activity`. The ledger names 0013 §5, 0011 §3 and 0010 §3; the fold also changed §2's chapter text (16 §4.2), so it is logged here. (REVIEW G42)

Replaced text: 16 §4.2.

### A17. `private.watch` gains a target index for the addressing projection

- **Date:** 2026-10-09
- **Source:** Direct: James, design review of 2026-10-09
- **Change:** extends §3
- **Summary:** `private.watch` gains `CREATE INDEX watch_target ON private.watch (target_kind, target_id) WHERE notify`, which exists for one reader: the addressing projection, which for every activity row must find every account that watches the row's target, its cluster members or its paired talk page with `notify` set, without scanning across accounts; the watchlist itself is read by account through the primary key. The ledger names §6; the watch table's DDL is §3's text (16 §4.3), and §6's (03 §4.6) is unchanged. (REVIEW G47)

### A18. The watch set, built

- **Date:** 2026-10-25
- **Source:** Direct: James, design discussion of 2026-10-25
- **Change:** amends §3, §5
- **Summary:** `private.watch` is built (migration `0021_watch`), with `action=watch`, `action=setnotificationtimestamp`, `prop=info` `watched` and `notificationtimestamp`, `list=watchlist`, `list=watchlistraw`, `GET /activity?set=watchlist`, the `/watchlist` routes, the `watchlist` parameter of the writes and the site's star, **Watch for…** menu, `Special:Watchlist` and `Special:EditWatchlist`. James chose: the star plus a **Watch for…** disclosure ("Star plus a 'Watch for…' menu"), the seen marks in this round, and the Atom feed with its token, and `scope` and `rows` watches, left for later. Settled in the building, for James to confirm: a row stores its target in `view.activity`'s numbering, with a new kind, `title` (`{ns}:{title}` in the subject namespace), for a title with no page yet, which covers the page once there is one; a page the watcher may not see is watched as its title, so watching it answers as watching a page to come, and a page ID they may not see is refused as missing; what a page is watched as (an entity's page and talk page as the entity; a user page, user talk page and a thread homed there as the user; a talk page as its subject); `seen` is the newest change seen, a change being unseen when newer than `seen` or the watch's addition and not the holder's own, and visiting a watched page marks it seen; `setnotificationtimestamp` only moves `seen` to now; `wlallrev` off shows a page's newest change within each page of results; the `watchlist` parameter applies to `action=edit`, Wikibase's writes and the thread routes (body fields `watchlist`, `watchlistexpiry`), not yet to `action=move`; `action=watch` takes Triplespace's `tsnotify`, and `prop=info` reports `ts-notify`. Chapter text: 16 §4.3; 18 §2.3, §2.4, §3.2.

Replaced text: 16 §4.3.

Replaced text: 18 §2.3, §2.4, §3.2.

### A19. A deleted target's changes leave the lists

- **Date:** 2026-11-05
- **Source:** Direct: James, design discussion of 2026-11-05
- **Change:** extends §1
- **Summary:** Per MediaWiki, a deleted page does not appear in recent changes. The everything, actor and watched sets (recent changes, contributions, watchlists) leave out the `edit`, `sync` and `erased` rows of a page, thread or local entity that is deleted now, for every viewer, the deletion group included; its log events, the deletion's among them, stay. One-target and talk-page histories keep the rows, for `prop=deletedrevisions` and the deletion group. The test is made at read time, so an undeletion brings the rows back. Found as a bug: an adopted page, deleted, still showed in recent changes.

### A20. There is no `action=unwatch`

- **Date:** 2026-11-09
- **Source:** Direct: Claude, while checking the module catalogue against the code, 2026-11-09; unconfirmed
- **Change:** corrects §5
- **Summary:** The module catalogue named `action=unwatch` beside `action=watch`; MediaWiki has no such module (mediawiki-compat.md lists `watch` alone), and unwatching is `action=watch` with `unwatch`, which is served. The row now names `action=watch` only. Chapter text: 18 §2.3 (`action-api.toml`).

Replaced text: 18 §2.3, `action-api.toml`.

### A21. A feed filters by what an entity edit changed

- **Date:** 2026-11-09
- **Source:** Direct: James, design discussion of 2026-11-09
- **Change:** extends §1
- **Summary:** `GET /activity` and the history routes take `changed`: the parts a local change set touched, `labels`, `descriptions`, `aliases`, `sitelinks`, `claims`, `statements`, `references` or `qualifiers`, each optionally with a language, site or property after a colon, several with `|` as alternatives. It is matched against the row's stored summary arguments, so a row that records none matches nothing, and a removed statement, recorded by its ID, is not found by property. James approved the parameter as an API change made for the history's filter panel (0010 A56). The feed's tag filter, already served, is named in the chapter. Chapter text: 16 §4.1.

### A22. An entity's history reads its cluster when it is read

- **Date:** 2026-12-04
- **Source:** Direct: Claude, while building the cluster expansion of an entity's history (SCA-408), 2026-12-04; unconfirmed
- **Change:** extends §2
- **Summary:** Until composition writes `view.entity_history`, `GET /entity/{id}/history` serves the one-target set of an entity from `view.activity`: the rows keyed to the entity or to any other member of its identity cluster, the members read from `cluster_member` when the history is read, so a link made or broken changes the next read and nothing is stored per history. Each row's target is the member its record is keyed to; the response names the entity asked for and not the other members, since only the rows pass the viewer's restrictions. Like a single target's history it keeps a deleted member's rows. `GET /activity?target=entity:{id}` stays the one entity's rows. On the History tab a row keyed to another member carries a chip naming that member and has no compare buttons, a diff being within one entity's revisions. Chapter text: 16 §4.2.

### A23. The activity stream as built, and the Live updates switch

- **Date:** 2026-12-04
- **Source:** Direct: Claude, while building `GET /activity/stream` and the Live updates switch (SCA-408), 2026-12-04; unconfirmed
- **Change:** extends §4
- **Summary:** `GET /activity/stream` takes `GET /activity`'s parameters less `dir`, `limit` and `continue`, which it refuses. It opens with a `ready` event and then sends one `change` event per activity row written from then on, the event's data being the row as `GET /activity` gives it, in commit order within each partition and in no promised order between partitions. Every event's ID is the vector of marks as JSON, `{"partition": offset, …}`, naming every partition the tenant reads; `Last-Event-ID`, or `from` for a client that cannot set the header, resumes after it, and a partition the vector does not name is read from its start. The marks pass the rows a feed's filters leave out, so a narrow stream does not read them again. The route reads `view.activity` once a second and holds no database connection between reads. What the caller may read, and the members of a watchlist, are those of the moment it subscribed; a change of either needs a new subscription. A change to a row already sent (its erasure, a visibility change) is not sent again as that row, though the log event that records it is a row and is sent; record bodies for a consumer tenant are not carried yet. The Live updates switch is Codex's ToggleSwitch in its CSS-only form, shown by the site's script on the first page of `Special:RecentChanges`, `Special:NewPages`, `Special:Log`, `Special:Contributions` and `Special:Watchlist`; switched on, it subscribes to the page's own feed as a stream and, when a change arrives, reads the page again and puts the server's rows in place of the old, so a reader loads no Vue for it. History tabs and later pages of a feed have no switch. Chapter text: 16 §4.4; 19 §5.3.

Replaced text: 19 §5.3.

### A24. An open stream sends no row of a target restricted after it was opened

- **Date:** 2026-12-06
- **Source:** Direct: James, design discussion of 2026-12-06
- **Change:** amends §4
- **Summary:** 09 §5.3 holds for a stream that is already open: no row of a target the caller may not read is sent, whenever the restriction was written. A23 had fixed what the caller may read at the moment it subscribed, and the route computed the hidden set once, so a stream opened while a page was public went on carrying its rows after it became confidential, the `protect/protect` event naming it included; a test written for the missing case found it, and James ruled that 09 §5.3 is the one that holds. The route now reads what is hidden from the caller again whenever something has been written since its last read, and reads the rows again where that has changed. The caller's groups and a watchlist's members stay those of the subscription, as A23 says. Chapter text: 16 §4.4.

Replaced text: 16 §4.4.

### A25. An open stream follows its caller's groups

- **Date:** 2026-12-06
- **Source:** Direct: James, design discussion of 2026-12-06
- **Change:** amends §4
- **Summary:** What a stream's caller may read is its groups' as they stand, not as they stood when it subscribed: a caller removed from a group is sent nothing more that only the group may read, on a stream it already holds. A23 and A24 had left the caller's groups those of the subscription, so removal from a group took effect everywhere but on an open stream, for as long as its holder kept the connection. Whenever something has been written since its last read, the route resolves the caller again from the session or key it subscribed with; a caller that is no longer the account that subscribed, or may no longer read, ends the stream. Nothing more is asked of a stream nothing is written under. A watchlist's members stay those of the subscription. Chapter text: 16 §4.4.

Replaced text: 16 §4.4.

### A26. A history asked for by its target alone keeps a deleted target's changes only for the deletion group

- **Date:** 2026-12-29
- **Source:** Direct: Claude, while building the completion of 0126, 2026-12-29; unconfirmed
- **Change:** amends §1
- **Summary:** `GET /activity?target=` leaves out the change rows of a deleted page or entity for a caller without `deletedhistory`, as a list does, and keeps its log events. A19 had every single target's history keep the rows, because `prop=deletedrevisions` and the deletion group read them there, and the routes of a page's and an entity's own history refuse a deleted one first; the feed's own route takes a target in its query and has no such gate, so it answered everyone with a deleted page's revisions' rows, their summaries and authors among them. The hiding battery's test of a deleted page found it (0126 A46). A call of Claude's: the rows are left out by a filter of the feed (`live_only`), set by the route from the caller's right, where the alternative was a gate on the route that answers a deleted target as gone, which would also have withheld the deletion's own public event. A caller with the right, and every other reader of a single target's history, is answered as before. Replaced text: 16 §4.1.

### A27. A row whose user is hidden is no account's in a feed

- **Date:** 2026-12-29
- **Source:** Direct: Claude, while building the completion of 0126, 2026-12-29; unconfirmed
- **Change:** amends §1
- **Summary:** A feed asked for by its actor, as its target set (contributions) or as its actor filter (`rcuser`, `GET /activity?actor=`), leaves out a row whose record's user is hidden, and a feed that leaves an account's rows out (`rcexcludeuser`, `exclude_actor`, the reader's own exclusion) keeps such a row. §1 had contributions as the actor filter over the everything set with nothing said of a hidden user, and the filter compared the row's stored actor key, so `list=usercontribs` of an account listed, to everyone, a revision whose user `action=revisiondelete` had hidden: the row showed no actor, and the list it was in said whose it was. The hiding battery's test of a record's parts found it (0126 A46). Two calls of Claude's: the rule is the same for every viewer, the group the hiding leaves the user to included, because the feed's rows already withhold a hidden user from every viewer and a list that held the row for some would have to say so in a way the row does not; and the exclusion keeps the row, where leaving it out would say whose it is by its absence, as a hidden account's exclusion is run with nothing left out (0128 A13). The account itself no longer sees such a revision among its own contributions. `prop=revisions` with `rvuser` goes through the same filter and was found to list nothing before or after, since it passes the name where the filter takes a key; that is not changed here. Replaced text: 16 §4.1.

### A28. A watch of an item covers what it was merged into

- **Date:** 2027-01-02
- **Source:** Direct: Claude, while building `wbmergeitems` and `wbcreateredirect` (James: "Start on wbcreateredirect and wbmergeitems next"), 2027-01-02; unconfirmed
- **Change:** extends §3
- **Summary:** A watch of an entity that a redirect retired covers the entity it stands for, found when the watchlist is read. 16 §4.3 said that a merge never loses a watch, and nothing expanded one. Wikibase copies the source's watchers to the target when it merges; that was built first and taken out, since a copy outlives a merge that is taken back and the chapter had chosen the read. The target is not shown as watched itself (`prop=info`, the star), because no watch is of it. Not built: the same for the notifications of a watch with `notify`, and the other members of a cluster. Chapter text: 16 §4.3.
