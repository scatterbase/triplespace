# 0056. The security model

- **Status:** Proposed
- **Date:** 2026-10-01
- **Updated:** 2027-01-01 (A36)
- **Author:** James Hare / Claude Fable
- **Uses:** [0006](0006-log-integrity-and-erasure.md), [0007](0007-actor-identity.md), [0010](0010-site-ui.md), [0011](0011-logs.md), [0015](0015-record-format-and-partition-registry.md), [0019](0019-discussions.md), [0020](0020-change-feeds.md), [0022](0022-federation.md), [0024](0024-subsidiary-accounts.md), [0025](0025-oauth-server.md), [0030](0030-edit-filters.md), [0032](0032-sparql-update-stream.md), [0039](0039-files-and-media.md), [0040](0040-instance-prerogatives.md), [0045](0045-table-content-model.md), [0046](0046-primary-tenant.md), [0047](0047-special-pages.md), [0049](0049-boards.md), [0052](0052-page-repositories-and-title-inheritance.md), [0053](0053-mirrored-pages.md), [0054](0054-forking-a-mirrored-page.md), [MediaWiki API contract](../api/mediawiki-compat.md)

## Context

**MediaWiki's model is all or nothing.** `$wgGroupPermissions['*']['read']` decides whether anonymous readers see the wiki; `$wgWhitelistRead` names the pages they may see anyway, such as the main page and the login page. There is no finer grain in core. Extensions that add one (Lockdown, AccessControl, ApprovedRevs, the many "page security" extensions) restrict the page view and are then bypassed by everything else that reads a page: `action=raw`, `Special:Export`, the API, the search index, diffs, revision histories, recent changes and the Atom feeds, transclusion (`{{:Private page}}`), `Special:WhatLinksHere`, category listings, `Special:Random`, the parser cache, and a reverse proxy that cached the page before it was restricted. MediaWiki's own manual says so: *"MediaWiki is not designed to be a CMS, or to protect sensitive data"*, and lists these holes under "Security issues with authorization extensions". The architecture reads pages in many places and checks permissions in one, so an extension can only chase the readers.

**Triplespace already decided the opposite shape**, piece by piece, without naming it:

- Every permission decision is a function of records, and **ACLs restrict `read`** as well as write permissions, with conjunctive evaluation over enclosure ([0016](0016-permissions-and-access-control.md) §4). Deletion, hiding, suppression and username-hiding are `read` ACLs ([0023](0023-moderation.md) §1), and "a `read` ACL on a namespace makes it private" (0023 §2).
- **Every response is redacted for its viewer** ([0012](0012-api-requirements.md) §1, §8), there is a privacy test with a case for each kind of leak, and it is backed by database grants: the public role cannot read `private` ([0013](0013-postgres-storage.md) §4).
- **Shared caches hold only the public form**, and the search index holds only public data ([0014](0014-caches-and-search.md) §1, §7). The SPARQL Update stream and the dumps carry the public form ([0032](0032-sparql-update-stream.md) §1).
- **A tenant is a wiki with its own partitions, users and configuration** ([0018](0018-tenants.md) §1–4); nothing crosses a tenant boundary unless the tenancy policy says so ([0028](0028-tenancy-policy.md) §1), file storage is separate per tenant by default so that one tenant cannot observe another's uploads ([0039](0039-files-and-media.md) §4), and a "private tenant" is mentioned as one whose partitions carry the `private` export policy (0018 §5).
- The instance acts on a tenant's data only through recorded, signed **instance acts** ([0040](0040-instance-prerogatives.md) §1–3).
- A page that depends on a page a `read` ACL now covers is **re-rendered** ([0042](0042-template-expansion-and-parsoid.md) §10), and a tenant repository is read "with its ACLs evaluated as the source tenant's" ([0052](0052-page-repositories-and-title-inheritance.md) §7).

What no ADR says is the rule these are instances of, who the rule protects against whom, and what has to be true of a deployment for the rule to hold. Five gaps follow from that:

1. **There is no "private tenant".** 0018 §5 names one and nothing defines it: how a tenant becomes one, what its readers see, what leaves it.
2. **The only `read` restriction is moderation.** 0023 gives `read` ACLs to deletion and suppression, set with `delete`, `deleterevision`, `suppressrevision` and `hideuser`. A page that *exists* for a group and does not exist for everyone else, which the group edits, watches and searches, has no mechanism, and a private namespace built from a deletion-grade ACL would have no search and no feeds for its own readers.
3. **A restriction has one grain between a page and a namespace**: a page and its subpages. James asks for groupings of pages. Categories are the wrong tool: membership is content that any editor writes, so an editor could move a page out of a restricted category to expose it, or into one to hide it from review. Lockdown's category mode has exactly this flaw.
4. **Caches and search assume two viewers**, anonymous and administrator. A fifty-member private wiki would bypass every shared layer on every read and could not search itself.
5. **The deployment boundary is implicit.** Postgres `view`, OpenSearch, Valkey, the blob store and the backups all hold restricted data in the clear, and the model holds only if the server is the only thing that reads them. Nothing says so, and nothing checks.

### Direction

James's direction, from the design discussion of 2026-10-01:

- **"One concern is separation between tenants. In the most open scenario, all wikis are public wikis, with all pages being public. However, in the most closed scenario, many unrelated tenants (e.g. hosting customers) could share an instance and there should be no bleed-over between them (except preapproved global data like imported entities and mirrored wiki pages). Individual instances will want different settings."**
- **"MediaWiki's security model is all-or-nothing. You either have access to the whole wiki or you can't access anything not on the whitelist (like the main page). There are extensions that attempt to improve on this, but are ultimately limited by how easy it is to bypass MediaWiki's safeguards. Triplespace should not allow access to resources unless the requester is allowed, and this means a deployment will need to be set up a certain way to prevent bypassing the security."**
- **"Additionally, it should be possible to restrict individual pages or groupings of pages, not just a whole namespace."**

## Decision

### 1. The invariant

*Current text: [09](../architecture/09-security-and-moderation.md) §1.2, §1.3, §1.4, §3.4.*

### 2. Visibility: the `read` restrictions that enclose a target

*Current text: [09](../architecture/09-security-and-moderation.md) §5.1, §5.2.*

### 3. Two targets: the tenant and the set (extends 0016 §4; extends 0023 §2)

*Current text: [09](../architecture/09-security-and-moderation.md) §4.2, §4.4, §4.7.*

### 4. Who may restrict what (amends 0016 §2 and §4; amends 0023 §1)

*Current text: [09](../architecture/09-security-and-moderation.md) §4.5.*

### 5. Absence: what a principal outside the group sees (extends 0012 §8)

*Current text: [09](../architecture/09-security-and-moderation.md) §5.3.*

### 6. Flow: derived output inherits the visibility of its inputs (amends 0042 §3; extends 0043 §5; extends 0051 §2; amends 0028 §5)

*Current text: [09](../architecture/09-security-and-moderation.md) §5.4, §7.8.*

### 7. Caches are keyed by visibility (amends 0014 §1, §4)

*Current text: [03](../architecture/03-storage-caches-and-search.md) §9.1, §9.4, §9.6, §10.1, §12.1, §12.2.*

### 8. Search indexes restricted content, with a filter (amends 0014 §7)

*Current text: [03](../architecture/03-storage-caches-and-search.md) §11.3, §11.5, §11.6.*

### 9. Writes

*Current text: [09](../architecture/09-security-and-moderation.md) §5.5.*

### 10. The deployment boundary (extends 0033 §12)

*Current text: [20](../architecture/20-web-tier.md) §5.1, §5.3, §5.4, §5.5.*

### 11. The tenancy policy: `security.restrictions` (extends 0028 §1; settles 0028 Q2)

*Current text: [08](../architecture/08-tenants-and-instances.md) §5.1, §5.2.*

### 12. Instance acts

*Current text: [09](../architecture/09-security-and-moderation.md) §5.6.*

### 13. API and UI (extends 0012 §4; extends 0016 §7; extends 0023 §8 and §9)

*Current text: [09](../architecture/09-security-and-moderation.md) §4.7; [18](../architecture/18-api.md) §2.2, §2.3, §3.1, §3.2; [19](../architecture/19-site-ui.md) §1.3, §1.5, §2.8, §6.3, §6.11.*

### 14. Storage (extends 0013 §5.6)

*Current text: [03](../architecture/03-storage-caches-and-search.md) §4.5, §4.6, §4.14, §5, §12.2.*

### 15. The privacy test (extends 0012 §8)

*Current text: [09](../architecture/09-security-and-moderation.md) §5.8.*

### 16. Crates (amends 0005 §2)

*Current text: [22](../architecture/22-crates-and-stack.md) §2.1.*

## Alternatives considered

- **MediaWiki's model: `read` for `*`, a whitelist of titles.** Rejected by the Direction. It is also what makes every page-restriction extension bypassable: the whitelist is a second rule evaluated in one place, while reads happen in many.
- **Deny rules and per-account ACLs.** A deny would reintroduce precedence, which [0016](0016-permissions-and-access-control.md) §4 removed; a per-account entry is a group of one and costs nothing to make. Groups only.
- **A separate "private wiki" mode** instead of a `tenant` target. It would be a second evaluation path with its own leaks. Making the tenant the root of enclosure gives private tenants every rule of this ADR for free, and makes "private wiki" and "private page" the same mechanism at different grains.
- **Categories or title prefixes as groupings.** Content that editors write; §3.
- **Postgres row-level security** with the principal in a session variable, as a second line behind the server. Attractive, and nothing here forbids adding it later (Q2). Rejected as the primary mechanism: the evaluator's three axes of enclosure, expiring ACLs, group inheritance from farm accounts and L0 caching would have to be duplicated in SQL and paid for on every row; and RLS does nothing for OpenSearch, Valkey, rendered pages or the blob store, which hold the same data.
- **Encrypting restricted content per group at rest.** Rendering, search, diffs and constraint checks need plaintext; the keys would live on the same servers; and a group's membership changes, which would mean re-encrypting. The boundary is the deployment (§10), stated and checked, not a cipher.
- **One search index per group, or no indexing of restricted content.** §8.
- **403 instead of absence.** Honest and simpler to debug, and it tells every probe which titles exist. Absence (§5), with the two leaks it cannot close named.
- **Including a more restricted target into a less restricted page, rendered per viewer.** Every page would need a rendering per combination of viewer groups, the render cache would be useless, and a page's visibility could no longer be computed from the page alone. The subset rule of §6 keeps one rendering per visibility, at the cost of a red link where an editor tried to include a secret into a public page, which is the behaviour wanted.

## Consequences

- **The rule is one sentence**, §1, and every route, cache, index, stream and export has the same thing to prove. The privacy test says how (§15).
- **A public wiki changes nothing.** Empty visibility sets, `-` in every cache key, an empty `read_groups`, and no `tenant` ACL: the cost of this ADR to the open scenario is a few bytes per key.
- ~~**Hosting works with the existing presets.** `isolated` plus a `tenant` ACL per customer gives tenants that cannot see each other, cannot search each other, cannot transclude each other and cannot learn each other's titles, while all of them read Wikidata and Wikipedia. No operator superuser exists in the UI.~~ *A hosting instance needs no `tenant` ACL: the tenancy policy alone keeps tenants apart, and a `tenant` restriction is for a tenant private to the world (A15).*
- **Pages and groupings can be confidential with one mechanism.** A `read` restriction set by `protect` on a page, a set, a namespace or a tenant, evaluated conjunctively over enclosure, as every other restriction is.
- **A private wiki is a usable wiki.** Its members search it (§8), cache it (§7), watch it and are notified from it (§6). The earlier model would have given them none of those.
- **Search and Valkey join the boundary.** They now hold restricted data; a deployment that exposes either exposes the wiki, and `instance check` says so.
- **Existence is protected, with two named leaks**: a taken title and a sequence gap (§5). Anyone relying on absence should know both.
- **Includes may not widen**, so a public page cannot be used to read a private one, and an editor who tries sees a red link. One rendering per visibility is what makes caching work.
- **Operators are inside the boundary.** This ADR constrains what the software serves, not what a database administrator can query; it says so rather than imply otherwise.
- **The first milestone is unchanged** (API-only, one user and their subsidiaries, no differentiated ACLs, set 2026-09-27). Lines 1, 5, 9 and 11 of §10 and the 421 rule are cheap and catch the likeliest mistakes, so they belong in the first server rather than later.
- **Broad `read` ACL changes purge broadly.** Making a namespace private lapses every cache entry of the tenant through the epoch (§7). Acceptable because it is rare; a tenant that flips visibility daily will notice.
- **Two more ACL targets, one more switch, one more CLI command, and a `{vis}` segment in cache keys.** No new partition, no new schema, nothing new in `private`.

## Open questions

- **Q1. A members-only query endpoint.** *Settled by A15.*
- **Q2. Row-level security as a second line.** *Settled by [0118](0118-enforcement-below-the-handler.md) §7.*
- **Q3. Share links.** A capability URL that lets a named outsider read one restricted page without an account, as document systems offer. It is a principal that is a secret, which this ADR has no place for; if wanted, it is a subsidiary with one grant and an expiry ([0024](0024-subsidiary-accounts.md)), and the question is whether that is enough.
- **Q4. Auditing restrictions one cannot read.** `Special:ProtectedPages` shows a restriction only to those who may read its target (§5), so a bureaucrat outside every group cannot count the tenant's confidential pages. Whether `protect` holders should see a count, or the names of sets without their members, trades audit against the existence leak. *Partly settled by A18: holders of `userrights` see, on `Special:ProtectedPages`, the groups that confidential restrictions in force name and that have no current member, with a count per group and no titles; counts for groups that do have members remain open.*
- **Q5. Nested sets and namespace members.** Sets are flat and hold pages, entities and threads (§3). Whether a set may hold a namespace or another set, which would make the enclosure graph recursive, waits for a case that needs it.
- **Q6. `instance check` coverage.** Lines marked `attest` (§10) are the operator's word. Whether some can become checks, such as detecting other Postgres connections through `pg_stat_activity` on a schedule, or whether a signed deployment manifest is the right tool, is open.
- **Q7. Confidential restrictions on foreign and mirrored content.** A `read` ACL on a mirrored page's ranged ID hides it on the tenant ([0053](0053-mirrored-pages.md) §9), and the same works for a mirrored entity's overlay row; whether a tenant should be able to make a *subset* of Wikipedia visible to a group only, as a reading list, or whether that is a set of mirrored pages under this ADR already, needs a worked example.
- **Q8. A reference that only a page that exists can be given.** A thread on an open page that is also listed on a confidential one keeps a `thread/attach` event and a revision whose comment and parameters name the confidential page, and its talk page, by page ID: recent changes, the thread's history, its author's contributions, the logs and the activity stream show them to every reader of the thread. §5 has a readable thing show its reference to a restricted one and not the referent, as a link to a missing page is shown; but a link can name a page that is not there, and a thread is attached only to a page that is, so the ID says that a confidential page exists and that this thread is listed on it. The title is not given (the thread's own listings leave the page out, the access-control audit's R16). Whether the event and the revision are withheld, or shown with the target left out, to a reader who may not read the page. Found by the marker test's ID check (SCA-695, 2026-12-10), which leaves that page's ID out of what it looks for.

## References

- [Manual:Preventing access](https://www.mediawiki.org/wiki/Manual:Preventing_access) and [Security issues with authorization extensions](https://www.mediawiki.org/wiki/Security_issues_with_authorization_extensions), the list of bypasses this ADR closes by construction
- [Manual:$wgWhitelistRead](https://www.mediawiki.org/wiki/Manual:$wgWhitelistRead), [Extension:Lockdown](https://www.mediawiki.org/wiki/Extension:Lockdown)
- [OpenSearch: `terms_set` query](https://opensearch.org/docs/latest/query-dsl/term/terms-set/), the filter of §8; [OpenSearch Security: document-level security](https://opensearch.org/docs/latest/security/access-control/document-level-security/), the alternative of pushing the filter into the cluster
- [PostgreSQL: Row Security Policies](https://www.postgresql.org/docs/current/ddl-rowsecurity.html) (Q2)
- Anderson, *Security Engineering*, 3rd ed., ch. 9 (multilevel security), for the "no write up without read up" shape of §6 and §9
- `docs/registry/tenancy.toml` (§11), `docs/registry/groups.toml`

## Amendment log

### A1. Development mode's fallback tenant

- **Date:** 2026-10-03
- **Source:** Direct: James, decision of 2026-10-03 (`triplespace-accounts`, `triplespace-api-action`, `triplespace-server`, `scatter-adapter-internetdomains`)
- **Change:** extends §10
- **Summary:** In `development` mode the server may name a fallback tenant (`--dev-tenant`), which an unregistered `Host` (a developer's `localhost:8080`) is served as, with `siprop=general` reporting the request's own scheme and host as `server`; the session cookie then also drops `Secure`. In `production` an unregistered host is 421 and the setting is refused.

### A2. The web tier

- **Date:** 2026-10-03
- **Source:** 0057 §10, §12
- **Change:** amends §10, §16; extends §15
- **Summary:** Proxy trust is read from the right along a chain of proxies, and a hop is trusted by its address in `server.trusted_proxies`, the default, or by a forwarder key, for networks shared with workloads that are not trusted (line 5). A web tier that serves the site through the API is a hop inside the request path and outside the stores, and line 12 states what it must do. The privacy test also runs through the web tier. The landing page is rendered by `triplespace-ui`, wherever the site is served.

Replaced text: §10, line 5 of this ADR; §16 of this ADR.

### A3. The query service

- **Date:** 2026-10-04
- **Source:** 0059 §4
- **Change:** extends §3, §10
- **Summary:** A private tenant has no query service either (§3). The deployment boundary (§10) gains the embedded query store in line 7, fed from `view.rdf_delta`, and a line 13 for the shared remote store: reachable only from the servers, credentialed, and queried only through the service, which fixes the tenant's dataset.

Replaced text: §10, line 7, in part of this ADR.

### A4. Scopes are not sets

- **Date:** 2026-10-04
- **Source:** 0060 §1
- **Change:** extends §3
- **Summary:** A scope is content and never a restriction target; the paragraph after the set rationale says so.

### A5. `view.acl` is as 0013 §5.4 defines it

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** corrects §14
- **Summary:** `view.acl` is as 0013 §5.4 (0013 A27) defines it: `(target, restrictions jsonb, read_kind, extra jsonb, "offset")`, PK `(target)`. The column §14 called `kind` is `read_kind`; 0023 §10's column list is replaced by a reference to the same definition. (PENDING A4)

Replaced text: §14 of this ADR.

### A6. `view.tenant`

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** extends §7, §14
- **Summary:** The table that holds the visibility epoch of §7 is `CREATE TABLE view.tenant (tenant text PRIMARY KEY, visibility_epoch integer NOT NULL DEFAULT 0)`, a projection of the tenant's `read` ACL records, listed in 0013 §5.5; tenant configuration stays in `view.registry`. (PENDING B1)

### A7. A `read` ACL bumps the target's generation

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** corrects §7
- **Summary:** A `read` ACL written, changed or retired on a target bumps the target's **generation**, as 0014 §5 and §10 say for hiding, since both kinds of read restriction hide for privacy; a version bump is for changes that hide nothing (0014 §10's sitelink and federation examples). §7 said "version". (PENDING B2)

Replaced text: §7 of this ADR.

### A8. The Postgres search fallback filters after the scan

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** amends §8
- **Summary:** The Postgres search fallback (0014 §8) filters its results after the scan with the read-time visibility set; no `read_groups` column is added to `view.page`, `view.page_text` or `view.term`. `read_groups` is a field of the search documents only. (PENDING B3)

Replaced text: §8 of this ADR.

### A9. Which keys carry `{vis}`

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** amends §7
- **Summary:** The rule: every key whose value depends on what the viewer may read carries `{vis}`, and 0014 §10 marks each key. The classification, to confirm: carry `{vis}`: `e:`, `t:`, `prov:`, `p:`, `d:`, `sug:`, `css:`, `post:`, `th:`, `tp:`, `fi:`, `rf:`, `ld:`, `sc:`, `sp:`; do not: `s:`, `rl:`, `up:`, `fp:` (a repository bundle is public upstream content). §7's list named only the keys 0014 §4 had when this ADR was written. (PENDING B5)

Replaced text: §7 of this ADR.

### A10. `createaccount` on a private tenant

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** extends §3
- **Summary:** `createaccount` governs self-registration and creating an account for another, as in MediaWiki; its default is `universe`; a private tenant removes it from `universe`, which is what §3 already says and which stands. 0024 §11's `autoconfirmed` default goes, and a subsidiary a new user creates is pending until approved (0025 §3). The ledger row's verb is corrects, but nothing in §3 is contradicted, so this entry extends it. (PENDING C12)

### A11. The web tier may hold its cache's Valkey password

- **Date:** 2026-10-09
- **Source:** Direct: James, design discussion of 2026-10-09
- **Change:** amends §10
- **Summary:** 0057 §10 (the newer) stands: the web tier may hold, beyond the forwarder key, the password of the Valkey its response cache uses, which may be the instance's L1 Valkey; line 12 of §10 is qualified accordingly, its "no credential of the instance's beyond an optional forwarder key" admitting that password. (PENDING F19)

Replaced text: §10 of this ADR.

### A12. Current text relocated to the architecture chapters

- **Date:** 2026-10-09
- **Source:** 0050 §14
- **Change:** relocates §1–§16

### A13. Re-projection is a tier-3 consumer; composition skips the statement-ACL lookup at zero

- **Date:** 2026-10-09
- **Source:** 0083 §3
- **Change:** amends §14
- **Summary:** The ACL and visibility re-projection of the rows a restriction touches (the `deleted` and `hidden` flags, the search documents) consumes "entity X composed to version N" events as a tier-3 consumer, in its own queue and in no write's transaction. `view.tenant` gains `live_statement_acls integer`, the count of live `statement` and `property` `read` ACLs, so that composition skips the per-statement ACL lookup while it is zero, which on every tenant but a private one it is; shared-row composition never looks. (REVIEW G10)

Replaced text: 03 §4.6.

### A14. Public entries carry the tenant epoch; stored rows reference enclosures, never groups

- **Date:** 2026-10-09
- **Source:** Direct: James, design review of 2026-10-09
- **Change:** amends §7, §14; extends §15
- **Summary:** The `{vis}` segment of a public entry (empty visibility set) is `-{epoch}` on a tenant key, so that an entry cached before a namespace restriction lapses with it, and plain `-` on a shared key, which carries no tenant epoch because a shared row is under no tenant's namespace. Only a `namespace` or `tenant` `read` ACL bumps the tenant's visibility epoch; a `set` change bumps the generation of the members it touched and nothing else, so adding one page to a confidential set does not cold the tenant's cache. A stored row never holds a group list: `view.activity.read_groups` becomes `read_enclosures text[]`, a reference to the row's enclosures (namespace, sets, tenant) evaluated at serve time from the L0 ACL cache, so a restriction that changes or expires changes what a stored row means without rewriting every row under it. The privacy test gains a required line: an entry cached under the empty set before a `namespace` restriction is not served after it, asked through every cache layer and the web tier. The ledger names §16; the crate table does not change, and the text it amends is §7's and §14's, with §15 extended. (REVIEW G38)

Replaced text: 03 §9.4.

Replaced text: 03 §9.6, §4.14.

Replaced text: 03 §4.6.

### A15. A hosting instance needs no `tenant` restriction

- **Date:** 2026-10-09
- **Source:** Direct: James, design review of 2026-10-09
- **Change:** amends §1
- **Summary:** A hosting instance needs no `tenant` restriction to keep tenants apart: tenants never see each other's data except through what the tenancy policy lets cross (mirrored entities, page repositories and shared files, public at their source), and identity, sessions and partitions are per tenant whatever the policy. A `tenant` restriction is for a tenant that is private to the world. A private tenant with `query.isolation = store` has a query service for the principals that satisfy its `tenant` ACL, from a store holding its graphs alone, and lacks only the anonymous endpoint, the update stream and the dumps (0059 A8; this settles Q1). The ledger names §4, which says who may restrict what and is unchanged; the advice struck is §1's. (REVIEW G39)

Replaced text: 09 §1.2.

### A16. The Visibility control is on Special:WikiSettings

- **Date:** 2026-10-17
- **Source:** 0085 §4
- **Change:** amends §3; amends §4; amends §13
- **Summary:** A tenant's **Visibility** control, with the account-creation switch and the warning before a public tenant goes private, is a tab of `Special:WikiSettings` on every instance, single-tenant or farm, rather than of `Special:Tenancy` or an undefined site settings page. The chapter text is 19 §2.8 and §6.3.

Replaced text: 19 §6.3; 09 §4.5, §4.7; 19 §6.3.

### A17. The auth host and the central session

- **Date:** 2026-10-18
- **Source:** 0089 §1, §5, §9, §12
- **Change:** amends §1, §10
- **Summary:** Sessions stay per host, and the auth host is a host with a session of its own, the central session, which holds an instance login. The chapter text is 09 §1.4 and 20 §5.3.

Replaced text: 20 §5.3; 09 §1.4.

### A18. Groups are the only route to read; `userrights` is the accountable way in

- **Date:** 2026-10-22
- **Source:** Direct: James, design discussion of 2026-10-22
- **Change:** amends §4
- **Summary:** Triplespace's ACLs are finer grained than MediaWiki's on purpose: a page may exist for one group only, and an administrator need not be in that group. Decided in full: (1) no permission reads past a confidential `read` restriction, `protect`, the moderation rights, `ts-config` and `owner` included; only membership in the group does, directly or through a group that `includes` it (0016 A35). (2) Changing or lifting a confidential restriction needs membership in its group, as setting one already did, so that an administrator outside the group cannot lift it with `read=all` or replace it by deleting the page. (3) A holder of `userrights` is in no group by virtue of the right but may add any account, itself included, to any group but `owner`; that is acceptable because the holder is trusted and the act is a record, logged publicly, and the group's members are notified of it (`group-join`, 0021 A17). `Special:UserRights` proposes an expiry on a self-grant. No tenant can have a group that `userrights` cannot enter. (4) Every confidential target stays recoverable by an accountable act, a membership under `userrights` or an instance act; `Special:ProtectedPages` shows holders of `userrights` the groups that confidential restrictions in force name and that have no current member, with a count per group and no titles. A class of accounts that should read everything, such as auditors over siloed departments, is tenant configuration: a group with `includes`, or memberships in each group. Nothing in the software grants it.

Replaced text: 09 §4.5.

### A19. Feed and log rows are filtered by a per-request hidden set

- **Date:** 2026-10-22
- **Source:** Direct: James, design discussion of 2026-10-22
- **Change:** amends §14
- **Summary:** Feed and log rows no longer carry `read_enclosures`. Each request computes the principal's hidden set, the targets of the tenant's confidential `read` restrictions in force that the principal does not satisfy, with the threads whose home those hide, and every lookup by title, ID or revision, every link and transclusion, every page list and the feed query filter by it. James accepted this on the condition that it holds at scale, which it does with two provisions: the partial index `acl_confidential` on `view.acl`, so that the read touches confidential restrictions only and never the tenant's deletions and protections; and an L0 cache of the set per tenant, ACL offset and group set where a tenant holds many individually restricted targets, with sets filtered through `set_member` rather than expanded. `view.activity.read_groups`, a column from before A14 that nothing fills, is dropped. Search documents keep `read_enclosures` as A14 has it.

Replaced text: 03 §4.14, §5.

### A20. The confidential index covers deleted confidential targets

- **Date:** 2026-10-23
- **Source:** 0023 A15
- **Change:** amends §14
- **Summary:** Since 0023 A15, deleting a confidential target keeps its confidential restriction in the ACL's `extra.confidential` while `read_kind` becomes `moderation`. The hidden set must still find it, so `acl_confidential` indexes both forms: `read_kind = 'confidential' OR extra ? 'confidential'`, which is also the hidden set's condition.

Replaced text: 03 §4.5.

### A21. `owner` reads by inclusion, and changes only what it has joined

- **Date:** 2026-10-23
- **Source:** 0016 A37
- **Change:** amends §4
- **Summary:** With `owner` reading every confidential target through its default `includes` and inclusion counting for reading alone (0016 A37), A18's rule stands as written: no permission reads past a confidential restriction, `owner`'s included; `owner` and `auditor` read through membership by inclusion, and a restriction naming the suppression group still hides the target from `owner` unless the tenant includes that group for it. Setting, changing or lifting a confidential restriction still needs direct membership in its group.

Replaced text: 09 §4.5.

### A22. A self-grant is accountable by its log event; `read-all`

- **Date:** 2026-10-23
- **Source:** 0016 A38
- **Change:** amends §4
- **Summary:** A18 made a self-grant under `userrights` accountable by its public log event and by notifying the group's members. Since 0016 A38 a join notifies only where the group sets `notify_joins`, the log event is the accountability and the notification is the group's choice. The all-reading group is `read-all`.

Replaced text (09 §4.5, as it stood):

> `owner` and `auditor` read everything that way by default (§3.1, §3.6; [0056](0056-security-model.md) A21).

Replaced text: 09 §4.5.

### A23. Subpages, sets, a private tenant's answers, and which groups exist

- **Date:** 2026-10-23
- **Source:** Direct: James, design discussion of 2026-10-23
- **Change:** extends §3, §4
- **Summary:** Calls made building the namespace, set and tenant restrictions, confirmed by James. (1) A page encloses its subpages with its protections and its confidential restriction, but not with its deletion, which is of the page alone, as in MediaWiki; a confidential restriction a deletion kept still encloses. (2) A set encloses what its members enclose: a member's subpages and the threads it is home to. (3) An outsider's page edit on a private tenant is refused as at any title the editor may not read; an entity write is refused with `permissiondenied`, since a Wikibase client cannot usefully be told that a new item is missing. (4) An outsider's `meta=siteinfo` keeps `general`'s `sitename`, `lang`, `logo`, `favicon`, `server` and `mainpage`, adds `private: true`, keeps `triplespace`'s tenant, API version, theme, `visibility` and login, account and challenge fields, and drops every other `siprop`. (5) A restriction may name a registry default group, a group the tenant's `config` defines, or a group with a current member; a group only ACLs name needs no record.

### A24. A confidential restriction may take the talk page

- **Date:** 2026-10-24
- **Source:** Direct: James, design discussion of 2026-10-24
- **Change:** extends §3
- **Summary:** A subject page still does not enclose its talk page (09 §4.4), but people who make a page confidential will often want its discussion grouped with it, and the interface should make that simple. So a page's confidential `read` restriction may carry `talk: true`, as a deletion does, and the talk page and the threads homed there are then under the restriction. `action=protect` takes `tstalk`, `/acl/page/{id}` takes `talk`, and the Protect dialog offers it, on by default when `read` is set. Chapter text: 09 §4.3, §4.4.

### A25. Lifting a block lifts the hide, and the attack battery is a check

- **Date:** 2026-10-24
- **Source:** Direct: the live attack battery of 2026-10-24 (`tools/acl_check.py`); a call of Claude's for James to confirm
- **Change:** extends §13
- **Summary:** The "should be able to but can't" pass found that no API route could lift a hidden username: `/acl` does not serve `actor` targets and `action=unblock` left the `actor` ACL in place, so only the CLI could unhide. As in MediaWiki, an unblock, or a `reblock` without `hidename`, by a caller holding `hideuser` now also retires the `actor` ACL (09 §6.3); an administrator without `hideuser`, who may lift the block by its ID, leaves the name hidden. The battery itself — every negative and positive probe of the live attack, over real HTTP against a server it sets up — is `tools/acl_check.sh`, a check CI runs beside the client-compatibility checks (22 §4.2).

### A26. The empty-group report and the purge queue over REST

- **Date:** 2026-10-30
- **Source:** Direct: James, review of 2026-10-30, confirming the implementation calls of 2026-10-23 and 24 that the catalogue cross-checks surfaced
- **Change:** extends §13
- **Summary:** Two routes the code added with accountability (tier 5) and the purge queue (tier 8), now decided. `GET /acl/empty-groups` lists the groups no one can read through: every group a read ACL names that has no member (09 §4.5; `userrights`), the report `Special:ProtectedPages` shows; the rest of Q4, counts for populated groups, stays open. `GET /purges?since=` serves the queued cache purges (a tag per read-ACL write, change or retirement, with the visibility epoch) for the web tier or a CDN hook to consume (`ts-config`; 03 §7); nothing consumes it until a cache layer exists. Both are in the OpenAPI contract and in `registry/routes.toml`.

### A27. Entities, the live attack and tiers 7–8: the calls made building them

- **Date:** 2026-10-30
- **Source:** Direct: Claude, while building entity ACLs, the live attack and tiers 7–8, 2026-10-24; confirmed by James, 2026-12-03, but for the search fallback's exception for a `graph` restriction and the purge queue without a consumer, which A30 overturns
- **Change:** extends §4
- **Summary:** Logged from the working notes on their retirement (0099 §5, 24 §15); each call stands as decided until James confirms or overturns it, and the chapter text that states it is folded on confirmation where it is not already there. The calls:
  - Deleting an entity is a moderation `read` restriction on `acl:entity:{id}` (0023 §4), so the entity is `missing` outside the deletion group and the deletion is in the public log; a mirrored entity is its provider's to moderate (`ts-not-supported`).
  - `wbsearchentities` (the Postgres fallback) does not apply a `graph` restriction: it cannot tell which graph serves a row; entity, set and namespace restrictions apply.
  - A new entity is checked for `createpage` on its namespace, the local graph and the tenant when the caller holds `createpage` anywhere, else for `edit`.
  - Scoped groups and entities: `delete`, `protect`, `edit` on an entity count a group scoped to the entity's namespace or a set it is in.
  - `includes` may name the suppression group (09 §3.2 allows it beside `"*"`); the self-grant is logged, which is the accountability the model relies on. By design.
  - `ts-restricted-title` vs `missingtitle-createonly` on `action=protect` tells a confidential title from a free one, as 09 §5.3 accepts.
  - A hidden user's `User:Name` and `Special:Contributions/Name` pages still echo the name in the title; no content or contributions show.
  - `inprop=protection` lists `read` restrictions (level = the group) beside `edit`/`move`, and an enclosing target's with `source`.
  - `prop=deletedrevisions` is by title only and needs `deletedhistory`; a non-member gets no deleted revisions.
  - A hidden user's own pages (`User:Name`, `User talk:Name`, subpages) are absent for those outside the suppression group.
  - The purge queue is the record until a cache layer exists; nothing consumes it yet, and the exposure after a restriction is the proxy's `s-maxage` window. `visibility_epoch` is in `ops`.
  - The hidden-set cache holds only "nothing hidden" answers, keyed by the ACL frontier.
  - The battery's test tenant runs at `challenge.bits = 8`; registration is capped at six accounts a day per address, so the battery reuses one account across roles; the `protect` oracle is left out of the battery on the strength of 09 §5.3.

### A28. A set member named by an entity's page ID is the entity

- **Date:** 2026-11-03
- **Source:** Direct: James, confirmed 2026-11-03; Claude's call while fixing Special:ProtectedPages' Add a page for items, 2026-11-03
- **Change:** extends §13
- **Summary:** A set's members are page and entity IDs (09 §4.7). `Special:ProtectedPages` adds a member by title, looks it up with `prop=info` and sends `{kind: "page", id}`; for an item that is the entity's page ID, which no document page holds, so the API answered `ts-no-target` and the site, which read a `404` from a save as an unreadable answer, said so. The set routes now read `kind: "page"` with an entity's page ID as that entity, as `pageids=` already does (18 §2.3), and record the entity's ID, so a member is added, found already held, and removed by either ID; and the site's client reads a `404` from a save as a refusal the form shows. The chapter text is 09 §4.7.

### A29. A backup carries everything; a transfer all of its tenant but `private`

- **Date:** 2026-11-07
- **Source:** 0103 §2
- **Change:** amends §6
- **Summary:** The operator's "full bundle" is a backup and carries everything; a tenant move is a transfer and carries everything of its tenant's but its `private` partitions as records. Chapter text: 09 §5.4.

Replaced text: 09 §5.4.

### A30. The search fallback applies a graph restriction, and the purge queue is consumed

- **Date:** 2026-12-03
- **Source:** Direct: James, design discussion of 2026-12-03, reviewing A27 before the red-team pass (SCA-484)
- **Change:** extends §7, §8
- **Summary:** Two of A27's calls are overturned. (1) The Postgres search fallback applies a `read` restriction on a graph as it applies every other: an entity a graph restriction hides from the caller is not a result of `wbsearchentities`, `/suggest` or `list=search`. A27 left it out because the fallback cannot tell which graph serves a row; James's answer is "Fix it", since a restricted entity surfacing in search is a read leak and no design choice. (2) The purge queue gets a consumer, so a restriction reaches the HTTP caches when it is made and does not wait out the proxy's `s-maxage`. A27 had the queue as the record "until a cache layer exists"; James's answer is "Create a consumer". Neither is built at this entry: how the fallback learns a row's graph, and what reads the queue for the web tier's cache and for a proxy, are for the build. Chapter text: 03 §9.6, §11.6.

Replaced text: none; 03 §9.6 and §11.6 gain the two rules.

### A31. The search fallback reads an entity's serving graph from `view.entity_source`

- **Date:** 2026-12-04
- **Source:** Direct: Claude, while building A30's graph restriction in the search fallback, 2026-12-04; confirmed by James, 2026-12-04
- **Change:** extends §8
- **Summary:** A30's first rule is built: `wbsearchentities`, `/suggest` and the entities of `list=search` leave out an entity whose serving graph is restricted for the caller, both the member that matched and the member a result is named by, and `prefer` does not name a result by one. The calls made: (1) the serving graph is read from `view.entity_source`, `local` where the tenant holds the entity and else the first mirror graph by name, as the REST label lookup already reads it; A27's "cannot tell which graph serves a row" no longer held once that table could be read by entity. (2) For an entity two mirrors hold, the first by name stands for the serving graph, where the resolver takes the first in provider order; the two can differ only when one of the mirrors is restricted and the other is not. (3) An entity no graph holds is under no graph's restriction. (4) The filter reads nothing when no graph is hidden from the caller. No route writes a graph's `read` restriction yet (`/acl/graph/{name}` answers `ts-not-supported`), so the test puts the row into `view.acl` directly. Chapter text: 03 §11.6.

Replaced text: none; 03 §11.6 gains where the graph is read.

### A32. The purge queue's consumer is a generic HTTP hook

- **Date:** 2026-12-04
- **Source:** Direct: James, 2026-12-04, chose a generic HTTP hook of the four options put to him (the others: Cloudflare's API alone, a caching Caddy's, and nothing until a cache is chosen); the calls in how are Claude's, while building it; confirmed by James, 2026-12-04
- **Change:** extends §7
- **Summary:** A30's second rule is built as a hook the deployment configures. Nothing in the instance serves from a cache, and the web tier's own revalidates on every use (03 §10.2), so the one place a stale copy waits after a restriction is a caching proxy or CDN in front, and each has its own purge request; the hook therefore names none of them. A30's fold had the web tier's cache purged from the queue too, which 03 §10.2 contradicts; the sentence is corrected. Claude's calls: (1) the hook is the server's options, as mail's transport is, and no setting a tenant or the site can change: `purge.url`, `purge.method` (`POST` by default), `purge.tags_header`, and `purge.authorization_file` for the `Authorization` header, read as every secret is. (2) The tags go as the JSON body `{"tags": [...]}`, which is the shape Cloudflare's purge takes, or space-separated in the named header with no body, as Varnish's xkey and Fastly's surrogate keys take them. (3) `{tenant}` in the URL is the slug of the tenant whose tags a request carries; the tags themselves are not qualified by tenant, as the `Cache-Tag` header is not. (4) A pass reads 500 rows of the queue, sends at most 30 tags a request with a 10-second limit, and runs again after 2 seconds when it found nothing or failed. (5) The position is a row of a new table, `ops.purge_hook`, keyed by the URL (migration 0058; a backup leaves it): it moves only when every request of a pass was answered 2xx, a URL seen for the first time starts at the queue's end, and its row lock is how several server processes take turns. (6) A failure is reported once on standard error, without the URL, until the hook answers again. Not done: no proxy has been driven by it, only a stand-in in the test, so 0014 Q6 stays open. Chapter text: 03 §9.6; 23 §3.6.

Replaced text: none; 03 §9.6 gains the hook and 23 §3.6 its options.

### A33. The attack battery also runs through the web tier

- **Date:** 2026-12-06
- **Source:** Direct: James, 2026-12-06, asked for the permission battery to be run through the web tier; how is Claude's, while building it
- **Change:** extends A25
- **Summary:** A25's battery read the site from `triplespace-server --ui embedded` only, so the web tier's response cache (03 §10.2), the one place between the evaluator and an anonymous reader that keeps a response, was never attacked. `WEB=1 tools/acl_check.sh` sets up the split deployment instead (the API with its site off, two `triplespace-web` replicas, the end-to-end suite's edge alternating them), and CI runs the battery both ways. A new `cache` section serves each public page, item and old revision from every replica, then restricts the page and the entity, hides the revision's text, deletes a page and makes the tenant private, and after each reads again from every replica; it also checks that what a member is served is not kept for the next reader, and that lifting each restriction shows the page again. The cache held: no finding came from it. The section did find that `action=parse` returned the text of a revision whose text was hidden (0023 §5), by `oldid` or as the page's latest, to anyone, and with it the site's old-revision view; `prop=revisions`, `action=compare` and the raw view already withheld it. `action=parse` now answers `permissiondenied` there. Chapter text: 22 §4.2.

Replaced text: none.

### A34. Where the rules are enforced

- **Date:** 2026-12-08
- **Source:** 0118 §1, §3, §5, §8, §9, §10
- **Change:** extends §1, §2, §7, §9, §14, §15
- **Summary:** The rules of this ADR are decided in the layers below the handlers and no longer by each handler: the read of §2 is defined by the enclosure chain, with the hidden set of A19 as its index and one `Viewer` holding both; the two rules of §9 and the action's ACLs are one authorize step inside the appending transaction, without which the append is refused; what a restriction encloses is queued once for every stored public form, beside the purge of §7; `view.read_restriction` and row-level security on `view` are added to §14; and §15 gains five cases that test the layers: agreement of the two forms, every registered route, an unadmitted append, each line alone, and the stored forms. A reading of every crate on 2026-12-08 found each rule checked route by route, with some thirty-six places where a check was missing or differed between copies. Chapter text: 09 §1.2, §5.1, §5.5, §5.8, §9; 03 §4.14, §9.6.

Replaced text: none.

### A35. A report lists a reference to a confidential target as one to a missing target

- **Date:** 2026-12-09
- **Source:** Direct: James, design discussion of 2026-12-09
- **Change:** extends §5
- **Summary:** A report whose rows are references to missing targets lists a reference to a confidential target among them, in the form every reader is given: a link to a confidential page is wanted (`Special:WantedPages`), and a redirect to one is broken (`Special:BrokenRedirects`). As built the two reports left such a row out, on purpose, since the page exists for some; but a reader who needs no right to write could then tell that it exists, from a red link on a page they may read and its absence from the report, and nothing limits or logs that probe, unlike the refusal that tells an actor a title is taken. The cost taken is that a reader inside the group is given the row for a page that exists for them, as a cached report on MediaWiki lists a page created since. The wording as a rule for every such report, the other `Wanted` reports among them, is Claude's; James decided the two named. Found while filling the marker test of 0118 A3. Not built. Chapter text: 09 §5.3.

Replaced text: none.

### A36. The battery is audited in CI, and a new surface brings its attack

- **Date:** 2027-01-01
- **Source:** Direct: James, 2027-01-01, chose the audit as a CI check that fails, and the attack that comes with a new surface as a convention (SCA-683). How, Claude, while building it, 2027-01-01; confirmed by James, 2027-01-01: a job of its own, run against the embedded site only; the list's form (a probe named by its section and title) and its *unread* entries; failing on a stale entry and on a crashed section
- **Change:** extends A25, A33
- **Summary:** `AUDIT=1 tools/acl_check.sh` names the leak probes that could not have caught a leak, and always exited 0, so a new one went unseen. `tools/probe_silent.txt` now lists those known, CI's *Permission model, audited* job fails when what the audit finds differs from it, and `AUDIT=write` rewrites it. Making the list the same on every run found probes that could not fail in the whole battery: in the `private` section the site page and `action=parse` looked for text an earlier section had overwritten, and the listings of changes for a title the site writes otherwise (`librarybase:Open`, not `Project:Open`). They look for what is there now, and find no leak. `AGENTS.md` says that a change adding a route, a module, a job kind or a batch tool adds a section to the battery or extends one. Chapter text: 22 §4.2.

Replaced text: none.
