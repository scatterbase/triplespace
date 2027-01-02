# 21. Special pages

This chapter describes the pages in the `Special` namespace: the registry that lists every name the instance knows, how names and aliases resolve and where a page is served, the report pages and their backings, the Wikibase compatibility forms, the identity and correction pages, `Special:Nuke`, `Special:Export` and `Special:Import`, `Special:Version`, the pages later ADRs added, and the names that are deferred, declined or reserved. It ends with one catalogue of every entry in `docs/registry/special-pages.toml`. It assumes the `Special` namespace and title resolution of [10](10-pages-and-content-models.md), the `view` tables and projection order of [03](03-storage-caches-and-search.md), the permission catalogue of [09](09-security-and-moderation.md), the tenant and farm bases of [08](08-tenants-and-instances.md), and the Action and REST routes of [18](18-api.md), which hold the API that these pages share; the rate classes are in [07](07-actors-and-accounts.md) and the settings in [23](23-configuration-and-registry.md).

## 1. The registry

*Sources: [0047](../decisions/0047-special-pages.md) §1, §2, §3.*

### 1.1 One registry of special pages

*Sources: [0047](../decisions/0047-special-pages.md) §1.*

**`docs/registry/special-pages.toml` lists every special page name the instance knows**, including pages it serves, pages it defers or declines, and names it reserves. It is embedded by `scatter-titles`, beside the namespace registry, for the server and the site alike; `triplespace-titles`, the DB-backed resolver over it, resolves titles in the `Special` namespace ([0008](../decisions/0008-namespaces-and-document-pages.md) §3; [0047](../decisions/0047-special-pages.md) A28). Each entry has these fields:

| Field | Meaning |
|---|---|
| `name` | The canonical name. Where MediaWiki or an extension has the page, this is the first English alias MediaWiki gives it, so `RecentChanges` and not `Recentchanges`, and `MostLinkedFiles` and not `Mostimages`. |
| `mediawiki_name` | MediaWiki's internal name, where it differs from `name`. `meta=siteinfo&siprop=specialpagealiases` reports it as `realname`, and `list=querypage` accepts it as `qppage`. |
| `origin` | `mediawiki`, an extension's name as `version.toml` lists it (`Wikibase`, `WikibaseClient`, `Nuke`, `AbuseFilter`, `OAuth`, `Echo`, `CentralAuth`, `GlobalBlocking`, `WikibaseQualityConstraints`, `WikibaseLexeme`, `EntitySchema`, `GlobalContributions`; [0077](../decisions/0077-special-version.md) §8), or `triplespace` |
| `status` | `served`, `deferred` (with `until`), `declined` (with `reason`) or `reserved` |
| `scope` | `tenant`, `farm` or `both` (§1.3) |
| `group` | The heading under which `Special:SpecialPages` lists it. These are MediaWiki's group keys plus `wikibaserepo`, `wikibaseclient`, `identity` and `instance`. |
| `aliases` | Other names that reach the page (§1.2) |
| `section_aliases` | MediaWiki pages whose function is part of this page, each mapped to a subpage or an anchor (§1.2) |
| `restricted` | The permission without which the page is not listed and refuses to act, as MediaWiki's restricted special pages do |
| `report` | For reports only: `backing`, the tables it reads, and its default graph scope (§2) |
| `listed` | `false` for pages served but not listed (redirecting pages, per-object pages), under the group `unlisted` |
| `requires` | A `site` setting that must be on ([0042](../decisions/0042-template-expansion-and-parsoid.md) §2) for the page to be listed and served |
| `note` | Free text for maintainers |
| `adr` | Where the page is specified |

**`Special:SpecialPages` lists the pages a reader is offered under their `group` headings**, in this order: `maintenance`, `pages`, `login`, `users`, `changes`, `media`, `wiki`, `redirects`, `highuse`, `pagetools`, `wikibaserepo`, `wikibaseclient`, `identity`, `instance`, and `other` last, as MediaWiki keeps it; under a heading, by the page's name in the reader's language. Each heading is MediaWiki's or Wikibase's message (`specialpages-group-*`), with Triplespace's own for `identity` (*Identity and corrections*) and `instance` (*Instance administration*), and carries MediaWiki's class and id (`mw-specialpagesgroup`, `mw-specialpagesgroup-{key}`), which gadgets and user scripts select. A page under `unlisted`, with `listed = false`, or `restricted` to a permission the reader does not hold, is not listed; a heading with no page is not drawn ([0047](../decisions/0047-special-pages.md) A27).

**Rules**, as for the other registry files:

- Names are never removed. A page that stops being served changes status.
- A name is never given a second meaning.
- **Every `Special:` name an ADR uses must be in the file**, as a `name`, an alias or a section alias. `check_adrs.py` has a fifth check that enforces this.
- Upstream page names that the ADRs do not decide can be added later as `deferred`.

**Statuses:**

- **`served`:** the decision that the instance serves the page. "Served" records a decision, not an implementation; implementation is tracked in the milestones, and a served page exists in a build only once it registers a handler. At startup `triplespace-titles` intersects the registry's `served` set with the handlers the binary compiled, and that intersection is what the instance reports as its special pages (§1.2) and lists on `Special:SpecialPages`; a served page without a handler is reported, with the difference, on `server.admin_listen`, and a request for it gets MediaWiki's "no such special page" response rather than a 404 or an empty page, so a client never learns of a page the build cannot serve.
- **`deferred`:** undecided, with the open question it waits on.
- **`declined`:** decided against, with the reason. Requests get MediaWiki's "no such special page" response.
- **`reserved`:** the name belongs to an entity type Triplespace has reserved but not implemented. Lexeme and EntitySchema were the cases until [0064](../decisions/0064-entityschema-and-validation.md) and [0066](../decisions/0066-lexemes.md) implemented them; no name is reserved today. The name will not be used for anything else.

### 1.2 Names, aliases and section aliases

*Sources: [0047](../decisions/0047-special-pages.md) §2; [0085](../decisions/0085-settings-and-preferences.md) §5.*

**An alias resolves to its page.**

- Aliases are matched case-insensitively, as MediaWiki matches them.
- A `GET` for an alias is redirected (301) to the canonical name, with the subpage and query string kept. A `POST` is served in place. This is how MediaWiki's `SpecialPageFactory::executePath` handles a name that is not the page's local name.
- Aliases cover MediaWiki's other English names (`Special:Random` and `Special:RandomPage`). They also cover the MediaWiki names of pages Triplespace renamed:

| Triplespace page | Aliases |
|---|---|
| `EditFilter` ([0030](../decisions/0030-edit-filters.md)) | `AbuseFilter` |
| `EditFilterLog` | `AbuseLog` |
| `OAuthConsumers` ([0025](../decisions/0025-oauth-server.md) §5) | `OAuthListConsumers`, `OAuthConsumerRegistration`, `OAuthManageConsumers` |
| `GlobalGroupMembership` ([0028](../decisions/0028-tenancy-policy.md)) | `GlobalUserRights` |
| `GlobalBlockList` | `ListGlobalBlocks` |

**A section alias redirects to the part of a page that does the job.** The target is a subpage or an anchor. These are mostly sections of `Special:Account` ([0010](../decisions/0010-site-ui.md) §11 and its extensions):

| MediaWiki page | Goes to |
|---|---|
| `ResetTokens` | `Account#watchlist-token` |
| `DisplayNotificationsConfiguration` | `Preferences#notifications`; `Preferences` is a page of its own ([0085](../decisions/0085-settings-and-preferences.md) §5) |
| `ChangeCredentials`, `RemoveCredentials`, `ChangePassword`, `LinkAccounts`, `UnlinkAccounts` | `Account#sign-in-methods`. MediaWiki's "linked accounts" are external sign-in providers, which are bindings here ([0007](../decisions/0007-actor-identity.md) §3). Triplespace's own **Linked accounts** section is a different thing (0007 §7). |
| `ChangeEmail`, `Confirmemail`, `Invalidateemail` | `Account#contacts`, where the email address and its verification live ([0021](../decisions/0021-notifications.md) §4, §6; [0085](../decisions/0085-settings-and-preferences.md) §5) |
| `BotPasswords` | `Account#subsidiaries` ([0024](../decisions/0024-subsidiary-accounts.md) §4) |
| `OAuthManageMyGrants` | `Account#connected-applications` ([0025](../decisions/0025-oauth-server.md) §5) |
| `NotificationsMarkRead` | `Notifications` |
| `Listadmins`, `Listbots` | `ListUsers/sysop`, `ListUsers/bot` |

**`siprop=specialpagealiases`** reports one entry per page the build serves: the registry's `served` set intersected with the compiled handlers (§1.1). Its `realname` is `mediawiki_name`, or `name` where there is no `mediawiki_name`. Its aliases are `name` followed by `aliases`. Each section alias is reported as an entry of its own, so a client asking for `Preferences` finds it. The Action API side is in [18](18-api.md).

**Localized aliases** are messages in `i18n/` ([0034](../decisions/0034-frontend-stack.md) §9), in the shape of MediaWiki's `*.alias.php` files. The first alias in the tenant's content language is the name the UI links to. Every alias in every language resolves. The registry holds the English names, which are the ones a tool can rely on.

### 1.3 Where a page is served

*Sources: [0047](../decisions/0047-special-pages.md) §3; [0085](../decisions/0085-settings-and-preferences.md) §4; [0089](../decisions/0089-the-auth-host-and-instance-logins.md) §7.*

**A page is served where its subject lives.**

- **`farm`:** pages about instance-scope things. These are tenants and the tenancy policy, farm accounts, global groups and global blocks, instance acts and takedowns:
  - `Tenants`, `GlobalUsers`, `GlobalGroupMembership`, `GlobalBlock`, `GlobalBlockList`, `RemoveGlobalBlock`, `GlobalRecentChanges`;
  - `InstanceAction`, `InstanceSettings`, `Takedowns`, `Takedown`;
  - `OAuthConsumers`, whose approval is an instance right ([0046](../decisions/0046-primary-tenant.md) §8).
- **`both`:** pages with a tenant form and an instance form.
  - `Log`: a tenant's log, or the public records of the instance `log` (0046 §4).
  - `Jobs`: tenant bulk jobs, or instance jobs such as mirror syncs (0046 §4).
  - `Contributions`: at the farm base, the operator's acts for `ts-viewoperator` ([0040](../decisions/0040-instance-prerogatives.md) §7).
  - `Providers`: every provider at the farm base; at a tenant, the providers it has opted into, with its own lag.
  - `Tenancy`: a redirect to the Tenancy tab of `InstanceSettings` at the farm base and of `WikiSettings` at a tenant base, where 0046 §9's **Accept** now is ([0085](../decisions/0085-settings-and-preferences.md) §4).
  - `Version` and `SpecialPages`.
- **`tenant`:** everything else, including `GlobalContributions`, which [0018](../decisions/0018-tenants.md) §8 serves on a tenant for the accounts linked to it.

A `farm` page requested at a tenant base is redirected to the farm base. `Special:Tenants` is the page of the tenant list that `GET /tenancy` returns at the farm base (slug, host, name, status; [18](18-api.md)).

**Where the farm base is also a tenant's base**, the two sets of pages share a host. That is always so on a single-tenant instance, and it may be so on a farm ([0046](../decisions/0046-primary-tenant.md) §7). Names are unique in the registry, so nothing collides.

A `both` page at such a host shows both forms together, with a `scope=tenant|instance` filter that defaults to both. 0046 §7 says special pages "keep their paths". This is how two pages keep one path.

**The auth base** ([0089](../decisions/0089-the-auth-host-and-instance-logins.md) §1, §7; [07](07-actors-and-accounts.md) §2.8) serves only the pages the registry marks `auth = true`: `UserLogin`, `CreateAccount`, `Account` and `UserLogout`, each in its auth form, acting on the instance login; every other page is a 404 there. Each is also a `tenant` page, in its tenant form, and on a single-tenant instance without an auth host the tenant's base is the auth base and serves both forms as one.

## 2. Reports

*Sources: [0047](../decisions/0047-special-pages.md) §4; [0051](../decisions/0051-page-redirects.md) §6; [0072](../decisions/0072-template-mappings.md) §5.*

### 2.1 What a report is

*Sources: [0047](../decisions/0047-special-pages.md) §4.1.*

**A report lists the things that meet a condition, sorted and paged.** Reports include:

- MediaWiki's QueryPage pages: the `qppage` list of `list=querypage` and its unlisted siblings;
- Wikibase's lists (`ItemsWithoutSitelinks`, `ListProperties`, `UnconnectedPages`, `PagesWithBadges`, `EntityUsage`);
- Triplespace's own lists (§3.2).

Feeds ([0020](../decisions/0020-change-feeds.md)), logs, forms and pages about a single thing are not reports. Every report has a `report` table in the registry.

### 2.2 Local graphs by default

*Sources: [0047](../decisions/0047-special-pages.md) §4.2; [0083](../decisions/0083-write-path-in-three-tiers.md) §3.*

**A report reads the tenant's own partitions** (`local`, `pages`, `log`, `actors`, `config` and its file versions) and nothing else by default. It does not read `mirror/*`, `log/{provider}`, `files/{repo}` or any other tenant's partitions. This is the general rule for report pages.

- **Page and file reports are unaffected.** Pages and uploads are always the tenant's own.
- **Entity reports list local subjects.** The rows are local entities, and local assertions where a report is about statements. Conditions are evaluated on the **resolved view**, as a reader sees it, which means on composed rows: an entity report consumes composition events ([03](03-storage-caches-and-search.md) §6) and re-evaluates an entry only when the canonical's composed row changes **and** the cluster has a local member, found by an index on `cluster_id` restricted to local IDs, so a mirror's term changes never fan through the report projection for clusters with no local member. For example:
  - `EntitiesWithoutLabel` lists local entities that have no label in the language. A local item fused with a labelled Wikidata item ([0004](../decisions/0004-identity-clusters-and-equivalence.md) §4) has a label, so it is not listed.
  - `ListProperties` lists local properties.
  - `ItemsWithoutSitelinks` lists local items.

  The report answers "what is missing among the things this wiki made, as its readers see them".
- **Widening takes a `graphs=` parameter** that names source graphs.
  - It is served live only where the report's backing already covers those graphs. `ConstraintReport` is the main case: `view.constraint_violation` covers the resolved view ([0031](../decisions/0031-property-constraints.md) §2, §5), and `IdentityConflicts` (§3.2) is another.
  - Elsewhere, widening must be configured by the instance's operators in its `reports` configuration (§2.3), and a report configured for mirror graphs is always **batch** for that graph set. No live projection is maintained at mirror scale.
- **`ConstraintReport` defaults to the local graph.** Its existing source-graph filter widens it.

### 2.3 Live projections by default; batch by configuration

*Sources: [0047](../decisions/0047-special-pages.md) §4.3, A46, A51; [0083](../decisions/0083-write-path-in-three-tiers.md) §3, §6; [0126](../decisions/0126-every-store-says-how-erasure-and-hiding-reach-it.md) A7.*

Every report has one of three backings:

| Backing | What serves it | Freshness |
|---|---|---|
| `index` | A keyset-paged query over a `view` table and one of its indexes. The report has no rows of its own. | Live, at the lag of the table it reads |
| `projection` | Rows in `view.report_entry` ([03](03-storage-caches-and-search.md) §4.10), maintained incrementally by the `report` projection as the tables it reads change | Live, at that projection's lag; for an entity report, bounded by composition lag |
| `batch` | Rows in `view.report_entry`, recomputed by a scheduled `ops` job | As of the last run |

**No report is batch by default.** The registry gives each report `index` or `projection`, and §2.4 lists them.

**Whether a report is batch is an instance setting, not a tenant's.** The mode exists to manage the instance's load. A small instance runs every report live and needs no setup. A large instance plans batch runs for its expensive reports. That is the operators' call, made where they manage the rest of the instance's capacity.

**Settings live in an instance-scope `config` kind, `reports`** ([23](23-configuration-and-registry.md)). The code is `default`, or a tenant's slug for an override that applies to that tenant only. For example, a farm can run one large tenant's reports in batch while every other tenant stays live. An override replaces the default key by key. The entry holds:

| Key | Meaning | Default |
|---|---|---|
| `batch` | Report names to run as batch. Any `projection` report can be listed. | None |
| `widen` | Report name → the mirror graphs it also covers (§2.2). Each widening is a batch run for that graph set. | None |
| `schedule` | When batch runs start | Daily |
| `batch_limit` | Rows kept per batch report, as MediaWiki's `$wgQueryCacheLimit` | 1,000 |

The settings are written with `ts-config` at the farm base, which is an instance right ([0040](../decisions/0040-instance-prerogatives.md) §9). A tenant's administrators cannot change them. They see each report's mode on the report page and in `GET /reports` ([18](18-api.md)). On a single-tenant instance the operators and the wiki's owners are usually the same people, so nothing changes for them.

Changing a mode writes nothing into any tenant's partitions, so it is not an instance act ([0040](../decisions/0040-instance-prerogatives.md) §1). When a report moves from live to batch, its next run fills its rows. When it moves from batch to live, the `report` projection rebuilds its rows for that tenant by the named operation "rebuild projection P for tenant T from `view`" ([03](03-storage-caches-and-search.md) §6), which a view-derived projection has and a log-replayed one does not.

A batch report's page says when it was computed, as MediaWiki's cached reports do, and a live entity report says beside its "computed at" how far composition is behind, since its freshness is bounded by composition lag. `list=querypage` returns `cached`, `cachedtimestamp` and `maxresults` for a batch report.

**How the projection keeps up.**

- The `report` projection is a **view-derived** projection and a **tier-3 consumer** ([03](03-storage-caches-and-search.md) §6): it is populated by a scan of the `view` tables it reads, never by a log replay, and it consumes events — "entity X composed to version N" for entity reports, the page projection's and the refresh job's row changes for page reports — in its own queue, at its own rate, in no write's transaction, and it is off during bootstrap and bulk modes until the operator turns it on. Each event recomputes only the entries its key affects. For example, a new `page_link` row to a missing title adds one to that title's `WantedPages` count, and a composition event for a canonical with no local member touches nothing (§2.2).
- Report entries are part of no write's own rows but an erasure's. An erasure that takes a page's rows, a thread's links or a talk page recomputes the entries of every title and category those rows named in its own unit of work (0047 A46; 0126 A7; [03](03-storage-caches-and-search.md) §9.6), since a report would otherwise list a title that only the erased text named until the worker ran. The lag of everything else is reported with the other consumers', on the report page and in `GET /reports`.
- Some inputs are written by the refresh job rather than by the page projection ([0042](../decisions/0042-template-expansion-and-parsoid.md) §10): `transclusion`, `entity_usage`, and the render-owned rows of links and categories under expansion. The refresh job's rows are events to the report projection like any other.

- The first reader of a tenant's reports turns them on and builds them ([0047](../decisions/0047-special-pages.md) A51). Turning them on queues the build as work of its own, marked as a restriction's work is ([03](03-storage-caches-and-search.md) §6.1), and the build that is done takes it from the queue. Until then the reports are read by the queries that build them (§2.5), and where the first build fails, or its process ends, the worker makes it.

**Rebuilds.**

- `projection` entries are a function of the `view` tables they read, and are rebuilt from those tables, per tenant where asked, never from the log.
- `batch` entries are a dated snapshot. A rebuild empties them, and the next run fills them.

As with 0042 §10's tables, this is stated rather than left to be assumed.

### 2.4 The reports

*Sources: [0047](../decisions/0047-special-pages.md) §4.4; [0051](../decisions/0051-page-redirects.md) §6.*

The columns `len`, `latest_at`, `revisions` and `random` of `view.page` and `last_active` of `view.actor` that the index-backed reports read are in [03](03-storage-caches-and-search.md) §4.5.

**Index-backed:**

| Report | Reads |
|---|---|
| `AllPages`, `PrefixIndex` | `view.page (ns, title)` |
| `Categories`, `TrackingCategories` | `view.category`; 0042 §9's tracking-category names |
| `ShortPages`, `LongPages` | `view.page.len` |
| `AncientPages` | `view.page.latest_at` |
| `FewestRevisions`, `MostRevisions` | `view.page.revisions` |
| `NewPages` | Creations in `view.activity`, with the `patrolled` filter ([0023](../decisions/0023-moderation.md) §6) |
| `ProtectedPages`, `ProtectedTitles` | `view.acl`; reserved rows in `view.page` (0023 §10) |
| `ListFiles`, `NewFiles`, `MIMESearch`, `FileDuplicateSearch` | `view.file`, `view.file_version` ([0039](../decisions/0039-files-and-media.md) §20) |
| `ListUsers`, `ActiveUsers` | `view.actor`; `view.actor.last_active`; active means within `$wgActiveUserDays`, default 30 |
| `ListProperties` | `view.entity` by type and datatype |
| `EntityUsage` | `view.entity_usage` ([0043](../decisions/0043-lua-modules.md) §10) |
| `PagesWithBadges` | `view.sitelink` for the tenant's own host ([0038](../decisions/0038-page-metadata-and-categories.md) §6) |
| `ConstraintReport` | `view.constraint_violation` ([0031](../decisions/0031-property-constraints.md) §5) |
| `Corrections`, `IdentityConflicts` | `view.correction`; `view.link` (§3.2) |
| `SitelinkConflicts` | `view.sitelink`: the tenant's links by URL, against the mirrored ones (§3.2) |
| `DeniedSitelinks` | `view.sitelink`: the tenant's links whose host a list refuses (§3.2) |
| `Random`, `RandomInCategory`, `RandomRootpage` | `view.page.random`, as MediaWiki's `page_random` |
| `ListRedirects`, `BrokenRedirects`, `DoubleRedirects`, `RandomRedirect` | `view.redirect` joined to `view.page` ([0051](../decisions/0051-page-redirects.md) §6) |
| `PagesWithProp` | `view.page_prop` ([0055](../decisions/0055-templatestyles-templatedata-and-page-properties.md) §6) |

`check_adrs.py`'s check 5 (§1.1) is case-sensitive on canonical names.

The four redirect reports list, in turn: every redirect with its target (`view.redirect` joined to `view.page`); redirects whose `target_page_id` is null and that are not external (the same); redirects whose target is itself a redirect, with the final target (`view.redirect` self-joined); and one redirect at random, as `Special:Random` picks a page (`view.redirect`). All four read local graphs by default, as every report does (§2.2), and each is index-backed and live (§2.3's `index` row).

**Projection-backed:**

| Report | Entry key and sort |
|---|---|
| `WantedPages`, `WantedCategories`, `WantedTemplates`, `WantedFiles` | A missing target; links, members, transclusions or uses to it |
| `MostLinkedPages`, `MostLinkedCategories`, `MostTranscludedPages`, `MostLinkedFiles`, `MostCategories` | A page or file; the count |
| `DeadendPages`, `LonelyPages` | A page with no outgoing links; a page with no incoming links and no transclusions |
| `UncategorizedPages`, `UncategorizedCategories`, `UncategorizedTemplates`, `UncategorizedFiles` | A page in no category |
| `UnusedCategories`, `UnusedTemplates`, `UnusedFiles` | A category with no members; a template nothing transcludes; a file nothing uses |
| `ListDuplicatedFiles`, `MediaStatistics` | A hash with more than one current file; a MIME type and its count and bytes |
| `ItemsWithoutSitelinks` | A local item with no sitelink |
| `EntitiesWithoutLabel`, `EntitiesWithoutDescription` | A local entity and a language, for each language in `reports.term_languages` (default: the content language). Other languages are added to the setting, not computed on request. |
| `UnconnectedPages` | A main-namespace page with no item paired through 0038 §6's own-host sitelink |

`reports.term_languages` is a tenant `site` setting, by the rule for a dotted key named without a scope; it is not one of the keys of the instance `reports` kind in §2.3.

Reports about templates are listed on every tenant, since the Template namespace always holds pages (0042 §3, A19).

### 2.5 Who sees what

*Sources: [0047](../decisions/0047-special-pages.md) §4.5, A47, A48, A49, A50; [0126](../decisions/0126-every-store-says-how-erasure-and-hiding-reach-it.md) A51, A57, A69, A75, A80.*

**Report entries are stored in their public form** ([0014](../decisions/0014-caches-and-search.md) §1, principle 3). Nothing behind a `read` ACL becomes an entry: deleted pages and entities, hidden names, and pages in a namespace with a read ACL.

A report never lists what an anonymous reader could not see. Every viewer sees the same report, as on MediaWiki. When a restriction is written on a page or lifted, the entries recomputed are those of the page, of its subpages, of their talk pages (0047 A48) and of the threads homed on any of them, each one's title, link targets and categories: a thread is a page of its own that is hidden and shown with its home ([09](09-security-and-moderation.md) §4.4), and a title that only its posts link to leaves the reports with it ([0047](../decisions/0047-special-pages.md) A47). Hiding the text a page shows takes its links and categories ([09](09-security-and-moderation.md) §6.3), so the entries of each title and category it named are recomputed too, and again when the text is shown (0126 A69). On a tenant whose graphs are private, the report page itself is behind the graph ACL ([0016](../decisions/0016-permissions-and-access-control.md) §4).

**A restriction reaches a report at once** ([0047](../decisions/0047-special-pages.md) A49). The entries are recomputed by the worker, from the work the restriction queues. While that work waits, a report is not read from its entries, which may still name what was hidden: the query that builds the report's entries is run instead, under the restrictions as they stand, in the entries' order. So the rows, their counts and the paging are those the worker is about to store. `GET /reports` and `GET /reports/{name}` then give no `row_count`, since a count of the entries would tell of what is hidden. Restrictions are rare beside edits and the worker follows within seconds, so few reads pay for the query; an edit's work, which hides nothing, leaves a report on its entries. An erasure can put work for the whole tenant in place of what the queue held by title and category ([03](03-storage-caches-and-search.md) §9.9), and the reports are read by the query while that waits too.

**A stored entry is given only while something public names it** (0126 A80): a public page that bears the title, a link to it from one, or, for a category, a public member. The statement that reads the entries asks it of the tables they are made from. The work an edit queues for the title it took out of a page may still wait, or have been given up on or thrown away by an operator, when the page or its older text is hidden, and the entry then stays with nothing in the queue that says so ([03](03-storage-caches-and-search.md) §6.1). An entry that fails is left out of the rows, so a page of a report can hold fewer than were asked for and be followed by others; whether others follow is told by the entries read. A count beside an entry that stays, and `row_count`, can be those from before the edit until its work is applied, as they are while any edit's work waits.

**The readers who ask for one report at once share one run of the query** ([0047](../decisions/0047-special-pages.md) A50). It reads every page of the tenant, up to a second for fifty thousand of them, and each reader running it alone would keep a connection for as long as all of them take together. A server process runs it once for a block of five hundred rows and those after it that a page of the report can reach, and gives each reader who comes meanwhile the rows it asked for. A run that began before a hiding, a restriction or an erasure is not shared with a reader who comes after, since the tenant's L0 epoch, which each of them moves, is part of what is shared. Nothing is kept once the readers have it. Work that keeps failing leaves the reports read so until it is applied, and is tried for as long as that takes ([03](03-storage-caches-and-search.md) §6.1; 0126 A75).


### 2.6 Reports that are not special pages: template-mapping runs

*Sources: [0072](../decisions/0072-template-mappings.md) §5.*

Each template-mapping run ([13](13-mirrored-pages.md)) reports, per mapping: calls matched, statements written, values a parser could not read, unmapped strings, malformed calls and duplicate parameters, each with examples. They are on the job's page and in `GET /extraction/{source}`, not on a report page of the kind §2.1 describes.

## 3. Wikibase compatibility forms, identity and correction pages

*Sources: [0047](../decisions/0047-special-pages.md) §5, §6.*

### 3.1 Wikibase compatibility forms

*Sources: [0047](../decisions/0047-special-pages.md) §5, A54, A55.*

The forms are `NewItem`, `NewProperty`, `SetLabel`, `SetDescription`, `SetAliases`, `SetLabelDescriptionAliases`, `SetSiteLink`, `MergeItems` and `RedirectEntity`. Each is served at its Wikibase address, with Wikibase's subpage and query forms (`Special:SetLabel/Q42/en`, `Special:SetSiteLink/Q42/enwiki`, `?id=…&language=…`), because tools and gadgets link to them.

**They are server-rendered forms that need no JavaScript.** [0034](../decisions/0034-frontend-stack.md) §10 gives older browsers the server-rendered pages without components. That leaves those browsers without the statement UI's editing, and these forms are their editing path.

**They write through the same handlers as `wbsetlabel`, `wbsetsitelink`, `wbmergeitems` and the rest** (0034 §1.5). Permissions, edit filters, rate limits and base offsets are therefore the same as for the API. The forms show the current value and nothing else, so they are not a second renderer of entities (0034 §1.3).

- **On a foreign entity,** `SetLabel`, `SetDescription` and `SetAliases` write a local term correction ([0002](../decisions/0002-source-graphs-and-mass-ingest.md) §7; kind `term` in `view.correction`). `SetSiteLink` writes a local sitelink ([0026](../decisions/0026-sitelinks.md)). Both are what the statement UI writes for the same edit.
- **`NewItem` and `NewProperty`** are the targets of the **New** menu (0010 §2).
  - They take Wikibase's `label`, `description`, `aliases` and `lang`.
  - They also take a Triplespace parameter, `statement={property}:{value}`, repeatable, which prefills statements. [0029](../decisions/0029-resolver-namespaces.md) §3's "Create an item with this DOI" opens `NewItem` with the resolver's property and key filled in.
  - `NewProperty` needs `property-create` and a `datatype`, one of those the API registers (`siteinfo`'s `wikibase-propertytypes`). It offers exactly those, and `Special:ListDatatypes` lists the same ones in the same order (0047 A26).
- **`MergeItems`** (`fromid`, `toid`, `ignoreconflicts`, `summary`):
  - **Two local entities:** Wikibase's merge. Content moves to the target, the source is emptied and becomes a redirect, and both get ordinary revisions ([0011](../decisions/0011-logs.md) Context).
  - **Two foreign entities in one namespace:** a local `redirect` ([0004](../decisions/0004-identity-clusters-and-equivalence.md) §2). What the tenant has added to the source moves to the target with it ([18](18-api.md) §2.5); upstream's content is not moved.
  - **Across namespaces:** refused with `ts-cross-namespace-merge`, since an item is never redirected to another namespace's. The form asks `wbmergeitems` for that refusal (`ts-nolink`, [18](18-api.md) §2.5), which without it links the two. The page that says so has a button, **Link as the same item**, that writes the `same-as`, for a holder of `ts-link`.
  - **A conflict** is named as the API names it, and only then does the form show a checkbox to go past that kind of conflict, which is `ignoreconflicts`. `ignoreconflicts` in the address ticks it from the start.
  - Needs `item-merge`.
- **`RedirectEntity`** (`fromid`, `toid`, `summary`) writes a `redirect` (0004 §9), including the cross-namespace property redirect amended there on 2026-09-27. Needs `item-redirect`, or `ts-linkproperty` for a property.
- **Neither acts on an address:** the parameters fill the form, and only the form, sent with its token, writes. It comes back saying what was done, with links to both entities. That includes a merge that left something on the source, which is then no redirect, and a link that is held ([04](04-entities-and-identifiers.md) §4.11).

### 3.2 Identity and correction pages

*Sources: [0047](../decisions/0047-special-pages.md) §6, A52, A53, A55; [0026](../decisions/0026-sitelinks.md) §3, §4.*

Three pages give addresses to things 0002 and 0004 already describe, a fourth lists the sitelinks a local one hides, and a fifth lists proposals:

- **`Special:LinkEntities`** is the form for `same-as`, `different-from` and `equivalent-property` ([0004](../decisions/0004-identity-clusters-and-equivalence.md) §9). It needs `ts-link`, and `ts-linkproperty` for `equivalent-property`, and counts in the `link` rate class ([0024](../decisions/0024-subsidiary-accounts.md) §5). It is prefilled from a conflict row.
- **`Special:IdentityConflicts`** is 0004 §10's review list. It shows held links (`view.link` with `status = 'held'`) and the duplicate-key conflicts of [0009](../decisions/0009-keyed-entity-types-and-domain.md) §9.
  - Each row offers 0004 §10's resolutions as actions: a local `same-as`, `different-from`, a merging `redirect`, or deprecating the source statement.
  - By §2.2's rule it lists conflicts that involve the tenant's own records or entities it has local assertions on. `graphs=all` lists every held link in the tenant's view. That is live, because the table already holds them.
- **`Special:Corrections`** is 0002 §7's maintenance list of local corrections.
  - It can be filtered by state (`active`, `redundant`, `dangling`; [0003](../decisions/0003-statement-ui.md) §4), kind (`rank`, `suppress`, `term`) and upstream graph.
  - It offers **Retire** for redundant corrections, singly or in bulk, and review for dangling ones.
  - 0002 §7 notes that this list "doubles as a list of fixes to report upstream": its export per upstream graph is **Propose**, which opens a proposal thread per subject for the selection ([0067](../decisions/0067-proposals.md) §4; [14](14-discussions.md)).
- **`Special:SitelinkConflicts`** lists the mirrored sitelinks that are not shown because an item of the tenant's links to the same page ([06](06-statements-and-properties.md) §4.5; [0026](../decisions/0026-sitelinks.md) A16).
  - Each row names the mirrored item, the local item that has the page, and the URL the mirror has for the page, in the order of the URLs. For one of the tenant's own pages that is its title's URL, or that of a title that redirects to it, where the local link is stored by the page's address ([06](06-statements-and-properties.md) §4.6; [0026](../decisions/0026-sitelinks.md) A25). It is live, over the tenant's own links.
  - It is a report like any other (§2): `list=querypage` and `GET /reports/SitelinkConflicts` serve it in its public form, so a row with a hidden item on either side is not listed (§2.5). A link that lost to another mirror's is not on it, since no record of the tenant's made it so.
  - An editor settles a row by merging or linking the two items, by taking the local link away, or upstream.
- **`Special:DeniedSitelinks`** lists the tenant's own sitelinks that are not shown because the farm's list or the tenant's refuses their host ([06](06-statements-and-properties.md) §4.4; [0026](../decisions/0026-sitelinks.md) A18).
  - Each row names the item and the page's URL, in the order of the URLs. It is live, and follows the lists from the moment they change. It is a report like any other (§2), so a row whose item the reader may not see is not listed (§2.5).
  - An editor settles a row by taking the link away, or whoever keeps the list by permitting the host. A mirror's links are not on it, since no edit of the tenant's can remove them.
- **`Special:Proposals`** lists the tenant's proposals by state, destination wiki and proposer ([0067](../decisions/0067-proposals.md) §7).

All five are in the `identity` group of `Special:SpecialPages`.

## 4. Special:Nuke, Special:Export and Special:Import

*Sources: [0047](../decisions/0047-special-pages.md) §7, §8.*

### 4.1 Special:Nuke

*Sources: [0013](../decisions/0013-postgres-storage.md) A137; [0023](../decisions/0023-moderation.md) A35; [0047](../decisions/0047-special-pages.md) §7, A42, A44; [0104](../decisions/0104-batches-and-the-job-runner.md) A24; [0117](../decisions/0117-rollback.md) A8; [0118](../decisions/0118-enforcement-below-the-handler.md) A36.*

**MediaWiki's Nuke** lists pages that one user created, taken from recent changes, and deletes the selected pages one deletion at a time. It takes `target`, `pattern`, `namespace` and `limit`, and needs the `nuke` right, held by `sysop` ([09](09-security-and-moderation.md) §8.6). Triplespace serves `Special:Nuke` at that address with that right and those parameters. It extends Nuke in three ways that the log makes cheap.

**What it covers.** Everything the target did on the tenant, by kind:

| The target's contribution | What Nuke does |
|---|---|
| A page, thread or local entity it created | Deletes it: a `read` ACL naming the deletion group ([0023](../decisions/0023-moderation.md) §4). With `deletetalk`, the talk page too. One whose own restrictions, or with `deletetalk` its talk page's, keep `delete` from whoever asked is left and listed ([0104](../decisions/0104-batches-and-the-job-runner.md) A24). |
| A file it uploaded first | Deletes the file page (0039 §9) |
| A new version of someone else's file | Reverts the file to the previous version ([0039](../decisions/0039-files-and-media.md) §2, `upload/revert`) |
| Change sets on others' entities, or on page statements ([0038](../decisions/0038-page-metadata-and-categories.md) §1) | Rolls back, as for text edits: where the target's records are the latest, the operations that restore the state the previous other actor left. Otherwise the entity is listed and left alone. |
| Text edits to others' pages | Rolls back, restoring the latest revision by another actor, where the target's edits are the latest. Otherwise the page is listed and left alone, as rollback does. |
| Posts in others' threads | Hides the post's `text` part with a `record` ACL (0023 §5), since only a whole thread is deleted ([0019](../decisions/0019-discussions.md) §1) and a post's text is its record's `text` part (0019 §4) |
| Edit summaries, optionally | Hides the `comment` part of each of the target's records under the selected pages, threads and entities, those that stay included. Needs `deleterevision`. |

Foreign entities are never deleted (0023 §1). The target's local assertions about them are reverted, and upstream's content is untouched.

**Who it targets.**

- An account, by default together with its subsidiaries ([0024](../decisions/0024-subsidiary-accounts.md) §1), so that a spammer's bots go with it. Temporary accounts are accounts. A record whose author is hidden on it is not the account's here, as in a rollback ([09](09-security-and-moderation.md) §6.7; [0117](../decisions/0117-rollback.md) A8): it is neither listed nor undone, since the list would tell whose it is, and a page whose latest record is one is listed as edited since.
- Alternatively a **change tag**. An `oauth:{slug}` tag ([0025](../decisions/0025-oauth-server.md) §4) cleans up after a tool that misbehaved.
- IP addresses are private state ([0016](../decisions/0016-permissions-and-access-control.md) §3) and are not a target.

**When.** The window defaults to the recent-changes window, `rc.max_age` (0010 §7), up to the newest record, whatever its time ([0013](../decisions/0013-postgres-storage.md) A137). MediaWiki's Nuke can see no further back than that, because it reads `recentchanges`. Here the log is complete, so the window can be extended to the target's whole history: for an account, `view.activity` by actor over the window; for a change-tag target, `view.activity` through the GIN index on its `tags` column ([03](03-storage-caches-and-search.md) §4.6), so a tag's whole history is one index scan. `pattern` (a title pattern) and `namespace` narrow it further.

**How it runs.**

1. **Preview.** The page lists every candidate, grouped by the kinds above, with counts and a checkbox each, all checked as in MediaWiki. Candidates that will be left alone are marked with the reason, such as a page edited since.
2. **Confirm.** Above `nuke.confirm_threshold` items (`site` setting, default 500), the form asks for the target's name to be typed, as the snapshot safety threshold does ([0002](../decisions/0002-source-graphs-and-mass-ingest.md) §8.4).
3. **One job.** Submitting starts a job with mode `nuke` ([0011](../decisions/0011-logs.md) §6.3; [16](16-logs-feeds-and-notifications.md)).
   - Its actor is a subsidiary the administrator operates, as every job's actor is ([07](07-actors-and-accounts.md) §4.6). Its parameters are the target, the filters, the window, the selection and the reason.
   - Every record it writes carries the job ID in its attestation: ACLs in the tenant `log`, inverse change sets, page records and record ACLs.
   - Each write goes through the write path as the administrator's own would, and needs the right it would need by itself: a rollback `edit` and `rollback` on the page or the entity, a deletion `delete`, a hiding `deleterevision` ([0118](../decisions/0118-enforcement-below-the-handler.md) A36; [09](09-security-and-moderation.md) §9.5). What it may not write is left alone and listed with the right it needs.

**What others see.**

- Recent changes shows **one row** for the job (0010 §7). A patroller marks it once (0023 §6).
- The deletion log still gets one `delete/delete` event per deleted page, each tagged `job:{id}`. A tool reading `list=logevents` sees what it would see after MediaWiki's Nuke.

**Undo.** **Revert this job…** on the job's page (0010 §9) does three things:

- retires the ACLs the job wrote;
- appends the inverse of its inverse change sets;
- restores the revisions it rolled back where nobody has edited since, and lists the rest.

It needs `ts-revertjob` and, because it retires deletions, `undelete`.

**Blocking is separate.** A block is an actor record with its own form ([0016](../decisions/0016-permissions-and-access-control.md) §3). The Nuke page links to `Special:Block` for the target and, to a holder of `block`, offers **Block after nuking**: once the job is queued the administrator lands on that form with the account filled in and a notice naming the job, in place of the job's page. Nothing is blocked until that form is submitted.

The REST routes `GET /nuke/preview` and `POST /nuke`, and the revert `POST /jobs/{id}/revert`, are in [18](18-api.md).

**As the routes take it.** `target` is a user name or an actor key, `from` and `until` are timestamps, `pattern` is a `LIKE` pattern (`%`, `_`) matched against a page's title without its namespace, a thread's subject and an entity's ID, and `namespace` keeps only that namespace's pages and threads, so entities are left out when one is given. Each candidate has an ID (`page:{id}`, `thread:{id}`, `entity:{id}`, `post:{partition}:{offset}`), a group (`created-page`, `created-thread`, `created-entity`, `edited-page`, `edited-entity`, `post`), the count of the target's records it stands for, and `left` with the reason where it will be left alone. `POST /nuke` takes the same fields with `select` (the IDs to act on, all where absent), `reason`, and `confirm`, the target's name again, above `nuke.confirm_threshold`; it refuses a selection with nothing to act on. Two flags are off unless sent: `deletetalk`, with which the talk page of each page or entity the job deletes goes under the same ACL (a thread has none), and `hide_summaries`, which is refused with `permissiondenied` for a caller without `deleterevision`. The job computes the candidates again when it runs and acts on those of the selection that still are, so what changed in between is left alone and listed. Its finish record carries `nuke`: the counts `deleted`, `rolled_back`, `hidden` and `summaries`, and `left`, each item with its reason. Summaries are hidden after the groups are acted on, one record at a time: the `comment` part of each of the target's edits in the window under a selected page, thread or entity, whether the job deleted it, rolled it back or left it alone. A candidate outside the selection keeps its summaries.

**Restricted targets.** Nuke is no way round a confidential restriction ([09](09-security-and-moderation.md) §5.3).

- What a confidential restriction keeps from the administrator is no candidate. The preview does not list or count it, a pattern cannot find it, and the job, which reads as its actor does, leaves it alone and says nothing of it.
- Where the administrator may read a restricted target, Nuke acts on it as on any other. What the job writes where everyone reads names no such target: an item of the finish record's `left` that is under a confidential restriction carries its ID and reason and an empty title.
- A deletion the job writes goes over the target's ACL as it stands, as `action=delete` writes it ([09](09-security-and-moderation.md) §5.2). The target's other restrictions stay, and a confidential one is kept beside the deletion group, so the deleted target stays absent outside its group and its deletion event with it. Reverting a job ([0010](../decisions/0010-site-ui.md) §9) deletes what the job created in the same way.

**Edits to others' entities are rolled back as text edits are:** where the target's records are the latest under the entity, the operations that take it back to the state the previous other actor left; otherwise the entity is listed and left alone. With subsidiaries, the run of latest records by the account and its subsidiaries together is one run. For a change-tag target, edits are listed and left alone, since a rollback undoes an actor's run; what the tag's records created is deleted and their posts are hidden.

**As the page draws it.** The page opens with a form for the account or the change tag, the title pattern, the namespace, the window and whether subsidiaries go with the account. Once one is named it lists the candidates under a heading per group, each with a checkbox that starts ticked and the count of records it stands for; what will be left alone has its reason in place of a box. Below are the reason, the name to type again where the list is above the threshold, three options, each off until ticked (the talk pages too; hide the edit summaries, shown to a holder of `deleterevision`; **Block after nuking**, shown for an account to a holder of `block`), the button that starts the job and, for an account, a link to `Special:Block`. Starting the job lands on its page at `Special:Jobs`, which shows the counts and what was left alone, or with **Block after nuking** on `Special:Block/{account}?nuked={job}`.

### 4.2 Special:Export

*Sources: [0006](../decisions/0006-log-integrity-and-erasure.md) A83; [0047](../decisions/0047-special-pages.md) §8.1, A37; [0126](../decisions/0126-every-store-says-how-erasure-and-hiding-reach-it.md) A25, A78; [0130](../decisions/0130-leaving-for-mediawiki.md) §7.*

**`Special:Export` keeps MediaWiki's form and parameters:**

- a list of titles;
- `addcat` with a category, and, where the `site` setting `export.from_namespaces` is on (MediaWiki's `$wgExportFromNamespaces`), `addns` with a namespace; each adds up to MediaWiki's page-list limit, 5,000 pages ([0047](../decisions/0047-special-pages.md) A35);
- `curonly` or full history;
- `templates`;
- `wpDownload`; without it the file is shown rather than saved.

The form reads what the wiki allows (`export.from_namespaces`, `export.history`) from `meta=siteinfo`'s `triplespace.export`, and is offered under the `export` capability. `action=query&export` and `exportnowrap` give the same output: the page set's current revisions, as MediaWiki exports them, `exportnowrap` sending the document bare as `text/xml`; `exportschema` is accepted, 0.11 always written ([0047](../decisions/0047-special-pages.md) A35). `addcat` lists the category through `list=categorymembers`.

**The default format is MediaWiki XML**, export schema version 0.11, which carries content models and slots.

- **It is written for a stock MediaWiki.** What only Triplespace has is written as what MediaWiki or Wikibase has in its place ([08](08-tenants-and-instances.md) §6.10), so that `Special:Import` and `importDump.php` read the document to its end, which one page of a model they do not know would stop. So a table is a `json` page and a Markdown page a `text` one, wherever the document goes, another Triplespace included: `records` (§4.4) is the format that keeps what is Triplespace's.

- **Pages.** Each page record is a `<revision>`, with the content model and format the revision had ([0041](../decisions/0041-content-models.md)), or the model that stands for it in MediaWiki: the `create`'s model, then each `edit`'s change, walked as the records are written, the page's current model standing where the records that set it are withheld; `<origin>` is the revision's own ID and `<sha1>` is computed over the text ([0047](../decisions/0047-special-pages.md) A35, A37).
  - A part hidden from the viewer is written as MediaWiki writes revision-deleted content (`<text deleted="deleted"/>`, and likewise `comment` and `contributor`). An erased part is written the same way. What is hidden is decided as the `records` format decides it (§4.4): a record withheld whole is left out, and a page or entity with nothing left is reported missing, as one that does not exist is ([0047](../decisions/0047-special-pages.md) A35).
  - Full history is governed by `export.history` (default on) and `export.max_history` (revisions per page, default 1,000), MediaWiki's `$wgExportAllowHistory` and `$wgExportMaxHistory`.
- **Templates and modules.** With `templates`, the pages that `view.transclusion` lists for the selection ([0042](../decisions/0042-template-expansion-and-parsoid.md) §10) are added. Until `view.transclusion` is built, the parameter is accepted and the response says that no templates were added, rather than refusing or guessing ([0047](../decisions/0047-special-pages.md) A33).
- **Local entities** are exported as Wikibase exports entity pages. The model is `wikibase-item` or `wikibase-property` (a lexeme's or a keyed type's otherwise, with its namespace). Each revision is one local change set, and its text is the canonical JSON of the entity's **local-graph** state at that revision ([wikibase-compat.md](../api/wikibase-compat.md)), read by the export job as one row of `view.entity_revision` per revision ([18](18-api.md) §1.3) and folded into the XML there, never on the request path; until the job exists, the streaming export reads the rows on the request path, as `records` does ([0047](../decisions/0047-special-pages.md) A35). A local redirect's text is Wikibase's `{"entity", "redirect"}`. The revisions exported per entity are capped by a separate limit, lower than `export.max_history` for pages, since each entity revision is a whole state rather than a text. A MediaWiki Wikibase with free IDs can import them, which is the reverse of adoption ([0035](../decisions/0035-adopting-a-wikibase.md); [05](05-providers-and-ingest.md)).
- **Another wiki's entities are written as stand-ins**, local entities with numbers of their own ([08](08-tenants-and-instances.md) §6.10): those the exported entities name, and one asked for by its ID that the tenant has made statements about. Their own content is upstream's and is not exported; `Special:EntityData` serves their resolved view. The pages that give them their upstream IDs are left out, since the wiki that reads the document has no namespace for them.
- **Talk pages** are wikitext, with a revision for each revision of their threads that the reader may read, under the limits of a page's history; a thread asked for by its own title is a page of its own.
- **Mirrored pages** are written as their latest revision, marked foreign ([13](13-mirrored-pages.md) §2.6), once the `pages/{repo}` partition is projected; it is not yet, so none is written ([0047](../decisions/0047-special-pages.md) A35).
- **Files.** With `files`, file versions are added as `<upload>` elements with their contents, which 0039 §14's import accepts ([12](12-files-and-media.md)). The total is capped by `export.max_bytes`. Over the cap, URLs are written in place of contents.
- **Not in the XML:** page statements ([0038](../decisions/0038-page-metadata-and-categories.md) §1), which no Wikibase slot carries and which the XML never carries as a slot of its own: they travel in `records` only (§4.4; [0047](../decisions/0047-special-pages.md) A32) until they are built and have a form here ([08](08-tenants-and-instances.md) §6.10).

The `export.*` settings are tenant `site` settings, by the rule for a dotted key named without a scope ([23](23-configuration-and-registry.md)).

The `records` format of §4.4 is the second format the page offers.

**Size.**

- An export up to `export.sync_revisions` (default 5,000 revisions) streams. The defaults, 5,000 here and 1,000 for `export.max_history`, stand, as tenant settings a tenant raises ([0047](../decisions/0047-special-pages.md) A34).
- A larger one becomes an export job of the runner's ([16](16-logs-feeds-and-notifications.md) §2.2; [0104](../decisions/0104-batches-and-the-job-runner.md) A9), for a reader who is signed in: `POST /export` answers `202` with the job and the URL of its file, and the page says so, naming the job. Queuing is a write, where an export answered in place is a read: with a session it needs the session's CSRF token, which the form of a signed-in reader carries ([0104](../decisions/0104-batches-and-the-job-runner.md) A10). `Special:Export?job={id}` then serves the file once the job has finished, to the account that asked and to nobody else, with no credential that reads less than the file was made with ([09](09-security-and-moderation.md) §9.5; 0126 A78), and until then says what has become of the job. The file is kept `export.keep_days` days (7 by default), or until an erasure on the wiki, after which the export is asked for again ([03](03-storage-caches-and-search.md) §9.9; [0126](../decisions/0126-every-store-says-how-erasure-and-hiding-reach-it.md) A25). A reader who is not signed in is told to narrow the list, as is anyone on a server that keeps no blob store. A job whose file would lack a record the log has lost fails, naming it, and keeps no file; this holds for both formats ([0006](../decisions/0006-log-integrity-and-erasure.md) A83; [01](01-log-and-records.md) §8.3).
- Exports count in a rate class of their own, `export` ([0024](../decisions/0024-subsidiary-accounts.md) §5; [07](07-actors-and-accounts.md) §6.2), default 30 / 300 per hour for `user` / `bot`.
- Export needs only `read`, and every response is redacted per viewer ([0012](../decisions/0012-api-requirements.md) §8). A queued export is redacted for the request that queued it.

`POST /export` and `GET /export/{id}` are in [18](18-api.md). `POST /export` takes the XML's selection as it takes the `records` one (§4.4), with `categories`, `namespaces` (refused where `export.from_namespaces` is off) and `templates` besides; it plans the selection before the first byte, so a refusal comes as a status, then streams `application/xml`, naming in `x-export-missing` how many titles it left out and in `x-export-notice` what it has to say, the `templates` notice written into the document too, as an XML comment after `<siteinfo>` ([0047](../decisions/0047-special-pages.md) A35). The writer and reader are `scatter-mediawiki-xml` ([22](22-crates-and-stack.md) §2.1), the assembly `triplespace-rdf`'s.

### 4.3 Special:Import

*Sources: [0047](../decisions/0047-special-pages.md) §8.3, A36, A38; [0008](../decisions/0008-namespaces-and-document-pages.md) §9, A49, A50; [0104](../decisions/0104-batches-and-the-job-runner.md) §4.*

**`Special:Import` is the form for [0008](../decisions/0008-namespaces-and-document-pages.md) §9's import job** ([10](10-pages-and-content-models.md) §6), offered under the `import` capability and restricted to `import` ([0047](../decisions/0047-special-pages.md) A36).

- **Upload an XML file** (`importupload`), or **import from another wiki** named by a site alias of `sites.toml` ([0026](../decisions/0026-sitelinks.md) §2) in place of MediaWiki's interwiki sources (`import`), with `fullhistory` and `templates` passed to that wiki's `Special:Export`; a reason, recorded with the job; and the prefix the imported authors carry, `imported` by default ([10](10-pages-and-content-models.md) §6.1).
- It runs the template census first and shows its report ([10](10-pages-and-content-models.md) §6.2): the file's pages and revisions, what will be imported, converted or refused, the titles that already exist, the templates the file lacks and the calls outside the registry. On confirmation it runs the job through `action=import` and shows the job's report: the counts, each page with what it got, the talk pages converted, what was left out, and the link to the job's page, `Special:Jobs/{id}` ([0008](../decisions/0008-namespaces-and-document-pages.md) A49). A file of more than `import.sync_pages` pages (100 by default) is queued for the runner instead, and the page says so and links the job, which shows its progress and then its report ([0104](../decisions/0104-batches-and-the-job-runner.md) §4; [16](16-logs-feeds-and-notifications.md) §2.2).
- The site keeps nothing between requests: an uploaded file of up to 8 MB rides along the confirmation as a hidden field, a larger one is asked for again, and a page of another wiki is fetched again ([0047](../decisions/0047-special-pages.md) A38).
- A title that already exists takes the file's revisions into its history as MediaWiki does, and an entity page in the file is refused by the census unless the source is the adopted wiki ([10](10-pages-and-content-models.md) §6.4; [0008](../decisions/0008-namespaces-and-document-pages.md) §9, A48).
- It accepts MediaWiki XML only. Data moves between instances by a tenant move ([0018](../decisions/0018-tenants.md) §10) or verified sync ([0022](../decisions/0022-federation.md)), not by importing `records`.
- **`action=import`** is MediaWiki's module over the same job ([18](18-api.md) §2.3): `xml` as a multipart upload, `interwikisource` and `interwikipage`, `fullhistory`, `templates`, `summary`, `interwikiprefix` and `tags`; `census` answers the census and imports nothing; `namespace` and `rootpage` are warned about. The response adds `job` to MediaWiki's `import` list, naming the registered issuer the source resolved to ([10](10-pages-and-content-models.md) §6.1), its status and its page; over `import.sync_pages` pages the job is `queued` for the runner and nothing else is answered ([0104](../decisions/0104-batches-and-the-job-runner.md) §4). An upload or a fetched export is at most the wiki's `import.max_upload`, 100 MB by default, reported as `triplespace.import` in `meta=siteinfo`; the server's request body limit, 1 GB, is its ceiling ([0047](../decisions/0047-special-pages.md) A38).

### 4.4 The `records` export

*Sources: [0006](../decisions/0006-log-integrity-and-erasure.md) A80; [0047](../decisions/0047-special-pages.md) §8.2.*

**The `records` format is verifiable.**

- It contains the selected pages' and local entities' records from `pages` and `local`, each with an inclusion proof against the latest checkpoint. It also carries that checkpoint and the key-chain records needed to check it ([0006](../decisions/0006-log-integrity-and-erasure.md) §9; [01](01-log-and-records.md)).
- A part withheld from the viewer appears as its commitment only, as an erased part does, so every proof still verifies. The `basis` of an `erase` record is withheld from every viewer, since an export is made to be handed on ([09](09-security-and-moderation.md) §6.6; [0006](../decisions/0006-log-integrity-and-erasure.md) A80).
- `log`-partition records are left out, because the `log` partition is internal (0023 §7).
- A selected record newer than its partition's latest checkpoint is left out and listed as pending, since checkpoints are signed by the instance's signer and not on request; the reader then knows what the export lacks and why ([0047](../decisions/0047-special-pages.md) A30).
- It is one canonical-CBOR document, selected as the XML export is: titles, with or without history ([0047](../decisions/0047-special-pages.md) A30).
- `triplespace-cli verify --records` checks such an export. A third party can then confirm that an export is exactly what the wiki holds, which no MediaWiki export can show.

**What is built of `records`** ([0047](../decisions/0047-special-pages.md) A31). `POST /export` with a JSON body `{"format": "records", "pages": [...], "history": bool}` streams it as `application/vnd.triplespace.records+cbor`; a title in an entity namespace names that local entity. The document holds the instance's `key:` records, a `missing` list, and per partition its origin, its latest checkpoint as the signed note, every proof node once, the records (each the record with its withheld parts erased and listed, or the leaf alone for a target a confidential restriction hides) with their paths as positions in the nodes, and the pending offsets. `history` is off by default, as `curonly` is on, is honoured only where `export.history` is, and is capped by `export.max_history` per page and `export.max_entity_history` per entity. A page or entity the viewer may not know of is listed in `missing`, as one that does not exist is. Over `export.sync_revisions` records the request becomes an export job, as the XML form does (§4.2), and is refused (`413`) only for a caller who is not signed in. `triplespace verify --records {file}` checks every checkpoint against the key chain the file carries and every record by its proof, its header against its offset, and every withheld part as erased; it does not check the signatures inside attestations, whose actor keys the file does not carry. `Special:Export`, the XML format, the `export` rate class and export jobs are not built (§4.2). `triplespace verify --records --keys {file}` checks the export against a key chain fetched apart from it, from `/.well-known/tlog/keys` or a bundle's `keys.seg`, and refuses a file whose own key records are not in that chain, so that a third party trusts the published chain rather than the file.

## 5. Special:Version

*Sources: [0077](../decisions/0077-special-version.md) §1, §2, §3, §4, §5, §7, §8, §9, §11; [0047](../decisions/0047-special-pages.md) §9.*

### 5.1 One page, two forms

*Sources: [0077](../decisions/0077-special-version.md) §1; [0047](../decisions/0047-special-pages.md) §9.*

`Special:Version` shows credits and licence notice, installed software and services, features, entry points, crates and third-party components, wikitext, the extensions that inspired features, and the AI agents named in the ADRs. **It has these sections, in this order:**

1. The credit line and licence notice (§5.2, §5.3).
2. Installed software: Triplespace's build, then the services and embedded components (§5.4).
3. Features: the tenant's on its form, the instance's on the farm form (§5.10).
4. Entry points (§5.5).
5. Triplespace crates, then third-party components (§5.6).
6. Wikitext: extension tags, parser functions, variables and switches (§5.7).
7. Inspired by: MediaWiki and its extensions (§5.8).
8. AI agents (§5.9).
9. The instance: its name, and its owner of record where `instance.owner_of_record` is set (0016 A11).

Subpages: `Special:Version/Credits` (§5.2), `Special:Version/License` and `Special:Version/License/{component}` (§5.3).

**The page names no ADRs.** The `adr` fields in `version.toml` are for maintainers and are not shown.

**The tenant form and the farm form** differ only in §5.10's features and in §5.5's entry points, which are the tenant's at a tenant base and the instance's at the farm base. Where the two bases share a host, both forms show behind §1.3's `scope` filter.

**What is listed and what is derived.** `docs/registry/version.toml` ([23](23-configuration-and-registry.md) §4.6) holds what nothing else records: the developer, contributors, funders, AI agents, services, feature switches and extension pages. Everything else is derived: the build and its components from the component manifest ([22](22-crates-and-stack.md)), lineage from the registries' `origin` fields, wikitext from `wikitext-functions.toml`, and features from configuration.

**The page is rendered by `triplespace-ui` from `GET /version`** ([18](18-api.md)), since the site's crates reach the instance only through its API ([0005](../decisions/0005-crate-organization.md) §3 rule 10). Where `triplespace-web` serves the site, it adds its own build to §5.4, so a web tier and an API server built from different commits are both shown.

### 5.2 The credit line, contributors and funders

*Sources: [0077](../decisions/0077-special-version.md) §2, A7.*

**The credit line** is one sentence:

> This wiki is powered by [Triplespace](https://github.com/scatterbase/triplespace), developed by Scatter LLC in Portland, Oregon, with contributions from Alice, Bob and others.

- **The product, developer and place are message parameters,** from `[developer]` in `version.toml`, so translators never translate them. The messages are `ts-version-poweredby` (no contributors) and `ts-version-poweredby-contributors`.
- **Contributors are `[[contributor]]` entries in `version.toml`,** in order of first merged contribution. Each has a name as its holder wishes to be credited and the date of the first merged contribution. No contributor licence agreement is asked for: contributions come in under GPL-3.0-or-later (0005 A114, 0077 A7). Git history is not read.
- **The line names the first ten.** With more, it ends "and [[Special:Version/Credits|others]]", as MediaWiki's does. The list is formatted by the reader's language's list rules.
- **`Special:Version/Credits` lists every contributor**, then every funder, then the AI agents of §5.9.
- **Scatter LLC is the developer, not a contributor,** and AI agents are never contributors: they sign no agreement and are credited separately (§5.9).

**Funders are `[[funder]]` entries**: a name, what the support was for, and the dates it began and, if it has, ended. When there is at least one, a second sentence follows the credit line: "Development has been supported by {funders}." (`ts-version-funders`). A funder whose support has ended stays listed. There are none today.

### 5.3 The licence notice and licence texts

*Sources: [0077](../decisions/0077-special-version.md) §3, A7.*

**The notice follows the credit line.** It is the FSF's recommended notice for GPLv3-or-later, with "Triplespace" for "this program", in the message `ts-version-license-info`:

> Triplespace is free software; you can redistribute it and/or modify it under the terms of the GNU General Public License as published by the Free Software Foundation; either version 3 of the License, or (at your option) any later version.
>
> Triplespace is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See the GNU General Public License for more details.
>
> You should have received [[Special:Version/License|a copy of the GNU General Public License]] along with this program; if not, see https://www.gnu.org/licenses/.

MediaWiki's `version-license-info` is not reused, because it names version 2.

One more sentence follows, in `ts-version-cc0`: the documentation and registry data the binary embeds are dedicated to the public domain under CC0 1.0 (`docs/LICENSE`). There is no commercial licence to mention (0005 A114, 0077 A7).

**The licence text is in the binary.** The repository root's `LICENSE` is embedded at build time (`include_str!`), so every build carries its own copy, whatever was or was not shipped beside it.

- **`Special:Version/License` serves it verbatim, in English only,** in a `<pre>` block with no interface translation. The FSF treats only the English text as the licence; the notice above is translated like any message.
- **`Special:Version/License/{component}`** serves a third-party component's licence texts and copyright notices from the manifest ([22](22-crates-and-stack.md)): the texts a crate or package ships, not a generic text for its SPDX identifier. Each row of §5.6 links to its component's page.

**The source.** §5.4's build row links to the corresponding source:

- For a build from a clean tree, `{developer.source}/tree/{commit}`.
- `instance.source_url` ([23](23-configuration-and-registry.md) §3.3) replaces it, for an operator who publishes a modified build elsewhere.
- A build from a modified tree (the manifest's `modified` flag) without `instance.source_url` shows "modified build; source location not configured" to everyone, and `triplespace instance check` warns. The JavaScript and wasm sent to browsers are conveyed to every reader, so their source must be offered whatever the server's licence would otherwise require of a hosted service ([0033](../decisions/0033-backend-stack.md) §16).
- The built JavaScript, CSS and wasm files carry a header comment with `@license GPL-3.0-or-later` and the path `Special:Version`. For JavaScript and CSS it is the first line of every file the front-end build writes, `/*! @license GPL-3.0-or-later. Triplespace; licence texts and source: Special:Version */`, written after the files are named, so that a file's hashed name changes only with its code ([0077](../decisions/0077-special-version.md) A8).

### 5.4 Installed software and services

*Sources: [0077](../decisions/0077-special-version.md) §4.*

**The build row** shows Triplespace's version, the commit, whether the build is modified, the commit's date (not the build time, so builds stay reproducible), the rustc version, the target and the cargo features compiled in, from the manifest. Where `triplespace-web` serves the site, a second row shows the web tier's build (§5.1).

**Then each service the instance is configured to use, and each embedded component in use,** from `version.toml`'s `[[service]]` list. A service that is not configured, or an embedded component not in use, is not shown. Each row has:

| Column | Shows |
|---|---|
| Name and role | From the registry |
| State | `connected` or `unreachable`. An embedded component has no state |
| Version | Read by the registry's `version` probe for a service (`SHOW server_version` for PostgreSQL; Valkey's `INFO server`; OpenSearch's `GET /`), from the manifest for an embedded component (Oxigraph), or a fixed string (Lua 5.1). QLever and Parsoid are shown without a version for now |

The services are PostgreSQL, Valkey, OpenSearch, QLever, Parsoid and object storage, and the embedded components are Oxigraph and Lua; adding a service to the stack adds a registry entry.

**Probes run at startup and with each health check** and are cached in the process. Rendering the page never contacts a service, so it cannot be used to make the instance probe its services on demand.

**Disclosure** is the instance setting `version.services` ([23](23-configuration-and-registry.md) §3.3):

- **`full`** (default), as MediaWiki shows its database server's version to everyone;
- **`names`**: names, roles and states, without versions;
- **`off`**: the build row only.

Holders of `ts-config` at the farm base always see `full`. Whatever the setting, the page never shows a host, port, URL, bucket, index name, database name or credential.

### 5.5 Entry points

*Sources: [0077](../decisions/0077-special-version.md) §5.*

**The URLs a client needs, as MediaWiki's "Entry point URLs" lists them:** the article path, script path, `api.php` and `rest.php`, then Triplespace's: the `triplespace/v0` REST base, `/entity/` and `Special:EntityData`, the update stream ([0032](../decisions/0032-sparql-update-stream.md)), the SPARQL endpoint while `query.enabled` is on ([0059](../decisions/0059-query-service.md) §6), the MCP endpoint while `mcp.enabled` is on ([0075](../decisions/0075-mcp-server.md) §1), and the OAuth endpoints ([0025](../decisions/0025-oauth-server.md)). Each is shown only where it is served, and at the base that serves it; a private tenant's SPARQL endpoint is served to its own principals and shown to them, and its stream and dumps are not served at all ([18](18-api.md) §6).

### 5.6 Crates and third-party components

*Sources: [0077](../decisions/0077-special-version.md) §1, §6; [0097](../decisions/0097-versioning-and-skins.md) §7, §8.*

The fifth section lists Triplespace's crates, then the third-party components: crates, frontend packages and vendored code, each with its version, licence and upstream, and a link to its licence page (§5.3). What the section lists, and the component manifest it is read from, are in [22](22-crates-and-stack.md).

**Versions** ([0097](../decisions/0097-versioning-and-skins.md) §7, §8). Beside the product version, the page gives the version of each contract the instance serves: the record format and payload majors, `api_version`, the template contract, the Codex token release, and each message bundle; then each installed skin with its version, licence and requirements, and any skin not loaded, with the reason.

### 5.7 Wikitext

*Sources: [0077](../decisions/0077-special-version.md) §7.*

**Extension tags, parser functions, variables and behaviour switches,** from `wikitext-functions.toml` ([11](11-rendering-templates-and-modules.md) §2), as MediaWiki's "Parser extension tags" and "Parser function hooks" list them. Each shows its origin and status (`implemented`, `chip` or `ignored`) and, on the tenant form, whether it is active there, given the settings its `requires` and `enabled_by` name ([0042](../decisions/0042-template-expansion-and-parsoid.md) §2).

### 5.8 Inspired by

*Sources: [0077](../decisions/0077-special-version.md) §8.*

**Triplespace runs no MediaWiki extension.** This section lists the extensions whose features, names or APIs it implements, so that their users, tools and pages work here. It is headed "Inspired by", introduced by `ts-version-inspiredby-intro`, and never says "installed".

**It is derived from every registry that records an `origin`**: `special-pages.toml`, `wikitext-functions.toml` and `content-models.toml`. MediaWiki core comes first, then the extensions in alphabetical order. Each row links to the extension's page on mediawiki.org (`[[extension]]` in `version.toml`) and lists what came from it, by kind:

- **Special pages** that are `served`;
- **Content models** that are `implemented`;
- **Wikitext** entries, `implemented` ones first, then those that are only recognized (`chip` or `ignored`), labelled as such.

Entries that are `deferred`, `declined` or `reserved` are not shown. An extension with no shown entry is not listed.

**Extensions that leave no `origin`** in any registry, but from which Triplespace took something, carry `inspired_by` in `version.toml`: what was taken, which the page shows, and the ADR, which it does not. The seed is CirrusSearch and WikibaseCirrusSearch (search fields and keywords, [0014](../decisions/0014-caches-and-search.md)), CodeMirror (the source editor, 0034 §4) and DiscussionTools (stable names for sections and comments, [0069](../decisions/0069-synchronized-talk-pages.md)). An ADR that takes something from an extension adds an `origin` to the registry it fills or, failing that, an `inspired_by` entry.

**`origin` values** are `mediawiki`, `triplespace`, `generic` (content models only) or an extension's name as `version.toml` lists it. The three registries agree: `wikibase` became `Wikibase` in `content-models.toml`, and `timeline` and `wikihiero` became `EasyTimeline` and `WikiHiero` in `wikitext-functions.toml`. The checker that keeps the registries and `version.toml` in step is in [22](22-crates-and-stack.md).

### 5.9 AI agents

*Sources: [0077](../decisions/0077-special-version.md) §9.*

**The AI agents named in the ADRs' Author lines,** from `[[agent]]` in `version.toml`: Claude Opus, Claude Fable and Claude Sonnet, made by Anthropic. Each shows the model versions recorded in commit trailers, where there are any (Claude Opus 5.5 and Claude Fable 5.1; none for Claude Sonnet). The section is introduced by `ts-version-agents-intro`: "Triplespace's design records and code were written with these AI agents."

- **The list is the ADRs' Author lines,** not the commit history, and the checker keeps them in step ([22](22-crates-and-stack.md)).
- **0033 and 0034 name "Claude" without the model.** They were written by Claude Opus or Claude Fable; `[agent_attribution]` records them as unattributed rather than guessing.

### 5.10 Features

*Sources: [0077](../decisions/0077-special-version.md) §11.*

**The tenant form shows the tenant's feature switches:** the value of each `[[feature]]` setting of scope `tenant` in `version.toml` (`content.licence`, `wikitext.lua`, `wikitext.renderer`, `pages.repos`, `search.inherited`, `query.enabled`, `mcp.enabled` and `proposals.push`). It also shows the providers the tenant has opted into, linked to `Special:Providers`, its tenancy preset ([0028](../decisions/0028-tenancy-policy.md) §1), and whether it is a private tenant ([0056](../decisions/0056-security-model.md) §3).

**The farm form shows the instance's:** the settings of scope `instance` (`search.farm_wide` and `files.separation`), the tenancy policy's preset and the number of tenants.

An ADR that adds a setting turning a feature on or off adds it to `[[feature]]`.

## 6. Other pages

*Sources: [0047](../decisions/0047-special-pages.md) §9; [0061](../decisions/0061-sprints-and-tasks.md) §9; [0062](../decisions/0062-workspaces.md) §7; [0064](../decisions/0064-entityschema-and-validation.md) §7; [0066](../decisions/0066-lexemes.md) §7.*

### 6.1 Pages served with MediaWiki's or Wikibase's meaning

*Sources: [0047](../decisions/0047-special-pages.md) §9; [0090](../decisions/0090-converting-talk-pages-comment-by-comment.md) §9; [0023](../decisions/0023-moderation.md) A20.*

These are served with MediaWiki's or Wikibase's meaning and parameters. The notes say what they read or write.

| Page | Notes |
|---|---|
| `SpecialPages` | The index the header links to (0010 §2), grouped by `group`. Restricted pages are listed only to holders of the right. At the farm base it also lists the `farm` pages. |
| `Search` | The full results page of 0010 §3: `search`, `fulltext`, `ns{n}`, `profile`, `offset`, `limit`. `go` follows 0010 §3's **Go to** rule. |
| `MovePage` | The overflow menu's **Move** (0010 §2); a `move` record ([0008](../decisions/0008-namespaces-and-document-pages.md) §4) |
| `GoToComment` | DiscussionTools' page: finds an imported post by its DiscussionTools name or ID and redirects to it on its thread through `Special:PermanentLink/{revid}`, listing the posts where several share a name ([0090](../decisions/0090-converting-talk-pages-comment-by-comment.md) §9; [13](13-mirrored-pages.md) §5.17). Origin `DiscussionTools`; group `redirects` |
| `RevisionDelete` | The history dialog of 0023 §9 as a page: `type`, `target`, `ids`. A form of three choices per part and a reason; reached from a post on its thread's page, and not listed on `SpecialPages` ([0023](../decisions/0023-moderation.md) A20; [19](19-site-ui.md) §6.3) |
| `Unblock`, `RemoveGlobalBlock` | Retire a block, or a global block at the farm base ([0028](../decisions/0028-tenancy-policy.md)) |
| `EditWatchlist` | The watch set, with `/raw` and `/clear` ([0020](../decisions/0020-change-feeds.md) §3) |
| `ChangeContentModel` | [0041](../decisions/0041-content-models.md)'s `action=changecontentmodel` |
| `Fork` | Forks a title whose primary is a page repository's page, without an edit: shows the stack, the licence and the fork options, and appends the fork's `create` ([0054](../decisions/0054-forking-a-mirrored-page.md) §2; [13](13-mirrored-pages.md)). Origin `triplespace`; restricted to `createpage` |
| `Query` | A SPARQL editor and result table over `/sparql`, with the tenant's prefix set, labels resolved, a shareable `?query=` URL and a "Try with scope" button ([0059](../decisions/0059-query-service.md) §6; [02](02-graphs-rdf-and-query.md)). Origin `triplespace`; listed while `query.enabled` is on; group `wikibaserepo`. On a private tenant it is served to the principals that satisfy the tenant's ACL, from the tenant's own store, since a private tenant keeps its query service and lacks only the anonymous endpoint, the update stream and the dumps ([18](18-api.md) §6) |
| `CreateSprint` | The form that writes a `triplespace-sprint` subpage under a project page, with its scope, rules, window and an optional board (§6.2). Origin `triplespace`; restricted to `createpage`; group `pagetools` |
| `CreateWorkspace` | The wizard that gives a project page a scope and a kit's pages: name, scope through the builder, kit with a preview, then the creates in dependency order as one job (§6.3). Origin `triplespace`; restricted to `createpage`; group `pagetools` |
| `CreateManyEntities` | Many items from one table, pasted or uploaded, each row one `wbeditentity` under a batch after a preview checks the rows (§6.6). Origin `triplespace`; restricted to `createpage`; group `wikibaserepo` |
| `NewEntitySchema`, `EntitySchemaText`, `SetEntitySchemaLabelDescriptionAliases` | EntitySchema's pages, with its parameters: create a schema, serve its ShExC as `text/shex`, set its terms (§6.4). Origin `EntitySchema` |
| `CheckEntitySchema` | A schema and a subject; shows the result-shape map (§6.4). Origin `triplespace`; rate class `query` |
| `NewLexeme`, `MergeLexemes` | WikibaseLexeme's pages: create a lexeme from lemma, language and category; merge two lexemes as `same-as` plus conversion (§6.5). Origin `WikibaseLexeme` |
| `MergeUpstream` | The guided three-way merge of a fork with its repository's current text ([0068](../decisions/0068-merging-with-upstream.md) §6; [13](13-mirrored-pages.md)). Origin `triplespace`; restricted to `edit` on the page; group `pagetools` |
| `ExpandTemplates` | [0042](../decisions/0042-template-expansion-and-parsoid.md)'s expander, in the `parse` rate class |
| `ComparePages` | Any two pages or revisions, with 0010 §6's diff |
| `ConfirmAccounts` |  |  | `ConfirmAccount` | served | `tenant` | `users` | restricted `confirmaccount` |  | 0087 §6 | — |
| `Redirect` | `user/{id}`, `revision/{id}`, `page/{id}`, `file/{name}` and `logid/{id}`, resolved locally. `file` was already served by 0039 §7. |
| `RenameUser` | Renaming another account ([0007](../decisions/0007-actor-identity.md) §4; `renameuser`) |
| `UserLogout`, `PasswordReset` | Session end; a reset for the built-in `password` issuer (0007 §3), sent by the email channel of 0021 |
| `UploadStash` | One's stashed uploads (0039) |
| `ItemDisambiguation` | Wikibase's label lookup (`/{language}/{label}`). 0029 §3's resolver disambiguation uses its layout. |
| `Statistics` | `view.site_stats` ([03](03-storage-caches-and-search.md) §4.10), which also serves `siprop=statistics`, the `NUMBEROF*` variables ([0042](../decisions/0042-template-expansion-and-parsoid.md) §5) and `mw.site.stats` ([0043](../decisions/0043-lua-modules.md)) |
| `Version` | §5 ([0077](../decisions/0077-special-version.md)) |
| `ApiSandbox`, `ApiHelp`, `AllMessages`, `NamespaceInfo`, `PasswordPolicies`, `ListDatatypes`, `AvailableBadges`, `MyLanguageFallbackChain`, `Blankpage` | From the registry, configuration and i18n |
| `MyPage`, `MyTalk`, `MyContributions`, `MyLanguage`, `MyLog`, `MyUploads`, `AllMyUploads`, `EditPage`, `PageHistory`, `PageInfo`, `Purge`, `DeletePage`, `ProtectPage`, `NewSection`, `TalkPage`, `EditTags` | MediaWiki's redirecting pages, to the matching page or action. `NewSection` opens the talk page's new-thread form ([0019](../decisions/0019-discussions.md); [14](14-discussions.md)). |

### 6.2 `Special:CreateSprint`

*Sources: [0061](../decisions/0061-sprints-and-tasks.md) §9; [0062](../decisions/0062-workspaces.md) §7.*

A form, restricted to `createpage`: the parent project page (any namespace-4 page, defaulting to the page the form was opened from), the sprint's name, the scope (an existing scope by title, or a new inline `statement`/`category` kind), the rules from a picker with their parameters, the window, and an optional board to create alongside. It writes the sprint page with the model set, and the board if asked, and opens the sprint page. Listed under `pagetools`, origin `triplespace`. It is the essay's "form-based interface" for a sprint; the workspace form that also creates a scope, tables and a project page is `Special:CreateWorkspace` (§6.3). `Special:CreateSprint` stays the form for one more sprint under an existing workspace, and defaults its scope to the workspace's `subjects`. Sprints and workspaces themselves are in [15](15-structured-pages.md).

### 6.3 `Special:CreateWorkspace`

*Sources: [0062](../decisions/0062-workspaces.md) §7.*

A wizard, restricted to `createpage`:

1. **Name**, and the project page to create or extend (an existing project page may be given a workspace by this form, which then only adds the declaration and blocks).
2. **Scope**, through the scope builder of [0062](../decisions/0062-workspaces.md) §5, saved as `Scope:{name}` or kept inline.
3. **Kit**, from the kits the tenant can see, with a preview of every page it will create and the blocks the project page will carry; pages that already exist are shown as "kept" and not overwritten.
4. **Create.** Each page is an ordinary `create` by the user, in the `create` rate class ([0024](../decisions/0024-subsidiary-accounts.md) §5), written in dependency order (scope, then tables and board, then sprint, then the project page) by one job so that a refused page stops the rest and reports why. The wizard then opens the project page.

### 6.4 EntitySchema pages

*Sources: [0064](../decisions/0064-entityschema-and-validation.md) §7 (shared with [18](18-api.md) and [03](03-storage-caches-and-search.md)).*

The EntitySchema pages moved from `reserved` to `served`: `NewEntitySchema` (labels, description, aliases and text; appends the first record), `EntitySchemaText/{id}` (the ShExC as `text/shex`, which external validators fetch), `SetEntitySchemaLabelDescriptionAliases`. The schema page's own **Edit schema** form appends a new record with the changed text. A further page, **`CheckEntitySchema`** (origin `triplespace`), takes a schema and a subject and shows the result-shape map. The schema API and search are in [18](18-api.md) and [03](03-storage-caches-and-search.md); schemas themselves are in [15](15-structured-pages.md).

### 6.5 Lexeme pages

*Sources: [0066](../decisions/0066-lexemes.md) §7 (shared with [19](19-site-ui.md)).*

The WikibaseLexeme pages moved from `reserved` to `served`: `NewLexeme` (lemma, language, category; appends the first record) and `MergeLexemes` ([0066](../decisions/0066-lexemes.md) §4; [04](04-entities-and-identifiers.md) §5.1). The entity suggester, `Special:Search`, `Special:EntityPage` and `Special:EntityData` take lexeme and part IDs. The lexeme page's layout is in [19](19-site-ui.md).

### 6.6 `Special:CreateManyEntities`

*Sources: [0104](../decisions/0104-batches-and-the-job-runner.md) §11, A5, A11; [0106](../decisions/0106-create-entities-grid-and-drafts.md) §1, §2, §4, §5, §8, §10, A1, A2, A4, A7, A8, A9, A10, A11, A12.*

Many items from one table, as a spreadsheet holds it: a column for each label, description, alias list or property, a row for each item, and statements every row shares. Restricted to `createpage`, origin `triplespace`, listed under `wikibaserepo`. The page was `CreateEntities` until 0104 A5, and that name still reaches it.

**The text is the canonical form** ([0106](../decisions/0106-create-entities-grid-and-drafts.md) §1). Without JavaScript the page takes the table as text, as described here; with it, the same table is edited as a grid (§6.7). A file is read on a page of its own, which opens its table here (§6.8), and so are QuickStatements commands (§6.9). The grid reads the text and writes it, and stands in for the text box: nothing switches between the two (0106 A9). Anything the grid can express the text can express, so the two paths do the same thing and a table can be passed between people as text. A table being prepared is kept as a **draft**, a Table page holding staged rows ([15](15-structured-pages.md) §2.7), and opened as `Special:CreateManyEntities/{table title}`. A draft that only stages edits is created as `Table:Drafts/{user}/{name}` under its creator's name ([0106](../decisions/0106-create-entities-grid-and-drafts.md) A1). **To keep the table**, the editor gives it a title, before or after import, and the draft becomes the permanent page `Table:{title}`, moved with its history ([0106](../decisions/0106-create-entities-grid-and-drafts.md) A2); after import it is an ordinary table of the batch's items. The form asks for it with a tick beside the table's name (0106 A11): a table not yet saved is then made as `Table:{title}`, and a draft already saved is moved there before anything else, leaving a redirect behind as any move does. A table of its own is not asked again. **Every import leaves a Table page** (0106 A9): the table is saved before anything is written, as the draft it is kept in or, where it is not kept in one, as a new draft under the name the form gives. Left blank, the name is made up from the time, and takes a number after it when a page already has it (0106 A10).

- **The table** is typed or pasted, tab- or comma-separated with double-quoted cells as a spreadsheet writes them. Its first row names the columns ([0106](../decisions/0106-create-entities-grid-and-drafts.md) §2):
  - `label`, `description` or `aliases` (`|`-separated), each with a language after a colon (`label:de`) or in the wiki's language without one.
  - A property ID (`P31`), whose cells are read as that property's values in the plain forms of [19](19-site-ui.md) §3.1 (strings and IDs as written; a quantity as a number, followed by its unit's item ID where it has one, as `12 Q11573` (0106 A7); a time as a year, month or day; monolingual text as `text@lang`; a coordinate as `lat, lon`). Several values in one cell are `|`-separated, as aliases are, with `\|` for a literal bar and `\\` for a literal backslash; a backslash before anything else stands for itself (0106 A8).
  - `id`: the row adds to that existing item instead of creating one. The preview fills it in for a row that matches. The cell also takes `new`, which creates an item whatever the row matches, `skip`, which leaves the row out (0106 A4), and `row:{n}`, which adds to the item row *n* creates or adds to (0106 A12).
  - `new:{label}` or `new:{label}@{datatype}`: a property that does not exist yet, named by its label in the wiki's language ([0106](../decisions/0106-create-entities-grid-and-drafts.md) §4). Without a datatype the preview proposes one from the column's values, in three cases only: all times, all item IDs, or all matching one identifier property's pattern ([0106](../decisions/0106-create-entities-grid-and-drafts.md) A1). Otherwise the data type is chosen by hand. Either way it must be confirmed before import. Without JavaScript the preview writes a proposed type into the header and starts nothing; checking the rows again with the header as written confirms it (0106 A4).
  - `{property}/ref:{property}`, such as `P577/ref:P854`: a value of a reference for that row's statements of the first property.
  - Any other header is a plain column. It is ignored, and said so, unless the reference on every statement reads it.

  In an item-valued column, `row:{n}` names the item that row *n* of the table creates or matches, counting from 1 below the header. An empty cell adds nothing.
- **Statements on every item** are given beside the table, one `P31:Q5` per line, as `Special:NewItem` takes them. A column of the same property replaces such a statement on the rows where its cell is not empty. **The reference on every statement** is given beside them in the same way, one snak per line (`P248:Q1234`); a line's value may be a column's header in braces (`P854:{source url}`), read from each row. It is the default reference of the draft's table ([15](15-structured-pages.md) §2.3). A row's `P…/ref:` cells give its statements of that property a reference of their own, which **replaces** the default reference for those statements rather than being added beside it ([0106](../decisions/0106-create-entities-grid-and-drafts.md) §8). Such a cell on a row with no statement of that property is a problem of the row (0106 A4).
- **Preview first.** Nothing is written until the rows have been checked: the properties are looked up in one call, each cell parsed against its property's data type, and each row given a status (§6.7) and shown with what it holds and its problems. A row with nothing to write, a cell that is not a value of its type, a property that neither exists nor is declared `new:`, an unresolved `row:` reference or a cycle of them marks the row, which is left out. At most 500 rows a run; the page starts the next run when one finishes, under the same batch (0106 A11). A table is checked whole, up to 5000 rows, and the first run writes the first 500 of its rows in the order they are written in. Its report says how many rows wait and carries the form that starts the next run, which the page sends by itself with JavaScript and the editor presses without. **A later run reads the saved table**, not what the run before it carried: the staged rows that no run has written or refused are checked again as the table was, and the next 500 written. A row the check finds a problem in is recorded in the table as refused, with what was found, and waits for no run; saving the table again clears that. A property a run created becomes a column of that property in the table, so that no later run creates it again. The import ends when no row waits, or when a run writes and refuses nothing, or when the batch is rejected. **One button checks and then writes** (0106 A9). With JavaScript the form's button checks the rows when it is first pressed, and each row's status shows in the grid; the button then states the outcome, and pressed again, with nothing changed since the check, it writes the rows. A change to the table, or to anything beside it, makes it check again. Without JavaScript the same button answers with the preview as a page of its own, which carries the confirmation.
- **A row that matches an existing item adds to it** ([0106](../decisions/0106-create-entities-grid-and-drafts.md) §5). A row matches when a cell of an `external-id` property holds an existing item's value, or when its label and description in one language are an existing item's, a pair Wikibase would refuse to create a second time. **Any `external-id` column matches** (0106 A12), as an identifier property not designated for `match_key` may find a subject in [13](13-mirrored-pages.md) §6.4 step 1: a row creates an item and never relies on the identifier being unique, and an identifier several items hold makes the row ambiguous rather than picking one. The values are looked up a column at a time through `GET /identifiers` ([18](18-api.md) §3.2), as `view.identifier` keys them, in the editor's resolved view. **A row whose identifier an earlier row of the table holds adds to that row's item** (0106 A12) when no existing item holds any of its identifiers: the preview writes `row:{n}` into its `id`, `n` the first row holding the identifier as that row itself resolves, so that a resource cited on several lines becomes one item with each line's reference. Two cells hold one identifier when they have one key, as `view.identifier` keys them (`10.1000/ABC` and `10.1000/abc` for a DOI property), which `GET /identifiers` answers for each value it is given (0106 A15). The row is written after row *n*, and its terms are checked against the terms row *n* writes as they would be against an item's. Earlier rows that become different items make it ambiguous; so do an identifier an item holds and a label and description another item has. A `new:` column of data type `external-id` matches rows of the table only, since no item holds its property yet. A row whose `id` is `row:{n}` is kept in a draft with its `id` empty, and the next check matches it again by its identifiers. Every statement the page writes carries its property's data type in its main snak, so that its identifiers are indexed in `view.identifier` (0106 A12). A matched row has its `id` set and adds rather than creates. Its statements merge as [05](05-providers-and-ingest.md) §3.5 merges them, an identical statement taking the row's reference instead of a duplicate. Terms the item lacks are set and aliases are appended. **A label or description that differs from the item's is flagged, and the row is not written until its intent is clarified** ([0106](../decisions/0106-create-entities-grid-and-drafts.md) A1): keep the item's term, which clears the cell; add the row's as an alias, which moves it to that language's `aliases`; or replace the item's term, which the text writes as the cell's value prefixed with `!`. The `!` is read so only on a row that adds to an item; on a row that creates one it is part of the term (0106 A4). Each choice is an edit of the table, so it holds in the text and in a draft. A row matching two items is ambiguous until one is picked, by writing its ID in `id`, or the row is told to create, with `new`. Any matched row can be skipped, with `skip`.
- **New properties need `property-create`** ([0106](../decisions/0106-create-entities-grid-and-drafts.md) §4) as well as `createpage`. Without it a `new:` header is refused on preview, and the grid does not offer the option. Anyone with `createpage` may prepare or edit a draft that holds `new:` columns, but only someone with `property-create` can import it.
- **Then one batch** ([16](16-logs-feeds-and-notifications.md) §2.2). On confirmation the declared properties are created first, then the rows without problems, in an order in which every `row:` reference points at a row already written: one `wbeditentity` each, `new=item` or the matched `id`, through the same handler as `Special:NewItem` (§3.1). Permissions, filters and rate limits are therefore the API's, all under the batch value the form names, made up from the page and the time when left blank. The run is one job on `Special:Jobs`, with Reject and Revert, and the report lists each row's ID, linked, or the API's refusal; a refused row leaves the rest to go on, and a batch rejected meanwhile stops the run. **When the run ends the page closes its batch** ([0104](../decisions/0104-batches-and-the-job-runner.md) A11), as its submitter may ([16](16-logs-feeds-and-notifications.md) §2.2), so the job reads `closed` and not `running`; a later run under the same value opens a new job. Where an import takes several runs, the batch stays open between them and is closed by the last. In the draft each written row becomes its entity's ID, and a refused row stays staged with its reason ([15](15-structured-pages.md) §2.7).
- **Not taken yet** ([0106](../decisions/0106-create-entities-grid-and-drafts.md) §10): qualifiers; transforming a column with a Lua function, which waits on Lua modules being built ([0043](../decisions/0043-lua-modules.md); [11](11-rendering-templates-and-modules.md) §7); other entity types than items and properties. A draft larger than `tables.max_rows` waits on the queued batch of [05](05-providers-and-ingest.md) §3.5.

### 6.7 The grid

*Sources: [0106](../decisions/0106-create-entities-grid-and-drafts.md) §1, §3, §6, A1, A6, A7, A9, A10, A11, A14, A16.*

With JavaScript, `Special:CreateManyEntities` edits the table as a grid with one row per item, over the same text (§6.6). The grid writes each change into the form's text box, which it stands in for. The form's button checks the rows and then writes them (§6.6; 0106 A9): on its first press the grid asks the page for its check as JSON (`wpFormat=json`), which answers each row's status and problems, what the columns hold, and the fields of the confirmation; pressed again with nothing changed since, the grid posts that confirmation, which is the page's own. No other button checks the rows, and saving a draft stays the form's.

- **Above the grid**, the statements on every item are edited in the statement UI's group shape ([0003](../decisions/0003-statement-ui.md)) and shown as locked columns at the grid's right edge, which a row can unlock to override. The reference on every statement is one reference block, edited with the shared-reference component, whose values can name a column. A statement cell's reference chip opens that statement's own reference, which replaces the default (§6.6). **As built** (0106 A10, A11), each of the two is edited as a list beside the grid, over the text box the form posts: a line is a property, picked by search, and its value, an item picked by search where the property takes items; a line of the reference takes its value as given or from one of the table's plain columns. An item's label typed in full counts as that item picked, without choosing it from the menu, when the search finds one item of that label, ignoring case; an alias does not, and neither does a label two items share (0106 A14). A statement on every item stands in the grid as a locked column at the right edge, its value in every row. A row unlocks its own cell, which writes the cell into the table with the shared value, to be changed; the table then has a column of that property, whose filled cells replace the shared statement and whose empty cells show it, locked. Emptying a cell locks it again. A statement's cell carries a chip, which opens that statement's own reference as a list of the same kind and says how many values it holds; the `P…/ref:P…` columns that hold it in the text are not columns of the grid, and **+ Add column** does not offer one.
- **Columns.** First the row status, then label, description and aliases in the interface language, aliases as one cell holding a list. **+ Add column** adds a term in another language (columns of one language grouped under one header), an existing property chosen with the entity selector (the header shows its label and data type), or, for a holder of `property-create`, a new property given by its label, whose proposed data type is confirmed in the header. The button that adds a column stands to the right of the last column, as tall as the table, under a plus sign; the one that adds a row stands beneath the last row (0106 A9).
- **Columns from a class's schemas** ([0106](../decisions/0106-create-entities-grid-and-drafts.md) §3). When a statement on every item names a class, the page finds the scopes of the `statement` kind with that property and value and the EntitySchemas bound to them ([15](15-structured-pages.md) §6.4). It adds a column for each property their shapes require of the item, marked required, and offers the shapes' other properties first under **+ Add column**. A row missing a required value, or failing a bound schema, is invalid.
- **Row status** ([0106](../decisions/0106-create-entities-grid-and-drafts.md) §6), as a chip on each row: *new*; *matches Q…*; *ambiguous (n)*; *term conflict (n)*, until each flagged term's intent is chosen (§6.6); *invalid (n)*; *duplicate in table*, for two rows with the same value of a match-key property; *skipped*. On a label in conflict, one action, **Add as alias**, moves the label to that language's aliases; keeping the item's term and replacing it stay edits of the cell (0106 A16; not built yet). A filter shows only the rows with problems, and the import button states the outcome: "Create 412 items, add to 17, skip 6".
- **Cells follow the data type.** An item cell reconciles as it is typed: a matched ID chip, a choice among candidates, or unresolved text, which makes the row invalid. It can also point at another row, shown as a chip ("row 14 · Smith family papers") and written `row:14` in the text. An external-identifier cell strips a pasted URL to the bare ID with the property's URL pattern ([0073](../decisions/0073-lines-links-and-url-patterns.md)). A time takes any input form and shows the precision it parsed to; a quantity has a unit picker, a search beside the grid for the focused cell, which writes the unit's item ID after the amount (0106 A7). Several values are stacked chips in one cell, which never splits a row. Constraint results ([06](06-statements-and-properties.md) §2.3) and schema results show on the cell.
- **Editing.** Fill down, paste a rectangular range from a spreadsheet, and find and replace within a column. The grid reads a draft from the server a page of rows at a time, so a large table is never loaded whole. Saving writes the draft as a page revision; importing saves first.

### 6.8 Upload and column mapping

*Sources: [0106](../decisions/0106-create-entities-grid-and-drafts.md) §7, A6, A9, A10, A13.*

**A file is read on a page of its own, `Special:CreateEntitiesFromFile`** (0106 A9), restricted to `createpage`, origin `triplespace`, listed under `wikibaserepo`. The page writes nothing. It reads the file by what it holds and passes it on: a table opens in `Special:CreateManyEntities` (§6.6), unchecked, and QuickStatements commands are read as `Special:QuickStatements` reads them (§6.9). `Special:CreateManyEntities` has no file field, and links here.

With JavaScript, the file goes through a mapping step first. A CSV, TSV or XLSX file (its first sheet) or a JSON Lines file is read and each source column shown with its header and a sample of its values. Each is mapped to a term and language, an existing property, a new property (with `property-create`), a value the reference on every statement reads, `id`, or *ignore*. Mappings are suggested where they are evident: a header that is a property's ID or label, a header in the text conventions of §6.6, or values matching one identifier property's pattern. The result is posted to `Special:CreateManyEntities` as the table's text, with the lines the reference on every statement gains, and its form opens holding them (`wpStep=open`, which checks and writes nothing; 0106 A10). The file is read in the browser and is not uploaded (0106 A6).

**A mapping is saved as a draft: its columns are the mapping, with its statements on every item and its reference on every statement.** `Special:CreateEntitiesFromFile/{table title}` fills a draft; where the file has the draft's shape, the mapping step is skipped and the file opens under all three, which serves anyone importing the same export each month. A draft with rows still waiting to be written is not filled, since the file's rows would take their place: the file opens as a new table under the draft's columns, and the page says so ([0106](../decisions/0106-create-entities-grid-and-drafts.md) A13). Without JavaScript the file is uploaded to the page, and a CSV or TSV file is read by the header conventions of §6.6, with no mapping step; an XLSX or JSON Lines file needs the script, and the page says so.

### 6.9 `Special:QuickStatements`

*Sources: [0106](../decisions/0106-create-entities-grid-and-drafts.md) §7, A9, A10.*

QuickStatements V1 commands, read as the table of `Special:CreateManyEntities` (0106 A9). Restricted to `createpage`, origin `triplespace`, listed under `wikibaserepo`. The page is a reader in front of that one: it takes the commands in a text box, or from a file chosen on `Special:CreateEntitiesFromFile` (§6.8), writes nothing itself, and answers with the form of §6.6 holding the table, so the check, the batch, its job and its revert are that page's. It works the same with and without JavaScript.

What is read (0106 A10):

- `CREATE` starts a row that creates an item, and the commands on `LAST` after it fill that row.
- A command on an item's ID is a row that adds to that item, its ID in the `id` column; every command on the same item goes to the same row.
- `Len`, `Den` and `Aen` are the label, description and aliases in that language. On an item that exists a label or description is written with `!`, since the command sets the term whatever it was (§6.6).
- A property with its value is a statement, the value written in the table's plain forms: a time to the day, month or year, a quantity with its unit (`12U11573`) as `12 Q11573`, a monolingual text as `text@lang`, a coordinate as `lat, lon`. Sources after it (`S248`) are that statement's own reference, a `P…/ref:P…` column.

A line that the table cannot hold is refused, with its number and the reason, and nothing is opened until every line reads: a removal (`-Q1|…`), a sitelink, `MERGE`, a target that is neither `LAST` nor an item's ID, a line that is not a command. Qualifiers are left out, as the table has none yet (§6.6), and the page says how many.

## 7. Deferred, declined and reserved

*Sources: [0047](../decisions/0047-special-pages.md) §10; [0051](../decisions/0051-page-redirects.md) §6; [0064](../decisions/0064-entityschema-and-validation.md) §7; [0066](../decisions/0066-lexemes.md) §7.*

| Page | Status | Until, or why |
|---|---|---|
| `LinkSearch` | deferred | An external-links table. [0042](../decisions/0042-template-expansion-and-parsoid.md) §9 extracts external links, but no table holds them. |
| `Mute` | deferred | Undecided |
| `BookSources` | deferred | A bound ISBN resolver (`resolvers.toml` has a draft). It would then be an alias of that resolver. |
| `PageLanguage` | deferred | Per-page content language, which nothing specifies |
| `EditRecovery` | deferred | The source editor's own recovery ([0034](../decisions/0034-frontend-stack.md) §7) |
| `PageData` | deferred | Whether to alias it to the document node `{base}/page/{id}` (0008 §10) |
| `EmailUser` | declined | No user-to-user email |
| `Unwatchedpages` | declined | The watch set is private state ([0020](../decisions/0020-change-feeds.md) §3). An aggregate over it would make the report projection a reader of `private`. |
| `WithoutInterwiki`, `MostInterwikis`, `GoToInterwiki` | declined | Interlanguage links are sitelinks ([0026](../decisions/0026-sitelinks.md)). Interwiki prefixes come from site aliases, and their links render as their targets. |
| `MergeHistory` | declined | It would move revisions between pages, which the log cannot do |
| `Lockdb`, `Unlockdb` | declined | Read-only is a tenant freeze ([0018](../decisions/0018-tenants.md) §10) or an instance act ([0040](../decisions/0040-instance-prerogatives.md)) |
| `RunJobs`, `JavaScriptTest`, `AuthenticationPopupSuccess`, `Contribute` | declined | Internal to MediaWiki, a development tool, MediaWiki's popup login flow, and a skin feature |
| `DispatchStats` | declined | Wikibase's client-change dispatching has no counterpart. `Special:Providers` reports sync lag. |

Four pages that were deferred are served: `ListRedirects`, `BrokenRedirects`, `DoubleRedirects` and `RandomRedirect` (§2.4), and `PagesWithProp` (§2.4). Five names that were `reserved` while Lexeme and EntitySchema were are served since [0064](../decisions/0064-entityschema-and-validation.md) §7 and [0066](../decisions/0066-lexemes.md) §7: `NewLexeme`, `MergeLexemes`, `NewEntitySchema`, `EntitySchemaText`, `SetEntitySchemaLabelDescriptionAliases` (§6.4, §6.5). No name is reserved today (§1.1).

## 8. The catalogue

*Sources: [0047](../decisions/0047-special-pages.md) §1, §4.4, §9, §10; [0051](../decisions/0051-page-redirects.md) §6; [0061](../decisions/0061-sprints-and-tasks.md) §9; [0062](../decisions/0062-workspaces.md) §7; [0064](../decisions/0064-entityschema-and-validation.md) §7; [0066](../decisions/0066-lexemes.md) §7; [0077](../decisions/0077-special-version.md) §1; [0085](../decisions/0085-settings-and-preferences.md) §4, §5; [0087](../decisions/0087-account-registration-and-challenges.md) §6; [0090](../decisions/0090-converting-talk-pages-comment-by-comment.md) §9.*

Every entry of `docs/registry/special-pages.toml` (195 pages: 175 served, 7 deferred, 13 declined, none reserved), in alphabetical order. The columns are the registry's fields (§1.1); **Section** is where this chapter describes the page. The ADR column is the registry's `adr` field as written.

Every `Special:` name that [0047](../decisions/0047-special-pages.md) §1–§10, [0051](../decisions/0051-page-redirects.md) §6, [0061](../decisions/0061-sprints-and-tasks.md) §9, [0062](../decisions/0062-workspaces.md) §7, [0064](../decisions/0064-entityschema-and-validation.md) §7, [0066](../decisions/0066-lexemes.md) §7 and [0077](../decisions/0077-special-version.md) §1 use is in the registry as a name, alias or section alias; none is missing. Twenty-six served pages in the registry are specified by other ADRs and are not described in those sections or in this chapter; the catalogue marks them "—" and names their ADR: `Block`, `BlockList`, `DeletedContributions`, `ListGroupRights`, `Undelete` and `UserRights` ([09](09-security-and-moderation.md)); `UserLogin`, `CreateAccount`, `ListGrants`, `OAuth`, `PendingSubsidiaries` and `TransferAccount` ([07](07-actors-and-accounts.md)); `RecentChanges`, `RecentChangesLinked`, `Watchlist` and `Tags` ([16](16-logs-feeds-and-notifications.md), [09](09-security-and-moderation.md)); `FilePath` and `Upload` ([12](12-files-and-media.md)); `WhatLinksHere`, `Diff` and `PermanentLink` ([19](19-site-ui.md)); `EntityData`, `EntityPage`, `ItemByTitle` and `GoToLinkedPage` ([10](10-pages-and-content-models.md), [06](06-statements-and-properties.md)).

| Name | MediaWiki name | Aliases | Origin | Status | Scope | Group | Restricted, requires, listed | Report | ADR | Section |
|---|---|---|---|---|---|---|---|---|---|---|
| `Account` |  | section aliases: `ResetTokens`→`#watchlist-token`, `ChangeCredentials`→`#sign-in-methods`, `RemoveCredentials`→`#sign-in-methods`, `ChangePassword`→`#sign-in-methods`, `LinkAccounts`→`#sign-in-methods`, `UnlinkAccounts`→`#sign-in-methods`, `ChangeEmail`→`#contacts`, `Confirmemail`→`#contacts`, `Invalidateemail`→`#contacts`, `BotPasswords`→`#subsidiaries`, `OAuthManageMyGrants`→`#connected-applications` | `triplespace` | served | `tenant` | `users` |  |  | 0010 §11, 0085 §5 | §1.2 |
| `ActiveUsers` | `Activeusers` |  | `mediawiki` | served | `tenant` | `users` |  | `index`: view.actor (last_active); graphs local | 0047 §4.4 | §2.4 |
| `AllMessages` | `Allmessages` |  | `mediawiki` | served | `tenant` | `wiki` |  |  | 0047 §9 | §6.1 |
| `AllMyUploads` |  | `AllMyFiles` | `mediawiki` | served | `tenant` | `unlisted` | unlisted |  | 0047 §9 | §6.1 |
| `AllPages` | `Allpages` |  | `mediawiki` | served | `tenant` | `pages` |  | `index`: view.page (ns, title); graphs local | 0047 §4.4 | §2.4 |
| `AncientPages` | `Ancientpages` |  | `mediawiki` | served | `tenant` | `maintenance` |  | `index`: view.page (ns, latest_at); graphs local | 0047 §4.4 | §2.4 |
| `ApiHelp` |  |  | `mediawiki` | served | `tenant` | `wiki` |  |  | 0047 §9 | §6.1 |
| `ApiSandbox` |  |  | `mediawiki` | served | `tenant` | `wiki` |  |  | 0047 §9 | §6.1 |
| `AuthenticationPopupSuccess` |  |  | `mediawiki` | declined: internal to MediaWiki's popup login flow | `tenant` | `login` |  |  | — | §7 |
| `AutoblockList` |  | `ListAutoblocks` | `mediawiki` | deferred: autoblocks, which 0016 does not specify | `tenant` | `users` |  |  | — | §7 |
| `AvailableBadges` |  |  | `Wikibase` | served | `tenant` | `wikibaserepo` |  |  | 0026 §1, 0047 §9 | §6.1 |
| `BlankPage` | `Blankpage` |  | `mediawiki` | served | `tenant` | `unlisted` | unlisted |  | 0047 §9 | §6.1 |
| `Block` |  | `BlockIP`, `BlockUser` | `mediawiki` | served | `tenant` | `users` | restricted `block` |  | 0016 §7, 0023 §9 | — |
| `BlockList` |  | `ListBlocks`, `IPBlockList` | `mediawiki` | served | `tenant` | `users` |  |  | 0016 §7, 0023 §9 | — |
| `BookSources` | `Booksources` |  | `mediawiki` | deferred: a bound ISBN resolver (resolvers.toml draft); then an alias of it | `tenant` | `other` |  |  | — | §7 |
| `BrokenRedirects` |  |  | `mediawiki` | served | `tenant` | `maintenance` |  | `index`: view.redirect where target_page_id is null and not external, joined to view.page; graphs local | 0051 §6 | §2.4 |
| `Categories` |  |  | `mediawiki` | served | `tenant` | `pages` |  | `index`: view.category; graphs local | 0047 §4.4 | §2.4 |
| `ChangeContentModel` |  |  | `mediawiki` | served | `tenant` | `pagetools` | restricted `editcontentmodel` |  | 0047 §9 | §6.1 |
| `CheckEntitySchema` |  |  | `triplespace` | served | `tenant` | `wikibaserepo` |  |  | 0064 §7 | §6.4 |
| `ComparePages` |  |  | `mediawiki` | served | `tenant` | `pagetools` |  |  | 0047 §9 | §6.1 |
| `ConstraintReport` |  |  | `WikibaseQualityConstraints` | served | `tenant` | `wikibaserepo` |  | `index`: view.constraint_violation; graphs local (widened live by graphs=; 0047 §4.2) | 0031 §3 | §2.4 |
| `Contribute` |  |  | `mediawiki` | declined: a skin feature | `tenant` | `unlisted` |  |  | — | §7 |
| `Contributions` |  | `Contribs` | `mediawiki` | served | `both` | `users` |  |  | 0010 §8, 0018 §8, 0040 §7 | §1.3 |
| `Corrections` |  |  | `triplespace` | served | `tenant` | `identity` |  | `index`: view.correction (state); graphs local | 0002 §7, 0047 §6 | §2.4 |
| `CreateAccount` |  | `RequestAccount` | `mediawiki` | served | `tenant` | `login` |  |  | 0010 §10, 0087 §6 | — |
| `CreateManyEntities` |  | `CreateEntities` | `triplespace` | served | `tenant` | `wikibaserepo` | restricted `createpage` |  | 0104 §11, A5 | §6.6 |
| `CreateSprint` |  |  | `triplespace` | served | `tenant` | `pagetools` | restricted `createpage` |  | 0061 §9 | §6.2 |
| `CreateWorkspace` |  |  | `triplespace` | served | `tenant` | `pagetools` | restricted `createpage` |  | 0062 §7 | §6.3 |
| `DeadendPages` | `Deadendpages` |  | `mediawiki` | served | `tenant` | `maintenance` |  | `projection`: view.page_link; graphs local | 0047 §4.4 | §2.4 |
| `DeletedContributions` |  |  | `mediawiki` | served | `tenant` | `users` | restricted `deletedhistory` |  | 0023 §9 | — |
| `DeletePage` |  | `Delete` | `mediawiki` | served | `tenant` | `unlisted` | unlisted |  | 0047 §9 | §6.1 |
| `Diff` |  |  | `mediawiki` | served | `tenant` | `redirects` | unlisted |  | 0010 §12, 0015 §2 | — |
| `DispatchStats` |  |  | `Wikibase` | declined: Wikibase's client-change dispatching has no counterpart; Special:Providers reports sync lag | `tenant` | `wikibaserepo` |  |  | — | §7 |
| `DoubleRedirects` |  |  | `mediawiki` | served | `tenant` | `maintenance` |  | `index`: view.redirect self-joined on its target; graphs local | 0051 §6 | §2.4 |
| `EditFilter` | `AbuseFilter` | `AbuseFilter` | `AbuseFilter` | served | `tenant` | `wiki` |  |  | 0030 §10 | §1.2 |
| `EditFilterLog` | `AbuseLog` | `AbuseLog` | `AbuseFilter` | served | `tenant` | `changes` |  |  | 0030 §10 | §1.2 |
| `EditPage` |  | `Edit` | `mediawiki` | served | `tenant` | `unlisted` | unlisted |  | 0047 §9 | §6.1 |
| `EditRecovery` |  |  | `mediawiki` | deferred: the source editor's own recovery (0034 §7) | `tenant` | `pagetools` |  |  | — | §7 |
| `EditTags` |  |  | `mediawiki` | served | `tenant` | `unlisted` | unlisted |  | 0047 §9 | §6.1 |
| `EditWatchlist` |  |  | `mediawiki` | served | `tenant` | `users` | restricted `editmywatchlist` |  | 0047 §9 | §6.1 |
| `EmailUser` | `Emailuser` | `Email` | `mediawiki` | declined: no user-to-user email | `tenant` | `users` |  |  | — | §7 |
| `EntitiesWithoutDescription` |  |  | `Wikibase` | served | `tenant` | `wikibaserepo` |  | `projection`: view.entity, view.term; graphs local | 0047 §4.2, §4.4 | §2.4 |
| `EntitiesWithoutLabel` |  |  | `Wikibase` | served | `tenant` | `wikibaserepo` |  | `projection`: view.entity, view.term; graphs local | 0047 §4.2, §4.4 | §2.4 |
| `EntityData` |  |  | `Wikibase` | served | `tenant` | `wikibaserepo` |  |  | 0001, 0008 §3, wikibase-compat.md | — |
| `EntityPage` |  |  | `Wikibase` | served | `tenant` | `wikibaserepo` |  |  | 0008 §3 | — |
| `EntitySchemaText` |  |  | `EntitySchema` | served | `tenant` | `wikibaserepo` |  |  | 0064 §7 | §6.4 |
| `EntityUsage` |  | `EntityUsageData` | `WikibaseClient` | served | `tenant` | `wikibaseclient` |  | `index`: view.entity_usage; graphs local | 0043 §10, 0047 §4.4 | §2.4 |
| `ExpandTemplates` |  |  | `mediawiki` | served | `tenant` | `pagetools` |  |  | 0047 §9 | §6.1 |
| `Export` |  |  | `mediawiki` | served | `tenant` | `pagetools` |  |  | 0047 §8 | §4.2 |
| `FewestRevisions` | `Fewestrevisions` |  | `mediawiki` | served | `tenant` | `maintenance` |  | `index`: view.page (ns, revisions); graphs local | 0047 §4.4 | §2.4 |
| `FileDuplicateSearch` |  |  | `mediawiki` | served | `tenant` | `media` |  | `index`: view.file_version (sha1); graphs local | 0039 §18 | §2.4 |
| `FilePath` | `Filepath` |  | `mediawiki` | served | `tenant` | `media` |  |  | 0039 §7 | — |
| `Fork` |  |  | `triplespace` | served | `tenant` | `pagetools` | restricted `createpage`; requires `pages.repos` |  | 0054 §2 | §6.1 |
| `GlobalBlock` |  |  | `GlobalBlocking` | served | `farm` | `instance` |  |  | 0028 §11 | §1.3 |
| `GlobalBlockList` |  | `ListGlobalBlocks` | `GlobalBlocking` | served | `farm` | `instance` |  |  | 0028 §11 | §1.3 |
| `GlobalContributions` |  |  | `GlobalContributions` | served | `tenant` | `users` |  |  | 0018 §8 | §1.3 |
| `GlobalGroupMembership` |  | `GlobalUserRights` | `CentralAuth` | served | `farm` | `instance` |  |  | 0028 §11 | §1.3 |
| `GlobalRecentChanges` |  |  | `triplespace` | served | `farm` | `instance` |  |  | 0028 §9 | §1.3 |
| `GlobalUsers` |  |  | `CentralAuth` | served | `farm` | `instance` |  |  | 0028 §11 | §1.3 |
| `GoToComment` |  |  | `DiscussionTools` | served | `tenant` | `redirects` |  |  | 0090 §9 | §6.1 |
| `GoToInterwiki` |  |  | `mediawiki` | declined: interwiki prefixes come from site aliases (0026 §2) and their links render as their targets | `tenant` | `redirects` |  |  | — | §7 |
| `GoToLinkedPage` |  |  | `Wikibase` | served | `tenant` | `wikibaserepo` |  |  | 0029 §5 | — |
| `IdentityConflicts` |  |  | `triplespace` | served | `tenant` | `identity` |  | `index`: view.link (status held); graphs local (widened live by graphs=all; 0047 §6) | 0004 §10, 0047 §6 | §2.4 |
| `Import` |  |  | `mediawiki` | served | `tenant` | `pagetools` | restricted `import` |  | 0047 §8 | §4.2 |
| `InstanceAction` |  |  | `triplespace` | served | `farm` | `instance` | unlisted |  | 0040 §7 | §1.3 |
| `InstanceSettings` |  |  | `triplespace` | served | `farm` | `instance` |  |  | 0085 §4 | §1.3 |
| `ItemByTitle` |  |  | `Wikibase` | served | `tenant` | `wikibaserepo` |  |  | 0026 §7, 0029 §5 | — |
| `ItemDisambiguation` |  |  | `Wikibase` | served | `tenant` | `wikibaserepo` |  |  | 0029 §3, 0047 §9 | §6.1 |
| `ItemsWithoutSitelinks` |  |  | `Wikibase` | served | `tenant` | `wikibaserepo` |  | `projection`: view.entity, view.sitelink; graphs local | 0047 §4.4 | §2.4 |
| `JavaScriptTest` |  |  | `mediawiki` | declined: a MediaWiki development tool | `tenant` | `wiki` |  |  | — | §7 |
| `Jobs` |  |  | `triplespace` | served | `both` | `changes` |  |  | 0010 §9, 0046 §4 | §1.3 |
| `LinkEntities` |  |  | `triplespace` | served | `tenant` | `identity` | restricted `ts-link` |  | 0047 §6 | §3.2 |
| `LinkSearch` |  |  | `mediawiki` | deferred: an external-links table (0047 open questions) | `tenant` | `redirects` |  |  | — | §7 |
| `ListDatatypes` |  |  | `Wikibase` | served | `tenant` | `wikibaserepo` |  |  | 0047 §9 | §6.1 |
| `ListDuplicatedFiles` |  | `ListFileDuplicates` | `mediawiki` | served | `tenant` | `media` |  | `projection`: view.file_version; graphs local | 0039 §18 | §2.4 |
| `ListFiles` | `Listfiles` | `FileList`, `ImageList` | `mediawiki` | served | `tenant` | `media` |  | `index`: view.file; graphs local | 0039 §18 | §2.4 |
| `ListGrants` | `Listgrants` |  | `mediawiki` | served | `tenant` | `users` |  |  | 0024 §9 | — |
| `ListGroupRights` | `Listgrouprights` | `UserGroupRights` | `mediawiki` | served | `tenant` | `users` |  |  | 0016 §7 | — |
| `ListProperties` |  |  | `Wikibase` | served | `tenant` | `wikibaserepo` |  | `index`: view.entity (type, datatype); graphs local | 0047 §4.4 | §2.4 |
| `ListRedirects` | `Listredirects` |  | `mediawiki` | served | `tenant` | `pages` |  | `index`: view.redirect joined to view.page; graphs local | 0051 §6 | §2.4 |
| `ListUsers` | `Listusers` | `UserList`, `Users`; section aliases: `Listadmins`→`/sysop`, `Listbots`→`/bot` | `mediawiki` | served | `tenant` | `users` |  | `index`: view.actor; graphs local | 0024 §9 | §2.4 |
| `LockDB` | `Lockdb` |  | `mediawiki` | declined: read-only is a tenant freeze (0018 §10) or an instance act (0040) | `tenant` | `wiki` |  |  | — | §7 |
| `Log` |  | `Logs` | `mediawiki` | served | `both` | `changes` |  |  | 0010 §12, 0023 §9, 0046 §4 | §1.3 |
| `LonelyPages` | `Lonelypages` | `OrphanedPages` | `mediawiki` | served | `tenant` | `maintenance` |  | `projection`: view.page_link, view.transclusion; graphs local | 0047 §4.4 | §2.4 |
| `LongPages` | `Longpages` |  | `mediawiki` | served | `tenant` | `maintenance` |  | `index`: view.page (ns, len); graphs local | 0047 §4.4 | §2.4 |
| `MediaStatistics` |  |  | `mediawiki` | served | `tenant` | `media` |  | `projection`: view.file_version; graphs local | 0039 §18 | §2.4 |
| `MergeHistory` |  |  | `mediawiki` | declined: it would move revisions between pages, which the log cannot do | `tenant` | `pagetools` |  |  | — | §7 |
| `MergeItems` |  | `MergeItem` | `Wikibase` | served | `tenant` | `wikibaserepo` | restricted `item-merge` |  | 0047 §5 | §3.1 |
| `MergeLexemes` |  |  | `WikibaseLexeme` | served | `tenant` | `wikibaserepo` |  |  | 0066 §7 | §6.5 |
| `MergeUpstream` |  |  | `triplespace` | served | `tenant` | `pagetools` | restricted `edit` |  | 0068 §6 | §6.1 |
| `MIMESearch` | `MIMEsearch` |  | `mediawiki` | served | `tenant` | `media` |  | `index`: view.file_version; graphs local | 0039 §18 | §2.4 |
| `MostCategories` | `Mostcategories` |  | `mediawiki` | served | `tenant` | `highuse` |  | `projection`: view.page_category; graphs local | 0047 §4.4 | §2.4 |
| `MostInterwikis` | `Mostinterwikis` |  | `mediawiki` | declined: interlanguage links are sitelinks (0026) | `tenant` | `highuse` |  |  | — | §7 |
| `MostLinkedCategories` | `Mostlinkedcategories` | `MostUsedCategories` | `mediawiki` | served | `tenant` | `highuse` |  | `projection`: view.page_category; graphs local | 0047 §4.4 | §2.4 |
| `MostLinkedFiles` | `Mostimages` | `MostFiles`, `MostImages` | `mediawiki` | served | `tenant` | `highuse` |  | `projection`: view.file_link; graphs local | 0047 §4.4 | §2.4 |
| `MostLinkedPages` | `Mostlinked` | `MostLinked` | `mediawiki` | served | `tenant` | `highuse` |  | `projection`: view.page_link; graphs local | 0047 §4.4 | §2.4 |
| `MostRevisions` | `Mostrevisions` |  | `mediawiki` | served | `tenant` | `highuse` |  | `index`: view.page (revisions); graphs local | 0047 §4.4 | §2.4 |
| `MostTranscludedPages` | `Mostlinkedtemplates` | `MostLinkedTemplates`, `MostUsedTemplates` | `mediawiki` | served | `tenant` | `highuse` |  | `projection`: view.transclusion; graphs local | 0047 §4.4 | §2.4 |
| `MovePage` | `Movepage` |  | `mediawiki` | served | `tenant` | `pagetools` | restricted `move` |  | 0047 §9 | §6.1 |
| `Mute` |  |  | `mediawiki` | deferred: undecided (0047 open questions) | `tenant` | `users` |  |  | — | §7 |
| `MyContributions` | `Mycontributions` | `MyContribs` | `mediawiki` | served | `tenant` | `unlisted` | unlisted |  | 0047 §9 | §6.1 |
| `MyLanguage` |  |  | `mediawiki` | served | `tenant` | `unlisted` | unlisted |  | 0047 §9 | §6.1 |
| `MyLanguageFallbackChain` |  |  | `Wikibase` | served | `tenant` | `wikibaserepo` |  |  | 0047 §9 | §6.1 |
| `MyLog` | `Mylog` |  | `mediawiki` | served | `tenant` | `unlisted` | unlisted |  | 0047 §9 | §6.1 |
| `MyPage` | `Mypage` |  | `mediawiki` | served | `tenant` | `unlisted` | unlisted |  | 0047 §9 | §6.1 |
| `MyTalk` | `Mytalk` |  | `mediawiki` | served | `tenant` | `unlisted` | unlisted |  | 0047 §9 | §6.1 |
| `MyUploads` | `Myuploads` | `MyFiles` | `mediawiki` | served | `tenant` | `unlisted` | unlisted |  | 0047 §9 | §6.1 |
| `NamespaceInfo` |  |  | `mediawiki` | served | `tenant` | `wiki` |  |  | 0047 §9 | §6.1 |
| `NewEntitySchema` |  |  | `EntitySchema` | served | `tenant` | `wikibaserepo` |  |  | 0064 §7 | §6.4 |
| `NewFiles` | `Newimages` | `NewImages` | `mediawiki` | served | `tenant` | `changes` |  | `index`: view.file_version; graphs local | 0039 §18 | §2.4 |
| `NewItem` |  | `CreateItem` | `Wikibase` | served | `tenant` | `wikibaserepo` |  |  | 0010 §2, 0029 §3, 0047 §5 | §3.1 |
| `NewLexeme` |  |  | `WikibaseLexeme` | served | `tenant` | `wikibaserepo` |  |  | 0066 §7 | §6.5 |
| `NewPages` | `Newpages` |  | `mediawiki` | served | `tenant` | `changes` |  | `index`: view.activity (creations, patrolled); graphs local | 0047 §4.4 | §2.4 |
| `NewProperty` |  | `CreateProperty` | `Wikibase` | served | `tenant` | `wikibaserepo` | restricted `property-create` |  | 0047 §5 | §3.1 |
| `NewSection` |  |  | `mediawiki` | served | `tenant` | `unlisted` | unlisted |  | 0047 §9 | §6.1 |
| `Notifications` |  | section aliases: `NotificationsMarkRead`→`(the page)` | `Echo` | served | `tenant` | `users` |  |  | 0021 §6 | §1.2 |
| `Nuke` |  |  | `Nuke` | served | `tenant` | `pagetools` | restricted `nuke` |  | 0047 §7 | §4.1 |
| `OAuth` |  |  | `OAuth` | served | `tenant` | `login` | unlisted |  | 0025 §1 | — |
| `OAuthConsumers` | `OAuthListConsumers` | `OAuthListConsumers`, `OAuthConsumerRegistration`, `OAuthManageConsumers` | `OAuth` | served | `farm` | `users` |  |  | 0025 §5, 0046 §8 | §1.3 |
| `PageData` |  |  | `mediawiki` | deferred: whether to alias it to the document node {base}/page/{id} (0008 §10) | `tenant` | `unlisted` |  |  | — | §7 |
| `PageHistory` |  | `History` | `mediawiki` | served | `tenant` | `unlisted` | unlisted |  | 0047 §9 | §6.1 |
| `PageInfo` |  | `Info` | `mediawiki` | served | `tenant` | `unlisted` | unlisted |  | 0047 §9 | §6.1 |
| `PageLanguage` |  |  | `mediawiki` | deferred: per-page content language, which nothing specifies | `tenant` | `pagetools` |  |  | — | §7 |
| `PagesWithBadges` |  | `QueryBadges` | `WikibaseClient` | served | `tenant` | `wikibaseclient` |  | `index`: view.sitelink (own host); graphs local | 0047 §4.4 | §2.4 |
| `PagesWithProp` |  | `PagesByProp` | `mediawiki` | served | `tenant` | `pages` |  | `index`: view.page_prop (name, sortkey, page_id); graphs local | 0055 §6 | §2.4 |
| `PasswordPolicies` |  |  | `mediawiki` | served | `tenant` | `users` |  |  | 0047 §9 | §6.1 |
| `PasswordReset` |  |  | `mediawiki` | served | `tenant` | `users` |  |  | 0047 §9 | §6.1 |
| `PendingSubsidiaries` |  |  | `triplespace` | served | `tenant` | `users` | restricted `userrights` |  | 0025 §5 | — |
| `PermanentLink` |  | `PermaLink` | `mediawiki` | served | `tenant` | `redirects` | unlisted |  | 0019 §8, 0021 §4 | — |
| `Preferences` |  | section aliases: `DisplayNotificationsConfiguration`→`#notifications` | `mediawiki` | served | `tenant` | `users` | restricted `editmyoptions` |  | 0085 §5 | §1.2 |
| `PrefixIndex` | `Prefixindex` |  | `mediawiki` | served | `tenant` | `pages` |  | `index`: view.page (ns, title); graphs local | 0047 §4.4 | §2.4 |
| `Proposals` |  |  | `triplespace` | served | `tenant` | `identity` |  |  | 0067 §7 | §3.2 |
| `ProtectedPages` | `Protectedpages` |  | `mediawiki` | served | `tenant` | `maintenance` |  | `index`: view.acl; graphs local | 0016 §7, 0023 §9 | §2.4 |
| `ProtectedTitles` | `Protectedtitles` |  | `mediawiki` | served | `tenant` | `maintenance` |  | `index`: view.page (reserved); graphs local | 0023 §9 | §2.4 |
| `ProtectPage` |  | `Protect` | `mediawiki` | served | `tenant` | `unlisted` | unlisted |  | 0047 §9 | §6.1 |
| `Providers` |  |  | `triplespace` | served | `both` | `wiki` |  |  | 0022 §11 | §1.3 |
| `Purge` |  |  | `mediawiki` | served | `tenant` | `unlisted` | unlisted |  | 0047 §9 | §6.1 |
| `Query` |  |  | `triplespace` | served | `tenant` | `wikibaserepo` | requires `query.enabled` |  | 0059 §6 | §6.1 |
| `Random` | `Randompage` | `RandomPage` | `mediawiki` | served | `tenant` | `redirects` |  | `index`: view.page (ns, random); graphs local | 0047 §4.4 | §2.4 |
| `RandomInCategory` |  |  | `mediawiki` | served | `tenant` | `redirects` |  | `index`: view.page_category, view.page (random); graphs local | 0047 §4.4 | §2.4 |
| `RandomRedirect` | `Randomredirect` |  | `mediawiki` | served | `tenant` | `redirects` |  | `index`: view.redirect joined to view.page (random); graphs local | 0051 §6 | §2.4 |
| `RandomRootpage` | `Randomrootpage` |  | `mediawiki` | served | `tenant` | `redirects` |  | `index`: view.page (ns, random); graphs local | 0047 §4.4 | §2.4 |
| `RecentChanges` | `Recentchanges` |  | `mediawiki` | served | `tenant` | `changes` |  |  | 0010 §7, 0020 §4 | — |
| `RecentChangesLinked` | `Recentchangeslinked` | `RelatedChanges` | `mediawiki` | served | `tenant` | `changes` |  |  | 0020 §4 | — |
| `Redirect` |  |  | `mediawiki` | served | `tenant` | `redirects` |  |  | 0007 §2, 0039 §7, 0047 §9 | §6.1 |
| `RedirectEntity` |  | `EntityRedirect`, `ItemRedirect`, `RedirectItem` | `Wikibase` | served | `tenant` | `wikibaserepo` | restricted `item-redirect` |  | 0047 §5 | §3.1 |
| `RemoveGlobalBlock` |  | `GlobalUnblock` | `GlobalBlocking` | served | `farm` | `instance` |  |  | 0047 §9 | §6.1 |
| `RenameUser` | `Renameuser` |  | `mediawiki` | served | `tenant` | `users` | restricted `renameuser` |  | 0047 §9 | §6.1 |
| `RevisionDelete` | `Revisiondelete` |  | `mediawiki` | served | `tenant` | `pagetools` | restricted `deleterevision` |  | 0023 §9, 0047 §9 | §6.1 |
| `RunJobs` |  |  | `mediawiki` | declined: internal to MediaWiki | `tenant` | `unlisted` |  |  | — | §7 |
| `Search` |  |  | `mediawiki` | served | `tenant` | `redirects` |  |  | 0010 §3, 0047 §9 | §6.1 |
| `SetAliases` |  |  | `Wikibase` | served | `tenant` | `wikibaserepo` |  |  | 0047 §5 | §3.1 |
| `SetDescription` |  |  | `Wikibase` | served | `tenant` | `wikibaserepo` |  |  | 0047 §5 | §3.1 |
| `SetEntitySchemaLabelDescriptionAliases` |  |  | `EntitySchema` | served | `tenant` | `wikibaserepo` |  |  | 0064 §7 | §6.4 |
| `SetLabel` |  |  | `Wikibase` | served | `tenant` | `wikibaserepo` |  |  | 0047 §5 | §3.1 |
| `SetLabelDescriptionAliases` |  |  | `Wikibase` | served | `tenant` | `wikibaserepo` |  |  | 0047 §5 | §3.1 |
| `SetSiteLink` |  |  | `Wikibase` | served | `tenant` | `wikibaserepo` |  |  | 0047 §5 | §3.1 |
| `ShortPages` | `Shortpages` |  | `mediawiki` | served | `tenant` | `maintenance` |  | `index`: view.page (ns, len); graphs local | 0047 §4.4 | §2.4 |
| `SpecialPages` | `Specialpages` |  | `mediawiki` | served | `both` | `other` |  |  | 0010 §2, 0047 §9 | §6.1 |
| `Statistics` |  | `Stats` | `mediawiki` | served | `tenant` | `wiki` |  |  | 0047 §9, §13 | §6.1 |
| `Tags` |  |  | `mediawiki` | served | `tenant` | `changes` |  |  | 0030 §10 | — |
| `Takedown` |  |  | `triplespace` | served | `farm` | `instance` | unlisted |  | 0039 §18 | §1.3 |
| `Takedowns` |  |  | `triplespace` | served | `farm` | `instance` | restricted `ts-takedown` |  | 0039 §18 | §1.3 |
| `TalkPage` |  |  | `mediawiki` | served | `tenant` | `unlisted` | unlisted |  | 0047 §9 | §6.1 |
| `Tenancy` |  |  | `triplespace` | served | `both` | `redirects` | unlisted |  | 0028 §11, 0046 §9, 0085 §4 | §1.3 |
| `Tenants` |  |  | `triplespace` | served | `farm` | `instance` |  |  | 0018 §11, 0046 §9 | §1.3 |
| `TrackingCategories` |  |  | `mediawiki` | served | `tenant` | `pages` |  | `index`: view.category; 0042 §9 tracking categories; graphs local | 0047 §4.4 | §2.4 |
| `TransferAccount` |  |  | `triplespace` | served | `tenant` | `users` | restricted `ts-transferaccount` |  | 0024 §9 | — |
| `Unblock` |  |  | `mediawiki` | served | `tenant` | `users` | restricted `block` |  | 0047 §9 | §6.1 |
| `UncategorizedCategories` | `Uncategorizedcategories` |  | `mediawiki` | served | `tenant` | `maintenance` |  | `projection`: view.page_category; graphs local | 0047 §4.4 | §2.4 |
| `UncategorizedFiles` | `Uncategorizedimages` | `UncategorizedImages` | `mediawiki` | served | `tenant` | `maintenance` |  | `projection`: view.page_category, view.file; graphs local | 0039 §18 | §2.4 |
| `UncategorizedPages` | `Uncategorizedpages` |  | `mediawiki` | served | `tenant` | `maintenance` |  | `projection`: view.page_category; graphs local | 0047 §4.4 | §2.4 |
| `UncategorizedTemplates` | `Uncategorizedtemplates` |  | `mediawiki` | served | `tenant` | `maintenance` |  | `projection`: view.page_category; graphs local | 0047 §4.4 | §2.4 |
| `UnconnectedPages` |  | `WithoutConnection`, `WithoutSitelinks` | `WikibaseClient` | served | `tenant` | `wikibaseclient` |  | `projection`: view.page, view.sitelink (own host); graphs local | 0038 §6, 0047 §4.4 | §2.4 |
| `Undelete` |  |  | `mediawiki` | served | `tenant` | `pagetools` | restricted `browsearchive` |  | 0023 §9 | — |
| `UnlockDB` | `Unlockdb` |  | `mediawiki` | declined: read-only is a tenant freeze (0018 §10) or an instance act (0040) | `tenant` | `wiki` |  |  | — | §7 |
| `UnusedCategories` | `Unusedcategories` |  | `mediawiki` | served | `tenant` | `maintenance` |  | `projection`: view.category, view.page_category; graphs local | 0047 §4.4 | §2.4 |
| `UnusedFiles` | `Unusedimages` | `UnusedImages` | `mediawiki` | served | `tenant` | `maintenance` |  | `projection`: view.file, view.file_link; graphs local | 0039 §18 | §2.4 |
| `UnusedTemplates` | `Unusedtemplates` |  | `mediawiki` | served | `tenant` | `maintenance` |  | `projection`: view.transclusion; graphs local | 0047 §4.4 | §2.4 |
| `UnwatchedPages` | `Unwatchedpages` |  | `mediawiki` | declined: the watch set is private state (0020 §3); an aggregate over it would make the report projection a reader of private | `tenant` | `maintenance` |  |  | — | §7 |
| `Upload` |  |  | `mediawiki` | served | `tenant` | `media` | restricted `upload` |  | 0039 §18 | — |
| `UploadStash` |  |  | `mediawiki` | served | `tenant` | `media` | restricted `upload` |  | 0047 §9 | §6.1 |
| `UserLogin` | `Userlogin` | `Login` | `mediawiki` | served | `tenant` | `login` |  |  | 0010 §10 | — |
| `UserLogout` | `Userlogout` | `Logout` | `mediawiki` | served | `tenant` | `login` |  |  | 0047 §9 | §6.1 |
| `UserRights` | `Userrights` | `MakeSysop`, `MakeBot` | `mediawiki` | served | `tenant` | `users` |  |  | 0016 §7, 0024 §9 | — |
| `Version` |  |  | `mediawiki` | served | `both` | `wiki` |  |  | 0077 | §5 |
| `WantedCategories` | `Wantedcategories` |  | `mediawiki` | served | `tenant` | `maintenance` |  | `projection`: view.page_category, view.page; graphs local | 0047 §4.4 | §2.4 |
| `WantedFiles` | `Wantedfiles` |  | `mediawiki` | served | `tenant` | `maintenance` |  | `projection`: view.file_link, view.file; graphs local | 0047 §4.4 | §2.4 |
| `WantedPages` | `Wantedpages` | `BrokenLinks` | `mediawiki` | served | `tenant` | `maintenance` |  | `projection`: view.page_link, view.page; graphs local | 0047 §4.4 | §2.4 |
| `WantedTemplates` | `Wantedtemplates` |  | `mediawiki` | served | `tenant` | `maintenance` |  | `projection`: view.transclusion, view.page; graphs local | 0047 §4.4 | §2.4 |
| `Watchlist` |  |  | `mediawiki` | served | `tenant` | `changes` | restricted `viewmywatchlist` |  | 0020 §4 | — |
| `WhatLinksHere` | `Whatlinkshere` |  | `mediawiki` | served | `tenant` | `pagetools` |  |  | 0010 §12 | — |
| `WikiSettings` |  |  | `triplespace` | served | `tenant` | `wiki` |  |  | 0085 §4 | — |
| `WithoutInterwiki` | `Withoutinterwiki` |  | `mediawiki` | declined: interlanguage links are sitelinks (0026) | `tenant` | `maintenance` |  |  | — | §7 |
