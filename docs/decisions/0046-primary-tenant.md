# 0046. The primary tenant

- **Status:** Proposed
- **Date:** 2026-09-30
- **Updated:** 2026-12-15 (A17)
- **Author:** James Hare / Claude Opus
- **Uses:** [0010](0010-site-ui.md), [0039](0039-files-and-media.md), [0047](0047-special-pages.md)

## Context

[0018](0018-tenants.md) §1 introduced the primary tenant in two sentences: "Its actors attest instance-level records (§3, §4). On a single-tenant instance that is the only tenant; on a farm it is whichever tenant the operators run the farm from." Since then nine ADRs have given it work to do, each in passing:

| Where | What the primary tenant does |
|---|---|
| [0016](0016-permissions-and-access-control.md) §3 | `instance create` makes `local:1` the sole member of `owner`; `ts-keys` is `owner`'s alone |
| [0018](0018-tenants.md) §3, §11 | Its actors attest instance-level records; mirror sync jobs are attested by them |
| [0024](0024-subsidiary-accounts.md) §1 | The instance's sync and ingest jobs run as subsidiaries of its operators |
| [0025](0025-oauth-server.md) §5 | OAuth consumer events are written to its `log` |
| [0030](0030-edit-filters.md) §8 | Global filters were kept in its `log` (moved by 0040 §6) |
| [0039](0039-files-and-media.md) §21 | `ts-takedown`, `ts-expunge` and `ts-viewtakedown` are evaluated on it |
| [0040](0040-instance-prerogatives.md) §2, §4, §9 | Operators act from it; authority records are attested by its actors; instance rights are evaluated on it; the operator's display name defaults to its site name |

And twice an ADR has said what it is *not*: [0028](0028-tenancy-policy.md) §4 (farm-wide actor ACLs are "a property of farm identity, not of the primary tenant") and [0040](0040-instance-prerogatives.md) §1 (the primary tenant is a guest of the instance like any other).

Reading these together turns up five problems:

1. **Instance records in a tenant's partitions.** Mirror sync job records are in "the local log" ([0011](0011-logs.md) §6.3) and OAuth consumer events in the primary tenant's `log` ([0025](0025-oauth-server.md) §5). The instance has had a `log` of its own since [0039](0039-files-and-media.md) §10, and global filters have already moved there ([0040](0040-instance-prerogatives.md) §6).
2. **An instance right left off the list.** Consumer approval is "instance-level" ([0025](0025-oauth-server.md) §2), but `mwoauthmanageconsumer` is not in [0040](0040-instance-prerogatives.md) §9's list of instance rights and is held by `bureaucrat`, so as written a bureaucrat on any tenant approves consumers for the whole farm.
3. **The farm slug is undefined.** [0028](0028-tenancy-policy.md) §2 cites [0018](0018-tenants.md) §1 for it, which does not define it. It cannot equal any tenant slug, the primary's included, because it is the farm issuer's code and tenant slugs are issuer codes ([0018](0018-tenants.md) §4).
4. **IRI collisions.** On a single-tenant instance the farm base is the tenant's base ([0018](0018-tenants.md) §1). `config` and `log` are graphs of both scopes (`graphs.toml`, `scope = "both"`), so `{base}/graph/config`, `{base}/graph/log` and the origin lines `{host}/log/config` and `{host}/log/log` each name two partitions, and a farm account's `{farm base}/user/{id}` collides with a tenant account's `{tenant base}/user/{id}`.
5. **No lifecycle.** Nothing says whether the role can move to another tenant, or what happens when the primary tenant is moved away ([0018](0018-tenants.md) §10) or deleted ([0028](0028-tenancy-policy.md) §5). The `tenant` record's "primary flag" ([0018](0018-tenants.md) §3) admits zero primaries or two.

James's direction, from the design discussion of 2026-09-30: the role is **transferable**; **any tenant may hold it**, including one that exists only for the operators; instance IRIs get **their own path**; and the concept gets an ADR of its own.

## Decision

### 1. The primary tenant is where the instance's operators have their accounts (amends 0018 §1)

*Current text: [08](../architecture/08-tenants-and-instances.md) §1, §7.1.*

### 2. The `primary` record (extends 0015 §3; amends 0018 §3)

*Current text: [08](../architecture/08-tenants-and-instances.md) §2.5, §7.2.*

### 3. Any tenant may be primary

*Current text: [08](../architecture/08-tenants-and-instances.md) §7.3.*

### 4. Instance records live in instance partitions (amends 0011 §6.3 and 0025 §5)

*Current text: [01](../architecture/01-log-and-records.md) §1.4; [08](../architecture/08-tenants-and-instances.md) §7.4.*

### 5. Transferring the role

*Current text: [08](../architecture/08-tenants-and-instances.md) §7.5, §7.6.*

### 6. The farm slug (settles 0028 §2's reference)

*Current text: [08](../architecture/08-tenants-and-instances.md) §1.2.*

### 7. Instance IRIs have their own path (amends 0006 §6, 0018 §2, 0028 §2 and §10, 0040 §2 and §7)

*Current text: [02](../architecture/02-graphs-rdf-and-query.md) §1.3, §2.2.*

### 8. Instance rights (amends 0040 §9; extends 0016 §2; amends 0025 §10)

*Current text: [09](../architecture/09-security-and-moderation.md) §2.2, §2.3.*

### 9. API and UI

*Current text: [18](../architecture/18-api.md) §1.2, §2.2; [19](../architecture/19-site-ui.md) §2.8, §6.11.*

### 10. Crates (amends 0005 §2)

*Current text: [22](../architecture/22-crates-and-stack.md) §2.1.*

## Consequences

- **One sentence answers "what is the primary tenant":** the tenant whose accounts operate the instance. Everything else it was doing either follows from that or has moved to the instance's own partitions.
- **The role can move without moving data.** Because no instance record lives in the primary tenant, a transfer is one record, and the former primary is an ordinary tenant that can then move away or be deleted.
- **Operators can keep their accounts off customers' wikis.** A hosting farm runs from an empty, private operations tenant; Librarybase on its own instance runs from Librarybase.
- **A community wiki that is primary makes its groups farm-wide in instance rights.** That is deliberate and matches Meta, and it is why §3 exists.
- **The identifiers are unambiguous** whatever the farm base is, at the cost of one path segment that tenants may never use.
- **Milestone 1 needs a farm slug** for Librarybase's single-tenant instance, distinct from `librarybase`, before `instance create` runs.

## Open questions

- **Q1. Instance groups separate from the primary tenant's groups.** Whether instance rights should be granted by instance-scope group records rather than by the primary tenant's own groups, so that a community wiki can be primary without its bureaucrats approving consumers. Global groups already do this on farms with farm identity; the question is for farms without it.
- **Q2. Public dumps of the instance `log`.** *Settled by A9.*
- **Q3. Two owners for a transfer.** *Settled by A11.*
- **Q4. Offer expiry default.** *Settled by A11.*

## References

- [0018 — Tenants](0018-tenants.md), [0028 — Tenancy policy](0028-tenancy-policy.md), [0040 — Instance prerogatives](0040-instance-prerogatives.md)
- [Meta-Wiki: OAuth administrators](https://meta.wikimedia.org/wiki/OAuth_administrators) (consumer approval on Wikimedia's primary-like wiki)

## Amendment log

### A1. Crate table

- **Date:** 2026-09-30
- **Source:** 0005 §2
- **Change:** supersedes §10
- **Summary:** 0005 §2 is the one crate table CI checks, and carries every change this section listed (0005 A46).

Replaced text: §10 of this ADR.

### A2. Special pages at a shared farm base

- **Date:** 2026-09-30
- **Source:** 0047 §3
- **Change:** extends §7
- **Summary:** Where the farm base is also a tenant's base, a special page with a tenant and an instance form, such as `Special:Log` or `Special:Jobs`, shows both, with a `scope` filter; the registry's names are unique, so nothing else collides.

### A3. Converted to the 0050 format

- **Date:** 2026-10-01
- **Source:** 0050 §13
- **Change:** consolidates §7, §10
- **Summary:** A1–A2 were folded into the Decision. The open questions were numbered. No decision changed. Before this, A2 was a blockquote, and A1 was recorded only in 0005. The file before conversion is commit `0b26a3a`.

### A4. Jobs run under subsidiaries everywhere

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** extends §8
- **Summary:** Jobs run under subsidiaries: `ts-runjob` defaults to `bot` everywhere, not only for instance jobs; 0016 §2 drops `sysop` from it, and an administrator runs a job by creating or approving a subsidiary they operate (0047 §12's `sysop` job rate row goes). James: "administrators should be able to run jobs under subsidiaries", read as this. The row's verb is `amends`, but §8 already gives `ts-runjob` for instance jobs the `bot` default and nothing in it is contradicted, so for this ADR it is logged as `extends`: §8's row is now the general rule, stated once for instance jobs. (PENDING C14)

### A5. The tenant list

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** extends §9
- **Summary:** The tenant list is the `tenants` array of `GET /tenancy` at the farm base, one entry per tenant with `slug`, `host`, `name` and `status`, and `Special:Tenants` is its page (0018 §11). §9's `/tenancy` and `Special:Tenants` entries carry the farm slug, the primary tenant and the offers on top of that list. (PENDING E33)

### A6. Current text relocated to the architecture chapters

- **Date:** 2026-10-09
- **Source:** 0050 §14
- **Change:** relocates §1–§10

### A7. The farm code

- **Date:** 2026-10-09
- **Source:** 0079 §4, §7
- **Change:** amends §5, §6; extends §9
- **Summary:** The farm slug stays the instance's readable name, chosen at `instance create --farm-slug` and never changed, but it is in no key. The **farm code**, derived from the instance's founding record (its first `key:` record, at offset 0 of the instance `config` partition) as a tenant's issuer code is, is what the operator's actor key `instance:{farm code}`, the farm issuer's code and the farm partition names carry, so that an instance act stays attributed to the instance that made it whatever other instance shares its slug (§6). A primary transfer leaves the operator's key unchanged (§5). `siprop=triplespace` and `GET /tenancy` at the farm base report the farm code beside the farm slug (§9).

Replaced text: §6, in 08 §1.2; §5, in 08 §7.5.

### A8. Accept moves to Special:WikiSettings

- **Date:** 2026-10-17
- **Source:** 0085 §4
- **Change:** amends §9
- **Summary:** `Special:Tenancy` is merged into the settings pages, so an `owner` of a tenant offered the primary role sees **Accept** on `Special:Tenants` and on the Tenancy tab of their own tenant's `Special:WikiSettings`. The chapter text is 19 §2.8 and §6.11.

Replaced text: 19 §6.11.

### A9. The instance `log` stays `internal` as a whole

- **Date:** 2026-11-08
- **Source:** Direct: James, design discussion of 2026-11-08
- **Change:** extends §4
- **Summary:** Settles Q2. Asked whether the instance `log` should be published, its job records and consumer events being public and its takedown and expunge records not, James chose to keep the whole partition `internal`, with no export policy per payload type and no public dump of it; its public records reach readers through the API and the feeds alone, as 01 §1.4 and 09 §6.5 say. To be revisited with federation (0022) if a consumer needs them from a dump. Chapter text: 01 §1.4.

### A10. The instance attests what the provisioner writes

- **Date:** 2026-11-16
- **Source:** 0111 §4, §7, §8, §10
- **Change:** amends §4, §5; extends §8, §9
- **Summary:** Records in instance partitions were attested by an upstream actor, a farm account, or an actor of the primary tenant for everything else. The `tenant:` and `tenant/refuse` records the provisioner writes when it carries out a tenant request are attested by `instance:{farm code}`, with the request, which an actor of the primary tenant attests, as their authority, as offsets 1 and 2 of the instance `config` already were. A new instance right, `ts-createtenant`, held by `owner` alone, files a request; `Special:Tenants` gains the form that files one. Accepting the primary role is now an acceptance request citing the offer, which the provisioner checks before it appends the new `primary` record, attested by the instance with the acceptance as authority. Chapter text: 08 §7.4, §7.5; 09 §2.2; 19 §6.11.

Replaced text: 08 §7.4, §7.5.

### A11. One owner offers the role, for seven days

- **Date:** 2026-11-16
- **Source:** Direct: James, design discussion of 2026-11-16
- **Change:** amends §5
- **Summary:** One member of `owner` on the primary tenant may offer the primary role; it needs no second owner, since the receiving tenant's acceptance is the second party. An offer is open for seven days, no longer a placeholder. Chapter text: 08 §7.5.

Replaced text: 08 §7.5.

### A12. The instance `config` in the order `instance create` writes it

- **Date:** 2026-11-21
- **Source:** Direct: James, 2026-11-21 ("Yes, make those changes"), to Claude's proposal to state the order by role; confirms the "config order" call of 0018 A33
- **Change:** amends §2
- **Summary:** §2 had offsets 1 and 2 of the instance `config` be the primary tenant's `tenant:` record and the first `primary` record, but a `config` partition registers itself with `graph:config` at offset 1 (0015 §3), the instance's own partitions are registered before their first records, and the `farm` record carries the code derived from the founding record; `instance create` has written them in that order since multi-tenant round 1 (0018 A33). The order is stated by role: offset 0 the founding record; then `graph:config`; the `farm` record; the `graph:` records of the instance's own partitions; the settings and tenancy records; then the primary tenant's `tenant:` record and the first `primary` record. Every record after offset 0 that `instance create` writes is attested by `instance:{farm code}` with the founding record as authority, since no account of the primary tenant exists yet, so a single-tenant instance still needs no authority record and no `ts-prerogative` path before its first entity. The verifier checks offset 0 alone (0006 A37). Chapter text: 08 §7.2; 01 §2.4.

Replaced text: 08 §7.2 ("offset 0 is the founding record (§2.2), and offsets 1 and 2, the `tenant:` and `primary` records, are attested by `instance:{farm code}` with the founding record as authority"); 01 §2.4 ("Offsets 1 and 2 of the instance `config`, the primary tenant's `tenant:` record and the first `primary` record, are attested by `instance:{farm code}` with the founding record as authority ([08] §7.2).").

### A13. A load's records are attested by the job's actor

- **Date:** 2026-12-13
- **Source:** Direct: James, design discussion of 2026-12-13
- **Change:** amends §4
- **Summary:** A record a load or a follower writes into an instance partition is attested by the upstream actor where the source names one, and otherwise by the job's actor; since no load names upstream's editors yet, that is every such record today. A mirror sync or follow run from the shell, or queued with no account named, is the instance's job and is attested by the operator, `instance:{farm code}`; one queued under, or run naming, an account of the primary tenant is attested by that account. An entity source's load or follower writes into the tenant's partition and runs as an account of that tenant, named with `--subsidiary` and refused without one. Asked whether to fix the code, which attested every load as the operator, or the docs, James chose the code; asked who attests a record that names no upstream actor, he chose the job's actor over a provider actor, whose key form is undefined and which numeric issuers lack (0007 A30); asked what a shell run attests as, the operator for mirrors and an account for sources; and the check at append that refuses a disallowed attestor goes into a change of its own. §1.4 also takes in the instance as attestor of what `instance create` and the provisioner write (A10, A12), which it had not listed. Chapter text: 01 §1.4.

Replaced text: 01 §1.4.

### A14. How a load names its account

- **Date:** 2026-12-13
- **Source:** Direct: Claude, while building the job's actor for loads, 2026-12-13; unconfirmed
- **Change:** extends §4
- **Summary:** The account is named with `--subsidiary`, the flag `adopt` already takes for the same purpose, rather than a new `--as`, on `sync`, `follow` and their `job start` forms. A tenant run's account must be an active account of that tenant and an instance run's an active account of the primary tenant, or the operator; another key, an inactive account, or the operator on a tenant run is refused before anything is written. A queued load or follower runs as the actor its queue row records, which `job start` sets from `--subsidiary`, and for a tenant job without one from the tenant's owner, as it already does for an adoption: so a queued source load runs as the owner where a shell run must name an account. Chapter text: 01 §1.4.

### A15. Who else attests in instance partitions, and the check at append

- **Date:** 2026-12-13
- **Source:** Direct: James, design discussion of 2026-12-13
- **Change:** extends §4
- **Summary:** Four more attestors are allowed in instance partitions, besides those §4 names. A tenant's actor attests the `scatter:v0/keyed-surrogate` mappings its edits commit to the instance `log`, its own login and binding records in `logins`, and, as an owner of a tenant offered the primary role, the acceptance it files in the instance `log`; the instance with no authority record attests what an operator does from the command line there, the `instance/act` authority records of 0040 A10 among them. A login the operator creates from the shell is an instance act, attested by the instance with an authority record. An invited account attests the login and binding its acceptance writes, and a new tenant's owner the login and binding `tenant create --owner-password` or the provisioner writes for it, where the operator attested all of these before. These rules, with 0040 §1's for a tenant's partitions, are to be checked at append in `scatter-log-postgres`'s append family, the policy passed in as data; the check is a separate change. Chapter text: 01 §1.4.

Replaced text: 01 §1.4.

### A16. How the append checks its attestor

- **Date:** 2026-12-14
- **Source:** Direct: Claude, while building the attestor check at append, 2026-12-14; unconfirmed
- **Change:** extends §4
- **Summary:** The check A15 calls for is built, and refuses: there is no mode that only warns. A tenant's issuer is derived from the leaf of its founding record (0079 §1), so its first records are judged before its registry entry is projected; the farm and the primary tenant come from `view.registry`, and the policy keeps what it read and reads it again before refusing. An instance attestation's authority and signature are checked for presence; the signature is verified where the write path makes it, not again at append. Farm accounts may attest in any instance partition, and any actor may attest in an upstream partition beside the job that wrote the record, whether or not the source names it. Restores (`append_slots`) are not judged, and a `PgLog` given no policy checks nothing, for `scatter-log-postgres`'s own tests. Chapter text: 01 §1.4.

Replaced text: 01 §1.4.

### A17. An actor-less attestation only where upstream authors are; an identity bound only to one's own login; OAuth events not built

- **Date:** 2026-12-15
- **Source:** Direct: James, design discussion of 2026-12-15
- **Change:** extends A15, A16
- **Summary:** The append admits an attestation that names no actor but names a job, an upstream author the source hid, only in a tenant's partitions and the instance partitions an upstream source's records go to (`mirror/*`, `files/*`, and another's `actors/*` and `log/*`), never in the instance's own; before, it admitted one in any partition. An external binding in `logins` is admitted, from any actor but the operator, only to a login that holds the attestor's own account or holds none yet: "its own login and binding" was not checked, so a fault in a write path could have bound an identity to another person's login, which may hold accounts on several tenants. The login that holds none yet is one being made in the same unit of work, which is how account creation, an approver's approval of a requested account, and reclaim bind before the account binding is written; the accounts are read in the appending transaction, a `local:` key is matched on any tenant, and login records themselves stay unchecked, since they grant nothing alone. The check is a policy in `triplespace-api-ingest` over the attestor rules, since `triplespace-projections` reads no `private` table. 01 §1.4 also says that OAuth consumer events, which it described as written to the instance `log`, are not written yet, and a test now holds that a mirror sync's job records go to the instance `log`. An architecture review found all four. Chapter text: 01 §1.4.

Replaced text: 01 §1.4 (OAuth consumer events "are appended to the instance `log`").
