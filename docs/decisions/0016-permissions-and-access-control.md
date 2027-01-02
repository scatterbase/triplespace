# 0016. Permissions and access control

- **Status:** Proposed
- **Date:** 2026-09-26
- **Updated:** 2027-01-01 (A60)
- **Author:** James Hare / Claude Fable
- **Uses:** [MediaWiki API contract](../api/mediawiki-compat.md)

## Context

[0012](0012-api-requirements.md) §8 names the rights Triplespace needs and reuses MediaWiki's where they exist, but leaves open which groups hold them. Seven ADRs carry a permissions question that depends on the answer: who may run `retain` and `convert` or set the default retention policy ([0002](0002-source-graphs-and-mass-ingest.md)); who may assert `same-as` and `different-from` or resolve conflicts ([0004](0004-identity-clusters-and-equivalence.md)); who may rename, hide or vanish accounts and remove links ([0007](0007-actor-identity.md)); who may create, move, delete and protect pages ([0008](0008-namespaces-and-document-pages.md)); who may revert jobs, see hidden usernames, erase, or retain from the history page ([0010](0010-site-ui.md)); who may protect, block and change rights ([0011](0011-logs.md)); and how erasure reasons are shown ([0006](0006-log-integrity-and-erasure.md), 0010, 0011).

Two models are already in play.

**MediaWiki's.** Users belong to groups; groups hold named rights; a user's rights are the union over their groups. `*` is everyone, `user` every registered account, and `sysop`, `bureaucrat` and `suppress` hold the administrative rights. Page protection adds a restriction on top: an action on a protected page also requires membership in the protecting group, until an expiry. Blocks take rights away from one account. `$wgRevokePermissions` can subtract rights from a group, but Wikimedia does not use it. Clients read all of this from `meta=siteinfo&siprop=usergroups`, `meta=userinfo&uiprop=rights|groups`, `list=users&usprop=groups|rights`, and change it with `action=userrights`, `action=protect` and `action=block` ([mediawiki-compat.md](../api/mediawiki-compat.md) §5). Wikibase adds `item-term`, `property-term`, `item-merge`, `item-redirect` and `property-create`.

**Scatterbase's.** Its decision record says: "The early permission set was view, edit, delete, view_deleted, and block_user. owner has all permissions and universe covers everyone. The API should create users, groups, memberships, and permissions, and set URI ACLs that can govern blobs and views and potentially individual claims. Authentication is pluggable, with a simple single user fallback. Exact matching, inheritance, deny precedence, a property specific rule, and whether ACL changes are themselves signed claims remain open."

The two agree on the shape: users, groups, memberships, named permissions, and restrictions attached to things by URI. This ADR adopts Scatterbase's vocabulary for the parts MediaWiki has no name for, and MediaWiki's names for everything MediaWiki clients will see, so that one model serves both products and Scatterbase can inherit it.

## Decision

### 1. Vocabulary

*Current text: [09](../architecture/09-security-and-moderation.md) §1.1.*

### 2. Permissions

*Current text: [09](../architecture/09-security-and-moderation.md) §2.1, §2.2, §2.3.*

### 3. Groups, memberships and blocks

*Current text: [09](../architecture/09-security-and-moderation.md) §3.1, §3.2, §3.3, §3.4, §3.5, §3.6.*

### 4. ACLs (amends 0005 §4.1)

*Current text: [09](../architecture/09-security-and-moderation.md) §4.1, §4.2, §4.3, §4.4, §4.5, §4.6.*

### 5. What each earlier ADR's question resolves to

*Current text: [09](../architecture/09-security-and-moderation.md) §2.4, §6.*

### 6. Erasure visibility (settles 0006, 0010 and 0011)

*Current text: [09](../architecture/09-security-and-moderation.md) §6.6.*

### 7. API and UI

*Current text: [18](../architecture/18-api.md) §1.5, §2.2, §2.3, §3.2.*

### 8. Scatterbase

*Current text: [22](../architecture/22-crates-and-stack.md) §1.3.*

### 9. Crates (amends 0005 §2)

*Current text: [22](../architecture/22-crates-and-stack.md) §2.1.*

## Consequences

- **Every earlier permissions question has an answer**, and each is one row in §2 or §5 rather than a new mechanism.
- **MediaWiki clients and users see MediaWiki.** The same groups, rights, modules and special pages, with `universe` and `owner` as the only names they have not seen before.
- **One negative rule.** Blocks are the only way to take a permission away from someone who holds it through a group. This is simpler than MediaWiki, which also has `$wgRevokePermissions`, and it is the answer to Scatterbase's deny question.
- **Permissions have history.** Groups and ACLs are `config` records, memberships and blocks are `actors` records; all are signed, ordered and rebuildable, and each projects as the log event MediaWiki would write.
- **A vanished account loses its memberships**, because they are keyed to it and erased with it. An `owner` cannot vanish while sole member.
- **Graph ACLs replace the *writers* field**, so [0005](0005-crate-organization.md) §4.1's registry entry has one field fewer and one more record kind beside it.
- **Scatterbase gets a permission system it did not have to design**, at the cost of adopting MediaWiki's right names for the five it had.

## Open questions

- **Q1. `statement` and `property` ACL targets.** *Settled by [0023](0023-moderation.md) §2.*
- **Q2. `autoconfirmed` thresholds** and whether they should follow Wikimedia's defaults. [0030](0030-edit-filters.md) asks the same of autopromotion.
- **Q3. Rate limits and throttles.** *Settled by [0024](0024-subsidiary-accounts.md) §5.*
- **Q4. Patrolling and `autopatrol`.** *Settled by [0023](0023-moderation.md) §6 and §11.*
- **Q5. Abuse filters.** *Settled by [0030](0030-edit-filters.md).*
- **Q6. Whether `owner` should be a single account rather than a group.** *Settled by A11.*
- **Q7. Group membership privacy.** *Settled by A11: no. Every membership is public, as `list=users&usprop=groups` and the `rights/rights` event ([0011](0011-logs.md) §6.1) promise; an instance that wants a discreet suppression team keeps it small.*
- **Q8. The log event for a change of `includes`.** *Settled by A47.*

## References

- [Manual:User rights](https://www.mediawiki.org/wiki/Manual:User_rights), [Manual:$wgGroupPermissions](https://www.mediawiki.org/wiki/Manual:$wgGroupPermissions), [Manual:$wgRevokePermissions](https://www.mediawiki.org/wiki/Manual:$wgRevokePermissions)
- [Manual:Protection](https://www.mediawiki.org/wiki/Manual:Protection), [Manual:Block and unblock](https://www.mediawiki.org/wiki/Manual:Block_and_unblock)
- [Wikibase user rights](https://www.mediawiki.org/wiki/Wikibase/Installation/Advanced_configuration#User_rights)
- [API:Userrights](https://www.mediawiki.org/wiki/API:Userrights), [API:Protect](https://www.mediawiki.org/wiki/API:Protect), [API:Block](https://www.mediawiki.org/wiki/API:Block)
- Scatterbase decision record (permissions, `owner`, `universe`, URI ACLs)

## Amendment log

### A1. Crate table

- **Date:** 2026-09-26
- **Source:** 0005 §2, revision of 2026-09-26
- **Change:** supersedes §9
- **Summary:** 0005 §2 became the one crate table CI checks, and carries every change this section listed (0005 A11).

Replaced text: §9 of this ADR.

### A2. Threads

- **Date:** 2026-09-27
- **Source:** 0019 §12
- **Change:** extends §2; amends §4
- **Summary:** `ts-editpost`, and the thread operations under the existing rights. A talk page encloses the threads attached to it. The enclosure clause had been written into §4 in place.

Replaced text: not recorded. 0016 was revised in place before the repository's history begins (commit `1e53c95`, 2026-09-27).

### A3. Watchlists

- **Date:** 2026-09-27
- **Source:** 0020 §7
- **Change:** extends §2
- **Summary:** `viewmywatchlist` and `editmywatchlist`.

### A4. Preferences and contacts

- **Date:** 2026-09-27
- **Source:** 0021 §9
- **Change:** extends §2
- **Summary:** `editmyoptions` and `viewmyprivateinfo`.

### A5. Federation

- **Date:** 2026-09-27
- **Source:** 0022 §8, §12
- **Change:** extends §2, §3
- **Summary:** The `federated` group, holding no permissions; `ts-config` and `protect` for federation settings and inbound replies. §3 had been given the group in place.

### A6. Moderation

- **Date:** 2026-09-27
- **Source:** 0023 §1–3, §11
- **Change:** amends §4, §8; extends §2
- **Summary:** ACLs restrict `read` as well as write permissions, which is what deletion, revision-hiding, suppression and username-hiding are. Two target kinds are added, `record` (with a `parts` list) and `actor`. The record is the payload type `scatter:v0/acl`, not a config kind: graph ACLs are appended to `config`; every other target's ACL is a moderation record in the tenant `log` partition, so that suppressions stay out of public dumps. Writing a `read` ACL needs `delete`, `deleterevision`, `suppressrevision` or `hideuser` by target, as 0023 §11 lists. §11 adds `patrol`, `autopatrol` and the `autopatrolled` group. 0023's amendment of 2026-09-27 added the `statement` and `property` targets, whose rows §4 had been given in place. This settled Q1 and Q4.

Replaced text: §4 of this ADR.

### A7. Subsidiaries

- **Date:** 2026-09-27
- **Source:** 0024 §3, §5, §11
- **Change:** amends §2, §3; extends §2
- **Summary:** An operator's blocks reach their subsidiaries, and the ownership rules gain the operator's; a key's grants intersect the permissions; `createaccount`, `ts-transferaccount` and `noratelimit`. Rate limits are site configuration by action class, which settled Q3.

Replaced text: §3 of this ADR.

### A8. OAuth

- **Date:** 2026-09-27
- **Source:** 0025 §3, §10
- **Change:** extends §2; amends §3
- **Summary:** The `mwoauth*` permissions; a `pending` subsidiary does not receive implicit `user`. §3 had been given the `pending` clause in place.

Replaced text: not recorded. 0016 was revised in place before the repository's history begins (commit `1e53c95`, 2026-09-27).

### A9. Global groups and blocks

- **Date:** 2026-09-27
- **Source:** 0028 §3–4
- **Change:** amends §3
- **Summary:** A tenant account's effective permissions include the global groups, and subtract the global blocks, of the farm account it is publicly linked to.

Replaced text: the block rule as A7 quotes it.

### A10. Edit filters

- **Date:** 2026-09-27
- **Source:** 0030 §12
- **Change:** extends §2
- **Summary:** The `abusefilter-*` rights. This settled Q5.

### A11. Decisions of 2026-09-27 (evening)

- **Date:** 2026-09-27
- **Source:** Direct: James, decisions of 2026-09-27 (evening)
- **Change:** amends §3
- **Summary:** `local:1` is created with a binding to the built-in `password` issuer and a password the CLI sets, in place of "a login token", since a primary account holds no token (decision 1, recorded as 0007 A3). `owner` stays a group with at least one member; `instance.owner_of_record` names a legal owner and grants nothing (decision 8). Every membership is public (decision 8). The password binding had been written into §3 in place. This settled Q6 and Q7.

Replaced text: not recorded. 0016 was revised in place before the repository's history begins (commit `1e53c95`, 2026-09-27).

### A12. Adopted owners

- **Date:** 2026-09-28
- **Source:** 0035 §5
- **Change:** amends §3
- **Summary:** On a tenant that adopts an existing Wikibase, `instance create --adopt {source} --owner {user_id}` creates the owner under the source's user ID instead of `local:1`, with the same password binding, and sets the user-ID floor; "`local:1`" here reads as "the owner account".

Replaced text: §3 of this ADR.

### A13. Files

- **Date:** 2026-09-30
- **Source:** 0039 §10, §21
- **Change:** extends §2, §6
- **Summary:** The file rights and the operator rights `ts-takedown`, `ts-expunge` and `ts-viewtakedown`, evaluated on the primary tenant; erasures the instance makes follow §6's rule. §2 had been given three rows in place.

### A14. Instance rights

- **Date:** 2026-09-30
- **Source:** 0040 §7, §9
- **Change:** extends §2, §6
- **Summary:** By section:
  - §2: **Instance rights** authorize instance acts and are evaluated only on the primary tenant or through a global group at the farm base: `ts-keys`, `ts-config` at the farm base, `abusefilter-modify` for global filters, `userrights`, `block` and `renameuser` on farm accounts, `ts-takedown` and `ts-expunge`. A new right, `ts-viewoperator` (`owner`), reveals which operator carried out an instance act.
  - §6: Erasures the instance makes in a tenant's partitions (an operator's expunge, scheduled reclamation of long-deleted file versions) follow the same rule. They are attributed to the instance operator, and their authority is a record in the instance `log`.

### A15. The primary tenant

- **Date:** 2026-09-30
- **Source:** 0046 §1, §8
- **Change:** amends §3; extends §2
- **Summary:** `instance create` creates `owner` on the **primary tenant**, and that group is the instance's `owner`: the one that holds `ts-keys` and `ts-primary`. A tenant created later has an `owner` of its own, which is that wiki's owner and exercises no instance right there. `ts-primary`, `mwoauthmanageconsumer` and `ts-runjob` for instance jobs join the instance rights. §2 had been given the `ts-primary` row in place.

Replaced text: the `owner` paragraph as A12 quotes it.

### A16. Nuke

- **Date:** 2026-10-01
- **Source:** 0047 §12
- **Change:** extends §2
- **Summary:** `nuke`, MediaWiki's right from the Nuke extension, runs `Special:Nuke`; default `sysop`, and part of the `delete` grant.

### A17. Boards

- **Date:** 2026-10-01
- **Source:** 0049 §7
- **Change:** amends §4
- **Summary:** A talk page or board encloses the threads whose **home** it is. A thread only listed on it is not enclosed by it; the page's `edit` ACL governs what may be listed there.

Replaced text: §4 of this ADR.

### A18. Converted to the 0050 format

- **Date:** 2026-10-01
- **Source:** 0050 §13
- **Change:** consolidates §2–9
- **Summary:** A1–A17 were folded into the Decision; the permissions later ADRs add are indexed in one table in §2, which points to the ADR that specifies each. The open questions were numbered. No decision changed. Before this, A6, A12, A13 (in part), A14, A15 (in part), A16 and A17 were blockquotes; A2, A5, A8, A11, A13 and A15 had also been written in place; the other entries were recorded only in other ADRs. The file before conversion is commit `0b26a3a`.

### A19. Redirect rights

- **Date:** 2026-10-01
- **Source:** 0051 §8
- **Change:** extends §2
- **Summary:** `suppressredirect`, `delete-redirect`, `move-subpages`, `move-rootuserpages` and `move-categorypages`, with MediaWiki's default groups.

### A20. Forking needs no new right

- **Date:** 2026-10-01
- **Source:** 0054 §8
- **Change:** extends §2
- **Summary:** A fork is an edit: `createpage` and `edit` on the title, with the history, dependency and talk-page seeding part of what saving means, and `import` not required. Copying a fork's files needs the upload rights.

### A21. Confidential `read` restrictions, the tenant and set targets

- **Date:** 2026-10-01
- **Source:** 0056 §3, §4, §13
- **Change:** amends §2, §4; extends §4, §7
- **Summary:** `protect` may restrict `read`: a confidential restriction, distinct from the moderation kind that deletion and suppression set, which keeps the target live for its group and absent for everyone else; the setting actor must be a member of the group named. Two ACL targets are added: `tenant`, the root of enclosure and a tenant's visibility, and `set`, a grouping of pages, entities and threads by ID that only `protect` can change. The REST routes for both are in 0056 §13.

Replaced text: §2 of this ADR; §4 of this ADR.

### A22. How `instance create` sets the owner's password

- **Date:** 2026-10-03
- **Source:** Direct: James, decision of 2026-10-03 (`triplespace-accounts`, `triplespace-api-action`, `triplespace-server`, `scatter-adapter-internetdomains`)
- **Change:** extends §3
- **Summary:** The password `instance create` gives the first administrator comes from `--owner-password-file` or `TRIPLESPACE_OWNER_PASSWORD`; without either the owner has no binding until `triplespace password set`. The owner group is written to the tenant's `config` as `group:owner`; the other default groups come from the embedded registry until an instance customizes them.

### A23. MediaWiki names are the permission names

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** amends §1
- **Summary:** The MediaWiki names are the permission names. The Scatterbase column of §1's mapping table (`view`, `view_deleted`, `block_user`) is historical: it records where the five early permissions came from and names nothing a client or a record uses. (PENDING C10)

Replaced text: §1 of this ADR.

### A24. Rights the index of later ADRs lacked

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** extends §2
- **Summary:** The table of permissions added by later ADRs gains `browsearchive` in the Moderation row (0023 §11) and `managechangetags` and `changetags` in the Edit filters row (0030 §5), and the instance-rights list gains `ts-viewoperator` (0040 §9). `docs/registry/groups.toml` already carries all four. (PENDING C11)

### A25. Jobs run under subsidiaries

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** amends §2
- **Summary:** Jobs run under subsidiaries: `ts-runjob` defaults to `bot` everywhere, and §2 drops `sysop` from its default groups. An administrator runs a job by creating or approving a subsidiary they operate (0024 §3); 0047 §12's `sysop` job rate row goes with it (0047's log). James: "administrators should be able to run jobs under subsidiaries", read as this. (PENDING C14)

Replaced text: §2 of this ADR.

### A26. The `actors` graph's record kinds

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** corrects §4
- **Summary:** The default graph ACL table's `actors` row names the records by their payload types: "`membership` and `block` records" (payload type `scatter:v0/membership`, as §3 says), not "`rights` and `block` records"; `rights/rights` is the log event a membership projects as, not the record. (PENDING C15)

Replaced text: §4 of this ADR.

### A27. `deletedhistory` and `deletedtext` gate nothing

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** corrects §2, §5
- **Summary:** `deletedhistory` and `deletedtext` are reported to MediaWiki clients by members of the deletion group and gate no evaluation of their own: what may still be seen is decided by the `read` ACL's group (0023 §11). §5's answer to 0010's "see hidden usernames" is therefore membership in the deletion group, not `deletedhistory`. (PENDING C16)

Replaced text: §2 of this ADR; §5 of this ADR.

### A28. Retiring an ACL over REST

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** extends §7
- **Summary:** `DELETE /acl/{kind}/{id}` under `triplespace/v0` retires an ACL, beside the `GET` and `PUT` of §7; 0023 §8 already assumes it. (PENDING E38)

### A29. Current text relocated to the architecture chapters

- **Date:** 2026-10-09
- **Source:** 0050 §14
- **Change:** relocates §1–§9

### A30. `autoconfirmed` is an implicit group computed from `view.actor`; `pending` is OAuth-only

- **Date:** 2026-10-09
- **Source:** Direct: James, design review of 2026-10-09
- **Change:** corrects §3
- **Summary:** `autoconfirmed` is an implicit group, like `user`: no membership record is written for it, and an account is a member once `view.actor.created_at` and `view.actor.editcount` meet the age and edit-count thresholds set in `site` configuration; `editcount` is maintained by the activity projection from the account's local `edit` rows, erased ones included and job rows excluded, so a bot's job writes do not confirm its operator. Hand-made subsidiaries are never pending: `pending` is a status only an OAuth authorization sets, the MCP requirement is the `basic` grant, and `instance create` puts the sync subsidiaries in `bot`. (REVIEW G40)

Replaced text: 09 §3.1.

### A31. Global groups are copied from the registry at `instance create` and kept by `registry sync`

- **Date:** 2026-10-09
- **Source:** Direct: James, design review of 2026-10-09
- **Change:** extends §3
- **Summary:** An instance's `config` starts as a copy of the registry, the default groups of §3 included: `instance create` appends a config record for every registry entry, `triplespace-cli registry sync` appends records for registry entries newer than the instance's under the instance attestation, and `instance check` warns when the instance is behind; every config record carries a per-kind `schema` integer and `view.registry` projects an unknown kind or schema opaquely. The ledger's verb is amends; §3's chapter text (09 §3.1–§3.6) says nothing about how the shipped groups reach an instance's log, so this entry extends; the contradicted text is 0015 §3's and §5's, logged there as 0015 A58. (REVIEW G36)

### A32. `property-create` is held by `user` by default; `ts-linkproperty` links properties

- **Date:** 2026-10-09
- **Source:** Direct: James, review of `Special:NewProperty` on 2026-10-09
- **Change:** amends §2, §5
- **Summary:** `property-create` is granted to `user` by default, as a stock Wikibase grants it, so a registered account can create properties through `wbeditentity` and `Special:NewProperty`, and Wikibase clients (WikibaseIntegrator, WikidataIntegrator, Pywikibot) that create properties work unchanged. `propertycreator` and `sysop` keep it, so a tenant that wants Wikidata's arrangement removes it from `user` in its configuration. What changes predicates for every consumer stays restricted: `equivalent-property` links and the cross-namespace property redirect of 0004 A4 move from `property-create` to a new right, `ts-linkproperty`, held by `propertycreator` and `sysop` (0004 A22). `wbeditentity` with `new=property` enforces it, which it had not before. A key exercises `property-create` through the `editentity` or `createeditmovepage` grant, and `ts-linkproperty` through `editentity` (0024 A18).

Replaced text: 09 §2.2, §2.4.

### A33. `ts-config` covers the settings routes and pages

- **Date:** 2026-10-17
- **Source:** 0085 §3
- **Change:** extends §2
- **Summary:** `ts-config` is the right that writes `site` settings, instance defaults and locks through `PATCH /settings` and the settings pages, as it is for every config record, unless a setting's registry entry names a stronger right; reading settings needs only what reading the tenant needs. The chapter row is 09 §2.2.

### A34. `confirmaccount` and `skipcaptcha`; closing registration

- **Date:** 2026-10-17
- **Source:** 0087 §1, §6, §7
- **Change:** extends §2
- **Summary:** Two permissions under their MediaWiki extensions' names and defaults: `confirmaccount` (ConfirmAccount; `bureaucrat`), reviewing account requests and, under `account.approval`, creating an account for another at once; and `skipcaptcha` (ConfirmEdit; `bot`, `sysop`), exemption from every challenge trigger. A tenant closes registration by taking `createaccount` from `universe`, as a private tenant does; `groups.toml` moves `createaccount` from `autoconfirmed` to `universe`, as 0024 A13 decided. The chapter rows are 09 §2.2.

Replaced text: 09 §2.2.

### A35. A group may include others

- **Date:** 2026-10-22
- **Source:** Direct: James, design discussion of 2026-10-22
- **Change:** extends §3
- **Summary:** A `group` record may carry `includes`, a list of group names or `"*"` for every group but `owner`. Its members count as members of each included group in every ACL test, `read` included, and receive none of their permissions. Inclusion is one level deep, so there are no chains or cycles. Changing `includes` needs `userrights` as well as `ts-config`, because it changes who may read, and notifies the members of each newly included group that a confidential restriction names. This is how a tenant gives one class of accounts, such as auditors, access to every department's restricted pages without the software granting anyone a bypass (0056 A18).

### A36. Delegated membership and scoped groups

- **Date:** 2026-10-22
- **Source:** Direct: James, design discussion of 2026-10-22
- **Change:** extends §3
- **Summary:** So that a department can run its own administrators and its own membership without anyone holding `userrights`, which reaches every group (0056 A18). (1) **Delegated membership,** after MediaWiki's `$wgAddGroups`, `$wgRemoveGroups`, `$wgGroupsAddToSelf` and `$wgGroupsRemoveFromSelf`: a `group` record may carry `adds` and `removes`, lists of groups its members may add others to and remove others from, and `adds_self` and `removes_self`, the groups they may join or leave themselves, empty unless set; adding and removing are listed apart. None of the four may name `owner` or a group holding `userrights` or `ts-config`. (2) **Scoped groups:** a `group` record may carry `within`, namespaces and sets; its permissions hold only on targets those enclose, so department administrators fail closed where restricting unscoped groups space by space fails open. A scoped group may hold only permissions that act on a page, entity or thread. Membership in it counts everywhere in ACL tests. A move needs the permission at both ends. `meta=userinfo` reports scoped permissions under `ts-scopedrights`, apart from `rights`. The scope lives on the group, not on the membership, so that a tenant's delegation reads in one place and pairs with the add lists (`hr-admins` scoped to the HR set, adding to `hr`); a scope per membership was considered and not taken. Changing any of these fields needs `userrights` as well as `ts-config`. Every membership written under them projects and notifies as one written under `userrights` does.

### A37. `owner` reads everything and is a bootstrap role; `auditor`; inclusion is for reading

- **Date:** 2026-10-23
- **Source:** Direct: James, design discussion of 2026-10-23
- **Change:** amends §3
- **Summary:** `owner` holds every permission by definition and, James decided, reads everything by definition too, consistent with it being the all-powerful role. That makes it a **bootstrap role**: a mature deployment whose own groups cover every right it uses may have no owner at all, and `owner` is then restored only from the command line. In full: (1) `"*"` in `includes` means every group but `owner` and the tenant's suppression group, which a tenant may add by name. (2) Inclusion counts only when a `read` restriction is evaluated, never for other ACLs, the lock-out or permissions, so an including group reads what the included groups read and changes nothing more (narrowing A35). (3) `owner` ships with `includes = ["*"]`: its members read every confidential target but not what the suppression group alone may, and set, change or lift a confidential restriction only for a group they have joined. (4) A new default group, `auditor`, holds no permissions, includes `"*"`, and is empty until someone is added. (5) `owner` may lose its last member when every permission the tenant's groups use, `userrights` included, is held by another group with a current member, and on the primary tenant `ts-keys` and `ts-primary` are too or are left to the CLI; with no member, `owner` is restored only by `triplespace-cli`, an instance act. This reverses A11's "`owner` stays a group with at least one member"; `instance.owner_of_record` is unaffected.

Replaced text: 09 §3.1, §3.2, §3.4, §3.6.

### A38. `read-all`; the instance rights may be held by no group; joins notify only where a group says so

- **Date:** 2026-10-23
- **Source:** Direct: James, design discussion of 2026-10-23
- **Change:** amends §3
- **Summary:** (1) The group A37 named `auditor` is `read-all`, a more literal name. (2) The guard on retiring `owner` counts only rights some group but `owner` holds, as James confirmed. `ts-keys` and `ts-primary` may be granted to a group, likely a very exclusive one, or to none, and then are exercised from the command line alone, which is also how new owners are appointed and how the rights are granted again; a mature deployment may prefer that. (3) A join notifies only where the joined group's record sets `notify_joins = true`, as a channel announces who joined it; it is off unless set, every shipped group leaves it off, `read-all` among them, and inclusion passes no notification on. The public `rights/rights` log event is what makes a membership accountable.

Replaced text (09 §3.1, as it stood):

> `autopatrolled`, `federated` and `auditor`. `auditor` holds no permissions and `includes` every group but `owner` and the suppression group (§3.2), so its members read every confidential target and may do nothing more with it; it is empty until someone is added to it, as any group is ([0016](0016-permissions-and-access-control.md) A37).

Replaced text: 09 §3.2, §3.3.

Replaced text (09 §3.6, as it stood):

> and on the primary tenant the instance rights `ts-keys` and `ts-primary` are too, or are left to the CLI. With no member, `owner` is restored only from the command line (`triplespace-cli`), which is an instance act and recorded as one (08) ([0016](0016-permissions-and-access-control.md) A37).

### A39. The Interface namespace

- **Date:** 2026-10-28
- **Source:** 0095 §4
- **Change:** extends §2
- **Summary:** MediaWiki's `editinterface` joins the permission catalogue, held by `sysop`, for pages of the Interface namespace (0095 §4).

### A40. The permission catalogue is a registry file

- **Date:** 2026-10-30
- **Source:** 0098 §5
- **Change:** consolidates §2
- **Summary:** The table of 09 §2.2 moved into `docs/registry/permissions.toml` (what each permission allows, its sources, and the *(new)* mark); its *Granted by default to* column is now derived from `groups.toml`, which the chapter already named as authoritative, so the two cannot disagree. The move surfaced one difference: `ts-runjob` is granted to `bot` and `sysop` in `groups.toml` where the chapter said `bot`; the registry stands. Eight permissions no group grants (`ts-keys`, `ts-primary`, the takedown and expunge rights, `ts-viewoperator`, `abusefilter-bypass`, `upload_by_url`) are marked `ungranted` with the holder the chapter named (owner only, the farm's global groups, or none). `architecture/catalogues.py` generates the table and checks both directions. No decision changed. The last commit in which the chapter carried the table is `0e67cce`.

Replaced text: 09 §2.2, the lead.

### A41. Group records over REST, and `sysop` runs jobs

- **Date:** 2026-10-30
- **Source:** Direct: James, review of 2026-10-30, confirming the implementation calls of 2026-10-23 and 24 that the catalogue cross-checks surfaced
- **Change:** extends §2, §7
- **Summary:** Two things the code has done since the moderation tiers, now decided. §7: a tenant's group records are read, defined and retired over REST at `GET`, `PUT` and `DELETE /group/{name}` (the permissions, inclusion, delegation and scope of 09 §3.2; `ts-config`, plus `userrights` for inclusion, delegation or scope), the route the site's `Special:UserRights` and the CLI's `group` commands use; it is in the OpenAPI contract and in `registry/routes.toml`. §2: `ts-runjob` is granted to `sysop` as well as `bot`, as `groups.toml` has had it, so that an administrator can run a bulk job without a bot account; the permission catalogue's derived column now says so.

### A42. Delegated administration: the calls made while drafting and building tier 4

- **Date:** 2026-10-30
- **Source:** Direct: Claude, while building the permission model's drafting and tier 4, 2026-10-22 and 23; confirmed by James, 2026-12-03, but for a change of `includes` being announced nowhere public, which A46 overturns
- **Change:** extends §3
- **Summary:** Logged from the working notes on their retirement (0099 §5, 24 §15); each call stands as decided until James confirms or overturns it, and the chapter text that states it is folded on confirmation where it is not already there. The calls:
  - `includes` is one level deep (no chains, no cycles).
  - Changing `includes`, `adds`, `removes`, `adds_self`, `removes_self` or `within` needs `userrights` as well as `ts-config`.
  - The empty-group report lives on `Special:ProtectedPages` for `userrights` holders; 0056 Q4 is marked partly settled (counts for groups that do have members stay open).
  - The add/remove lists may not name `owner` or any group holding `userrights` or `ts-config`.
  - A scoped group may hold only permissions that act on a page, entity or thread; `userrights`, `ts-config`, `block`, `createaccount` and the instance rights are refused in one. The targeted permissions are listed in `groups.toml` as `[permissions] targeted`: the page, revision and moderation rights, `move*`, upload rights, the Wikibase entity rights, `ts-link`, `ts-linkproperty`, `ts-retain`, `ts-convert`, `ts-editpost`; `patrol`/`autopatrol` are in; `import`, `changetags`, `nuke`, `browsearchive` are out.
  - Membership in a scoped group counts everywhere in ACL tests; only its permissions are scoped. A move needs the permission at source and destination, so a scoped admin can't move a page out.
  - `meta=userinfo` reports scoped permissions under a new `ts-scopedrights`, leaving MediaWiki's `rights` tenant-wide only.
  - 09 §6.3 says an actor ACL "sets the hidden status": it is enforced at serve time rather than by writing `view.actor.status = 'hidden'`, so the suppression group still sees the name; a `corrects` entry can align the wording.
  - `action=userrights` refuses the whole request if any group in it is one the caller may not change (`permissiondenied`, naming the group), where MediaWiki silently leaves such groups out.
  - `within` is written as ACL keys without `acl:`: `["namespace:4", "set:12"]`. A scope encloses a page's subpages (through its namespace), a member's subpages, and a thread through its home talk page and that talk page's subject page; a namespace scope does not reach the talk namespace's pages themselves.
  - Delegation is a share of `userrights`: a block that removes `userrights` takes the delegation lists away too.
  - A `userrights` holder may add themselves to any group but `owner` and remove themselves likewise; delegated self-changes need `adds_self`/`removes_self`.
  - Membership requires the group to exist (a registry default, a tenant record, or a group with a member; `badvalue` otherwise), so a new group is defined first (`PUT /group/{name}`) unless the CLI or an existing member introduces it.
  - The last-owner guard reads "every permission a group other than `owner` holds, and `userrights`, must be held by another group with a member", implicit groups counting as populated; the CLI may empty `owner` regardless.
  - `rights/rights` events carry `params: {group, action, expires}` per record, not MediaWiki's `oldgroups`/`newgroups`; the event is on the account, so a hidden user's rights events show the target key.
  - Group records are config records with no log event of their own; changing `includes` is not announced anywhere public.
  - The CLI acts as the operator: every permission, and no lock-out.
  - Every request loads the tenant's groups (one indexed `view.registry` query), anonymous ones included; no cache yet.

### A43. `ts-revertjob` rejects a batch

- **Date:** 2026-11-08
- **Source:** 0104 §5
- **Change:** extends §2
- **Summary:** `ts-revertjob` also rejects a batch or a running job, after which writes naming the batch are refused, and the revert it allows is record by record. Who holds it is unchanged. Chapter text: 09 §2.2 (`permissions.toml`).

### A44. The server reports the permissions it checks

- **Date:** 2026-11-09
- **Source:** 0105 §2
- **Change:** extends §2
- **Summary:** Every check of whether an actor holds a permission reports its name to an observer the process may install; `triplespace-server --probe-permissions FILE` installs one that appends each name once, and CI compares the names with the catalogue and `groups.toml` (`tools/permission_report.py`), as a report until it is made strict. Chapter text: 09 §2.2.

### A45. Page repositories' permissions

- **Date:** 2026-11-16
- **Source:** 0052 §9
- **Change:** extends §2
- **Summary:** The permission catalogue's rows for reading, editing and configuration name what page repositories add: viewing a foreign page, forking one, and the repository settings. This records an extension made when 0052 was written, on 2026-10-01: its heading has said so since then and the chapter text has carried it, but this log had no entry. No text changes with this entry. Chapter text: 09 §2.2.

### A46. A change to a group's `includes` writes a public log event

- **Date:** 2026-12-03
- **Source:** Direct: James, design discussion of 2026-12-03, reviewing A42 before the red-team pass (SCA-484)
- **Change:** amends §3
- **Summary:** Changing a group's `includes` writes a log event that everyone can read, naming the group and the groups added and removed. It overturns A42's call that group records have no log event of their own and that a change of `includes` is announced nowhere public. The reason: `includes` may name the suppression group, so an administrator can grant themselves what it reads, and 0056 A27 accepts that because the self-grant is logged; that holds only if the change that made it possible can be seen too. Not built at this entry, and the event's name is Q8. Chapter text: 09 §3.2.

Replaced text: 09 §3.2.

### A47. The `includes` event is `rights/includes`, and no other field has one

- **Date:** 2026-12-04
- **Source:** Direct: Claude, while building the `includes` log event (A46), 2026-12-04; confirmed by James, 2026-12-04
- **Change:** extends §3
- **Summary:** Builds A46 and settles Q8 with these calls:
  - The event is `rights/includes`: the existing `rights` log type, since the change alters what members of a group may read, and a new action beside `rights/rights`. No new log type is added, so `letype=rights` and the user rights log show it.
  - It is a log event record in the tenant's `log` partition, keyed `group:{name}`, appended in the same unit of work as the group's `config` record. Its parameters are `group`, `added` and `removed`, the lists as the records write them, `"*"` included; its comment is the writer's reason. It has no target, there being no target kind for a group.
  - What counts as a change is the difference between the group's definition in force before the write and after it. So creating a group whose record has `includes` writes an event, and so does retiring a record, where the default it falls back to includes something else or nothing. A write that leaves `includes` as it was writes none.
  - No other change to a group's record writes a log event; the `config` record remains the account of those.
  - The change list words the event as "*group* now includes *names*; *group* no longer includes *names*".

  Chapter text: 09 §3.2; 16 §2.3.

Replaced text: 09 §3.2.

### A48. The `rollback` permission

- **Date:** 2026-12-05
- **Source:** 0117 §3
- **Change:** extends §2
- **Summary:** `rollback` joins the permission set, held by `sysop` by default as in MediaWiki and covered by a `rollback` grant; it acts on a target, so a scoped group may hold it, and a rollback also needs `edit` on its target. Chapter text: 09 §2.2, §6.7.

### A49. Autoblocks

- **Date:** 2026-12-05
- **Source:** Direct: James, confirmed 2026-12-05; Claude's call while building autoblocks
- **Change:** extends §3, §7
- **Summary:** A block may say `autoblock`, and each address the blocked account then sends a write from is blocked with it for `autoblock.expiry`, one day by default, for anonymous callers and for other accounts without the new `ipblock-exempt`, which `sysop` holds. §3 had left autoblocks unspecified. The calls made: the address is kept only as its address key in `private` and is never listed; an autoblock follows writes made after the block and never the address used before it, since no address is kept; a request with a key, a bot password or a token notes nothing; the autoblock removes what the account's block removes and ends with it; the refusal and `meta=userinfo` do not name the blocked account; `list=blocks` names it to holders of `block` only; nothing is logged; the option is off unless asked for, on `Special:Block` too, where MediaWiki's form has it ticked. Not built: global autoblocks, and an account's own block in `blockinfo`; IP blocks set by hand came with A50. Chapter text: 09 §3.3, §3.5; 19 §6.3; 03 §5.

### A50. Blocks on addresses, as built

- **Date:** 2026-12-05
- **Source:** Direct: James, confirmed 2026-12-05; Claude's call while building IP blocks set by hand
- **Change:** extends §3, §7
- **Summary:** `action=block` and `Special:Block` take an address or a CIDR range, and the block is a row in `private` that applies to anonymous requests from it, as §3 had it. The calls made: a range is at most a /16, or a /19 in IPv6, as MediaWiki's limit; the block applies to nobody logged in, so there is no hard block; its address is shown in `list=blocks` to holders of `block` only, where MediaWiki shows it to everyone, and everyone sees who set it, why and until when; it has an ID of its own and is lifted by address or by that ID; the refusal is `blocked` and `meta=userinfo` gives the reason. Not built: farm-wide blocks on addresses (`blocks.global = ip`), `bkip`, and a filter of `list=blocks` by address. Chapter text: 09 §3.5; 19 §6.3; 03 §5.

### A51. A block on an address may hold for accounts too

- **Date:** 2026-12-05
- **Source:** Direct: James, review of A50, 2026-12-05
- **Change:** amends §3
- **Summary:** The blocking administrator has the option to make a block on an address apply to everyone who uses the address, whichever account they use or none. A50 had it apply to nobody logged in, and James confirmed the rest of A50: the address is hidden from those who cannot block, the range limits are MediaWiki's, and nothing is logged. Chapter text: 09 §3.5; 19 §6.3.

Replaced text: 09 §3.5, the paragraph on whom a block on an address applies to.

### A52. Hard blocks, `bkip` and an account's own block info, as built

- **Date:** 2026-12-05
- **Source:** Direct: James, confirmed 2026-12-05; Claude's call while building hard blocks on addresses
- **Change:** extends §3, §7
- **Summary:** The calls made in building A51 and what A50 left unbuilt. The option is MediaWiki's `anononly`, so through the API a block on an address reaches accounts unless `anononly` is given, as in MediaWiki, while `Special:Block` has a box to block logged-in users too, unticked by default. A holder of `ipblock-exempt` is not touched by such a block. `list=blocks&bkip=` and an address among `bkusers` need `block`, since either would tell which address a block is on, and neither matches an autoblock. `meta=userinfo&uiprop=blockinfo` reports the account's own block before one on the address, in MediaWiki's fields. A refusal for an account's own block is still `permissiondenied`. Farm-wide blocks on addresses are 0028 A27. Chapter text: 09 §3.5; 19 §6.3.

### A53. A blocked account's refusal is `blocked`

- **Date:** 2026-12-05
- **Source:** Direct: James, review of A52, 2026-12-05
- **Change:** extends §3, §7
- **Summary:** A request refused because the account's own block removes the permission it needs is refused as `blocked`, as MediaWiki refuses it, because clients such as Pywikibot read that code to tell a block from a missing right. A52 had left it `permissiondenied`; James confirmed the rest of A52. Chapter text: 09 §3.3.

### A54. A new entity needs `createpage` as well as `edit`

- **Date:** 2026-12-08
- **Source:** Direct: James, design discussion of 2026-12-08
- **Change:** amends §2
- **Summary:** Creating an item or a property asks `createpage` and `edit`, and a property `property-create` besides; `edit` alone no longer creates one. This settles 0118 Q7, which the audit of 2026-12-08 raised as W6: `wbeditentity` with `new=` fell back to `edit` where the caller held no `createpage`, so taking `createpage` from a group, or restricting it on the Item namespace, did not stop entity creation. An instance that removed `createpage` meant to stop creation. The default `temp` and `user` groups hold both, so a default instance sees no change. The check comes before the ID is minted, so a refused create takes no ID. Not built. Registry: `permissions.toml`. Chapter text: 09 §2.2.

Replaced text: 09 §2.2.

### A55. Adding a member to a set needs `protect` on the member

- **Date:** 2026-12-08
- **Source:** Direct: James, design discussion of 2026-12-08
- **Change:** extends §3, §4
- **Summary:** Adding a page or an entity to a set needs `protect` on that member's own chain as well as on the set; removing one needs it on the set alone, as before. The audit of 2026-12-08 raised this as W11: adding needed `protect` on the set and only `read` on the member, and a group scoped `within` the set holds its permissions on every member, so a scoped group holding `protect` could add any page it could read and gain its permissions there. Adding a page to a restricted set restricts the page, which is an act of protecting it; a scoped group holds `protect` only inside its scope, so it cannot bring outside pages in. An unscoped holder of `protect` sees no change. Not built. Registry: `permissions.toml`. Chapter text: 09 §3.2, §4.2.

Replaced text: none.

### A56. A new entity is checked on the chain it will be made under

- **Date:** 2026-12-08
- **Source:** Direct: Claude, while building the creation check of A54, 2026-12-08; confirmed by James, 2026-12-09
- **Change:** extends §4
- **Summary:** `createpage` and `edit` for a new item or property are each evaluated on its namespace, the `local` graph and the tenant, and a creator who may not read that chain is refused `permissiondenied` naming `createpage`. A54 said both permissions are asked before the ID is minted and not on what, since the entity has no ACL yet. Before it, the check ran after minting on the new ID's own chain, which is the same three targets with an entity that has no ACL. Asking `edit` there as well as `createpage` keeps an `edit` restriction on the Item namespace stopping creation, as it did. The refusal for an unreadable namespace names `createpage` so that it says nothing a holder of neither permission would not also be told. Chapter text: 09 §4.4.

Replaced text: none.

### A57. A hidden username is seen by the suppression group

- **Date:** 2026-12-30
- **Source:** Direct: Claude, while building the follow-ups of 0126, 2026-12-30; unconfirmed
- **Change:** corrects §5
- **Summary:** The table of 09 §2.4 gave membership in the deletion group as what seeing a hidden username needs. A name is hidden by an `actor` ACL restricted to `suppress` (0023; 09 §6.3), 09 §2.2 has `viewsuppressed` cover it, and the code asks for the group the ACL names, so it is the suppression group that sees it. An administrator who is in the deletion group alone does not. Only the table said otherwise. Chapter text: 09 §2.4.

Replaced text: 09 §2.4, "membership in the deletion group".

### A58. A holder of `ts-viewerasures` reads why something was erased in the `erase` record itself

- **Date:** 2026-12-30
- **Source:** Direct: Claude, while building the hidden basis of an erasure, 2026-12-30; unconfirmed
- **Change:** amends §6
- **Summary:** `GET /record/{partition}/{offset}` gives the `basis` of an `erase` record (0006 A80), its reason class and authority, to a holder of `ts-viewerasures`, and nothing else gives it to anyone. Until now no read did what §6 says: the record gave the two to everyone and the log event gave them to nobody. The calls are Claude's. (1) The basis comes with the state `hidden`, as a part a hiding leaves to its group does (0012 A102), in the JSON form alone and in a private answer. The bytes cannot say that a part is hidden, so `application/cbor` holds it for no one. (2) It is given also where the page, thread or file erased from is gone, deleted or restricted for moderation, since that is what most erasures leave. (3) A confidential target is the exception: outside its group the record is its leaf alone, for a holder too, since its header would name what is answered as absent (0103 A1); an erasure by offset is not hidden so yet (0006 A81). (4) The group a hiding of the `erase` record names does not read the basis without the right, and a holder outside that group reads the basis and not what is hidden. Of a record written before the basis had a part, the basis is the content, so where that is hidden a reader needs the group and the right. (5) Every part in the JSON has its name, `basis` and a page's `text` included, so that a reader who is not given one is told which it is. The other views §6 and the site's design give a holder, the reason class in the `erase/erase` event, in a feed's row and in a page's history, are not built, and the chapters now say so. For James to decide: the `suppress` group holds `ts-erase` and not `ts-viewerasures`, so a member of that group alone cannot read back the reason they wrote. That is as it was, and it now shows. Registry: `log-events.toml`, `permissions.toml`, `routes.toml`. Chapter text: 01 §5.1; 09 §2.2, §6.3, §6.6; 16 §2.3, §3.1; 17 §1.1; 18 §3.2; 19 §3.4.

Replaced text: 09 §6.6; 16 §2.3.

### A59. The bytes beside a basis leave it out where it says where the erased thing stood

- **Date:** 2027-01-01
- **Source:** Direct: Claude, while fixing the findings of the 2027-01-01 review, 2027-01-01; unconfirmed
- **Change:** extends §6 (A58)
- **Summary:** Where the basis of an `erase` record says where the erased thing stood, `GET /record` as JSON gives its holder the reason class and the authority in the part's `value`, and the canonical bytes in `record` have the part's leaf. 0126 A84 (4) has no answer show `stood`, and the `value` was without it, but the bytes beside it held the whole part, and so the page IDs in it. A part is one commitment, so it is left out whole or not at all. The cost is that a holder cannot check those two against the leaf for an erasure that took a thing whole; for any other the bytes hold the basis as before. To leave every basis out of the bytes was considered: it is one rule in place of two, and would take that check away where nothing calls for it. Chapter text: 09 §6.6; 17 §1.1; 18 §3.2 (`routes.toml`).

Replaced text: none.

### A60. A right within a namespace or a set holds over what was erased there

- **Date:** 2027-01-01
- **Source:** Direct: Claude, while fixing the findings of the 2027-01-01 review, 2027-01-01; unconfirmed
- **Change:** extends §3
- **Summary:** A group whose permissions hold only `within` a namespace or a set has them over a page or a thread that was erased whole while it stood there, so that whoever could change its ACL still can, as 0126 A84 (6) has it. Such a page had no namespace for this, and the group was refused. It is asked of the row that says where the thing stood, by the rules for one that stands: a page's namespace, its sets and those of the pages above it, and for a thread those of its home and of what that is about. One call differs from how the same row hides: the talk page of an older erasure, which is held to be in every talk namespace it can have been in (0126 A85), is for this in none, and so is one that stands and whose title such an erasure leaves open (0126 A86). The closed answer hides it from more readers, and would here give a right to more people. Whoever holds `protect` everywhere is not affected. Chapter text: 09 §3.2, §6.6.

Replaced text: none.
