# 0111. Creating a tenant by request

- **Status:** Accepted with proposed amendment (A7)
- **Date:** 2026-11-16
- **Updated:** 2027-01-02 (A11)
- **Author:** James Hare / Claude Opus
- **Uses:** [0015](0015-record-format-and-partition-registry.md), [0079](0079-derived-issuer-codes.md), [0089](0089-the-auth-host-and-instance-logins.md)

## Context

A tenant after the first is created by `triplespace tenant create`, or `tenant setup`, at a
terminal on the server. The command does everything in one step, as the database owner and
with the instance key: it creates the tenant's partitions, each with a record table of its own;
it writes the tenant's founding record, signed by the instance key under the founding
attestation; it derives the issuer code; it appends the `tenant:` record to the instance
`config`, attested by the operator who acted, an `owner` of the primary tenant, as the authority
record of the creation ([0040](0040-instance-prerogatives.md) §4;
[0046](0046-primary-tenant.md) §4); and it writes the provisions.

James asked for a way to create tenants from the site: a special page on the primary tenant,
usable only by highly trusted users, that does what the setup wizard does, the domain being
configured beforehand. Two facts stood in the way of the page doing the work itself. The
server's database login, `ts_server`, may insert rows but not create tables, and a partition's
record table is created with the partition (03 §1.2). And only the CLI signs with the instance
key: the server holds the key only to derive session secrets. Giving the public server either
power would widen what a stolen session, or a compromised server process, could do.

[0040](0040-instance-prerogatives.md) §4 already separates deciding from doing for every other
written instance act: an operator attests an authority record that says what the instance
decided, and the instance carries out acts that cite it. Tenant deletion, reclamation and the
propagation of an expunge already work that way, through job records in the instance `log`.
Tenant creation was the exception, its authority record written partway through the work.

A tenant's owner account needs a way to sign in. The CLI asks for a password, but a form that
takes a password for someone else is poor practice. Logins are instance-wide
([0089](0089-the-auth-host-and-instance-logins.md) §2), and one login may be bound to accounts on
several tenants ([0089](0089-the-auth-host-and-instance-logins.md) §4), so a new owner account can
be bound to a login that already exists.

### Direction

James's direction, from the design discussion of 2026-11-16:

- **"What if we uncoupled the intent of creation from the actual creation? The owner (or
  adequately entitled user in the future) would create a record declaring the tenant created,
  which would be carried out by an on-server process once it verifies the record is
  legitimate?"**
- On the process: a separate long-running process with the owner database login and the key,
  `triplespace provision`, woken by `LISTEN`/`NOTIFY` as the mail delivery worker is: "Agreed".
- On approval: "carry out immediately".
- On the owner: naming an existing login and binding the new owner account to it, which avoids
  passwords in forms: "Ideal if we could do that".
- On whether the CLI goes through the same path: "Yes".
- On the draft's open questions: a delay or a second approval "can be offered later but is not a priority for now"; an invitation link for an owner with no login, "Yes"; a narrower database role for the provisioner, "Yes"; filing and carrying out freezing, deletion, moves and the acceptance of the primary role the same way, "Yes".

## Decision

### 1. A later tenant is created by request (amends 0018 §1)

*Current text: [08](../architecture/08-tenants-and-instances.md) §1.1, §1.4.*

### 2. The tenant request

*Current text: [08](../architecture/08-tenants-and-instances.md) §1.4.*

### 3. The provisioner (extends 0013 §4)

*Current text: [03](../architecture/03-storage-caches-and-search.md) §1.2; [08](../architecture/08-tenants-and-instances.md) §1.4.*

### 4. Carrying out a request (amends 0040 §4; amends 0046 §4)

*Current text: [08](../architecture/08-tenants-and-instances.md) §1.4, §7.4, §8.4.*

### 5. The owner's login (uses 0089 §4)

*Current text: [08](../architecture/08-tenants-and-instances.md) §1.4.*

### 6. The CLI files requests too (amends 0018 §1)

*Current text: [08](../architecture/08-tenants-and-instances.md) §1.1.*

### 7. API and UI (extends 0018 §11; extends 0046 §9)

*Current text: [18](../architecture/18-api.md) §3.2; [19](../architecture/19-site-ui.md) §6.11.*

### 8. Permissions (extends 0046 §8)

*Current text: [09](../architecture/09-security-and-moderation.md) §2.2.*

### 9. Crates (extends 0005 §2)

*Current text: [22](../architecture/22-crates-and-stack.md) §2.1.*

### 10. Other tenant acts are filed the same way (amends 0018 §10; amends 0028 §5; amends 0046 §5)

*Current text: [08](../architecture/08-tenants-and-instances.md) §1.4, §6.3, §6.6, §7.5.*

## Alternatives considered

- **The server creates the tenant itself.** A `SECURITY DEFINER` function owned by the database
  owner would let `ts_server` create a partition's record table, and the server would sign the
  founding record with the key it already holds. It gives the one-step page James first asked
  for, but makes the public server a holder of both powers, so that a stolen `owner` session
  creates tenants at once, with nothing between the intent and the act.
- **A queued request applied by hand.** The page files a request and an operator applies it
  later with the CLI. It keeps both powers off the server, but is no longer the wizard: someone
  has to be at a terminal for every tenant.

## Consequences

- **The public server needs no new powers.** Filing a request is an ordinary write. Only the
  provisioner holds the instance key for this purpose, and its database role, `ts_provision`, can
  create a partition's record table only through one function, not as the database owner.
- **A stolen `owner` session can file a request, but not hide one.** The request is in the
  instance `log`, attested by the actor whose session filed it, and the tenant it creates cites
  it. Because requests are carried out at once, it cannot be withdrawn in time (Q1).
- **No password for someone else crosses a form.** The owner of a new tenant is bound to a login
  named in the request, or invited to sign in with one.
- **Tenant creation from the site needs the provisioner running.** Without it, a request stays
  pending, and `Special:Tenants` shows it so.
- **Every later tenant has the same history.** Whether it came from the CLI, the site or the API,
  its `tenant:` record cites a `tenant/request` attested by the operator who asked.
- **Deployment gains a process.** The guide to hosting several wikis will need to describe it
  once it is built.

## Open questions

- **Q1. A delay or a second approval.** Requests are carried out at once. Whether an instance may
  choose instead to wait out a delay, during which a request can be withdrawn, or to require a
  second `owner`'s approval, as [0040](0040-instance-prerogatives.md) Q1 asks of expunge. It may be
  offered later; it is not a priority (James, 2026-11-16).
- **Q2. Registering a wiki again.** A wiki whose `tenant:` record the log has lost keeps its
  partitions and is served by nobody (A11), and only a backup that still has the record gives it
  back, without what was written since that backup. Whether a command, such as
  `triplespace tenant register`, may write the record anew. All it says can be found: the issuer
  code from the wiki's founding record, the base from the graph IRIs of its partitions, which are
  fixed as they are made, the request from the instance `log`, and the use of the host from the
  origins of its partitions. The offset and the leaf of the lost record are named by the records
  of the wiki's own `config` that cite it as their authority, so the new one could state which it
  stands in for. What nothing says is the wiki's last state: an operator would have to say whether
  it was frozen or deleted. The same command could put right a slug whose newest record is an
  erased wiki's.

## References

- [PostgreSQL: `LISTEN`](https://www.postgresql.org/docs/current/sql-listen.html) and
  [`NOTIFY`](https://www.postgresql.org/docs/current/sql-notify.html)

## Amendment log

### A1. Calls made building the provisioner

- **Date:** 2026-11-16
- **Source:** Direct: Claude, while building the tenant request and the provisioner (SCA-423), 2026-11-16; unconfirmed
- **Change:** amends §2, §3, §4; extends §8
- **Summary:** The calls made building §2–§6:
  - **The request** is a `scatter:v0/logevent` of type `tenant`, action `request`, keyed `tenant:{slug}`. Its `params`, which the activity projection copies into the instance `log`'s public events, hold only the slug and the base; the wiki's name, the owner's name, the owner login source, and for the CLI's `--adopt` the source wiki and the owner's ID, are under `request`, which no projection reads, so the owner login source is never served.
  - **A refusal** is a `tenant/refuse` log event under the same key, its target the request (`{kind: record, partition, offset}`), its `params.reason` one of `ts-not-entitled`, `ts-tenant-invalid` (a slug, base or name failing the checks `tenant create` made, the comment saying which), `ts-auth-base-required` and `ts-owner-no-login`. `tenant/request` and `tenant/refuse` are registered in `log-events.toml`.
  - **The carried-out mark** is the `tenant:` record's `request`, the request's offset in the instance `log`.
  - **The operator's right is checked when the request is carried out**, against the rights held then, not reconstructed at the request's offset as §4 had it: a request is carried out as soon as it is seen, so the two agree, and where a provisioner was down they differ only in refusing a request whose filer has since lost the right.
  - **A second function.** A tenant also has sequences of its own in `log` (its revision, log, page, user and entity IDs), and creating one needs `CREATE` on `log`, which `ts_server` lacks; §3 named one function. `log.create_sequence(tenant, kind)`, `SECURITY DEFINER` and owned by the database owner like `log.create_record_table`, creates one, for a tenant that already has partitions and under the grammar `sequences.rs` checks.
  - **`ts_provision` is a member of `ts_server`,** so that `ts_server`'s grants and its row-level policy on `log.record` apply to it unchanged.
  - **The provisioner projects the new tenant on the accounts service's login,** not `ts_provision`'s: the projection pipeline ends in addressing, which writes `private.inbox`.
  - **`ts-createtenant` is also in `groups.toml`'s list of Triplespace permissions,** which 0111 §8 omitted: an `owner` holds `*`, and `*` is that list.
  - **The CLI** names the owner login source with `tenant create --owner-login-of {actor key}`; `triplespace provision` takes `--database`, `--accounts-database`, `--key-file`, `--auth-base` and `--once`, from the same environment variables as the server.

  Chapter text: 08 §1.4; 03 §1.2.

Replaced text: 08 §1.4, 03 §1.2.

### A2. Calls made building the requests' API, page and invitation

- **Date:** 2026-11-16
- **Source:** Direct: Claude, while building the tenant requests' API, `Special:Tenants` and the owner's invitation (SCA-423), 2026-11-16; unconfirmed
- **Change:** amends §5; extends §7
- **Summary:** The calls made building §5 and §7:
  - **An invitation is redeemed only by creating a login.** §5 had its holder "sign in with a login they have or create one". Signing in on a tenant with a login that has no account there needs the auth host's pages, which are not built; and a second route that checks an existing login's password would have to carry `clientlogin`'s challenge and throttling with it. The invitation exists for an owner with no login on the instance (§5's Q2), and an owner who has one is named as the request's owner login source instead, so the invitation page asks for a password, twice, creates a login for the owner account with it, binds the account, and signs the person in. An invitation is refused for a request that named a login (`ts-invitation-bound`) and for an owner who already has one.
  - **The code** is 32 random bytes in URL-safe base64, shown once in the answer to `POST /tenancy/requests/{id}/invitation`, with the address to send; `private.tenant_invitation` keeps its SHA-256, the tenant, the owner account, who asked, when it expires (seven days) and when it was used, one row per account, so asking again replaces it.
  - **Two routes on the tenant**, `GET /auth/invitation?code=` (what the invitation is for: the wiki's name and the owner's name) and `POST /auth/invitation` (`{code, password}`), which §7 did not list; `Special:CreateAccount?invite=` serves the invitation before the page's registration gate, so a wiki closed to registration still takes its owner's.
  - **The form names the owner login source with a checkbox,** **The owner signs in with my login**, which sends the viewer's own account; another account is named through the API's `owner_login_source`.
  - **`POST /tenancy/requests` checks only the shape** and answers `202` with the request `pending`; whether the slug is free or the host a wiki's own is the provisioner's to refuse, with the reason, so a request is never refused in two places. Reading the requests needs `ts-createtenant` too, since they hold the owner and the owner login source, and nothing is cached.
  - **`Special:Tenants` was registered as served but had no page;** it is the page of §7 now, at the farm base only, and listed on `Special:SpecialPages` there.

  Chapter text: 08 §1.4; 03 §4.16; 18 §3.2 (`routes.toml`).

Replaced text: 08 §1.4.

### A3. Calls made building freezing, deleting and the primary role's acceptance

- **Date:** 2026-11-16
- **Source:** Direct: Claude, while building freezing, deleting and accepting the primary role by request (SCA-423), 2026-11-16; unconfirmed
- **Change:** amends §10
- **Summary:** The calls made building §10:
  - **The acts are one request with an `act`:** `freeze`, `unfreeze`, `delete`, `undelete` (cancelling a deletion within its grace period) and `accept-primary`, beside `create`, which a request without one means. Each is filed by a holder of `ts-createtenant` except the acceptance, and each is done when the `tenant:` record, or for the acceptance the `primary` record, names it; a refusal gains `ts-tenant-state` (the tenant's status does not allow the act), `ts-primary-tenant` and `ts-no-offer`. No new right was made: the operator who may create a wiki may freeze or delete one.
  - **The status is a field of the `tenant:` record,** `active`, `frozen`, `deleted` with `erase_after`, or `erased`, which the provisioner appends with the request as authority; the list of tenants leaves out an erased one.
  - **Two more functions owned by the database owner,** `log.set_frozen(partition, frozen)` and `log.drop_tenant_storage(tenant)`, which `ts_provision` may execute, since adding a trigger to a record table and dropping one need its owner.
  - **The freeze writes no final checkpoint;** the export that begins a move writes it, since a tenant frozen and never moved needs none.
  - **A write to a frozen tenant answers `readonly`,** MediaWiki's code for a wiki in read-only mode, `503` on REST, and `meta=siteinfo` reports `readonly`.
  - **Erasure writes no `erase` records** over the partitions it then drops, since dropping them takes those records too; the `tenant/erase` record in the instance `log` is its authority and what remains. It deletes the tenant's rows in `view`, `ops` and `private` first. The provisioner looks for tenants past their grace on each pass.
  - **The offer and its withdrawal are `primary/offer` and `primary/withdraw` log events** in the instance `log`, keyed `primary`, written by the server for a holder of `ts-primary` (`POST /tenancy/primary/offer` and `…/withdraw`); an offer is open until it expires, is withdrawn or is accepted.
  - **The acceptance is on `Special:Tenants` at the offered tenant's base,** which there shows only the open offers to that tenant, and `GET` and `POST /tenancy/acceptance`; the Tenancy tab of `Special:WikiSettings` does not offer it yet.
  - **Not built yet:** the `primary/transfer` event projected from the new `primary` record, and `primary accept` at the CLI, which creates the new primary's subsidiaries.

  Chapter text: 08 §6.3, §6.6, §7.5, §8.6; 03 §1.2; 19 §6.11; 18 §3.2 (`routes.toml`); 16 §2.3 (`log-events.toml`).

Replaced text: 08 §6.3, §6.6, §8.6.

### A4. A frozen tenant takes the instance's `key:` records

- **Date:** 2026-12-27
- **Source:** Direct: James, design discussion of 2026-12-27
- **Change:** amends §10
- **Summary:** The database lets a `key:` record into the `config` partition of a frozen or deleted tenant, and refuses every other record as before. A rotation gives every tenant its copy in one transaction (0018 A43), so one frozen tenant, or one waiting out the grace period of its deletion, kept the whole instance on its key, a leaked one included. Passing such tenants over was the alternative: their chains would stop at a key the instance has left, and the next rotation would break them for good (0006 A70). The check is in `log.refuse_frozen()`, by payload type, key and partition name, so that a record named `key:…` anywhere else is refused. Chapter text: 01 §4.3; 08 §6.3.

Replaced text: 08 §6.3.

### A5. Erasing a tenant does not hold up the others

- **Date:** 2026-12-31
- **Source:** Direct: Claude, while building the fix of the write freeze that the 2026-12-31 review of chapter 01 found, 2026-12-31; unconfirmed
- **Change:** amends §10 (A3)
- **Summary:** The provisioner waits at most two seconds for a lock that shuts readers out of the log, and drops an erased tenant's tables last. Dropping a record table takes the whole log from every reader and writer, and Postgres waits for that until no transaction has the log open. The provisioner erases a tenant by itself when its grace period ends, so with a backup running at that moment every edit of every wiki waited until the backup was done. There is no way to detach a partition beside its readers here, since `DETACH … CONCURRENTLY` runs in no transaction and no function, and the tenant's record says `erased` in the unit of work that erases it. So the wait is bounded, the unit is undone when it gives up, and the request or the erasure is due still at the next look, within a minute; the provisioner says what it waits for. On an instance that always has a transaction open on the log for more than two seconds the erasure would never come: the message is then repeated each minute. Before the erasure's work begins, the tenant's tables are frozen again, which a backup that has them open stops, so that the work is seldom done only to be undone. The rows of a tenant's trees take about a second a million to delete, and were deleted after the tables, with the log shut: the tables now give up their names, which is what lets those rows go (0013 A126), and are dropped at the end. Unfreezing and deleting a frozen tenant drop a trigger, which shuts out those who read the tenant's own tables, and are bounded the same way. The first freeze of a tenant is not: it waits for that tenant's own writers and stops no reader, and a bound would let a long import put it off for ever. The function that makes a later tenant's tables now also gives `ts_server` its `MAINTAIN` on the accounts partition's, as 03 §1.2 says: until the next `migrate`, the erasure worker could not vacuum that table. Chapter text: 03 §2.4; 08 §6.6.

Replaced text: 03 §2.4, that the record tables are dropped first.

### A6. An address is used once, unless a new use of it is declared

- **Date:** 2027-01-01
- **Source:** Direct: James, design discussion of 2027-01-01
- **Change:** amends §2, §4; extends §6, §7, §10
- **Summary:** The slug and the host of an erased tenant stay used, and a request for a tenant that names either is refused with `ts-address-used`, unless the request declares a new use of it. An erasure freed both before. A new wiki on the host of an erased one then had the same origins for its logs, signed by the same key, so that two checkpoints of one size with different roots stood under one name, which a witness reads as a log that forked. "By default, no reuse. However, the instance operator should have an option to add a record that delineates between the first usage of an address and a new usage." The record is the request itself, and no new kind: its `new_use` names the `tenant/erase` records that ended the last use of the slug and of the host, exactly, so that a statement written for one erasure does not cover a later one. The program that files the request finds their offsets, and whoever may file it may declare. What was used is read from the history of the `tenant:` records, since the registry's row of a slug is overwritten when it is taken again. A new use is a full reset: entities, pages, revisions and accounts are numbered from 1 again. Its logs are named by the use (0006 A84). A new use of a slug waits until the erased tenant's files are gone, and the request is pending meanwhile. Chapter text: 08 §1.1, §1.2, §1.4, §6.6.

Replaced text: 08 §1.4, the list of checks.

### A7. Calls made building the rule that an address is used once

- **Date:** 2027-01-01
- **Source:** Direct: Claude, while building the rule that an address is used once, 2027-01-01; confirmed by James, 2027-01-01: that a declaration where nothing was used is refused, and that `tenant create` does not wait for the erased tenant's files; the rest unconfirmed
- **Change:** extends §3, §4, §5, §6, §7, §10
- **Summary:** The calls made building A6:
  - **A declaration where nothing was used is refused,** with `ts-tenant-invalid`. Whoever declares a new use believes another wiki had the address, so the address is more likely mistyped than the statement idle, and a slug and a host cannot be changed afterwards.
  - **Only the host is numbered.** `use` counts the tenants that have had the host, whatever their slugs; a slug taken again on a host never used before is a first use, with plain origins. Uses from before the rule count, so the next one on a host that two tenants had already, under the same names, is the third, and a partition the second gets from now on is named by `use/2`.
  - **Two hosts are told apart only if their origins differ too.** An origin keeps a port that is its scheme's own, so `https://a.example:443` and `http://a.example:443` were two hosts with one origin. Hosts are compared both ways, between live tenants as well, and a use is numbered above every one either way finds. No origin changes.
  - **A request is carried out once, by whoever gets there first.** `tenant create` files and carries out under the provisioner's lock, for which each now waits, and whether the request is done is asked again in the unit of work that creates the tenant or refuses. A provisioner woken by the filing could take the tenant the command had just made for an earlier use, and refuse the request for good. Behind a long erasure the command waits.
  - **What is fixed for good is read from the log,** and not from a registry that may be behind it: the names of a partition made later, a tenant's next `tenant:` record, the state an act is checked against, and whether a deleted tenant is to be erased. No actor key is made with the issuer code of a registry row that says erased.
  - **`tenant create` does not wait.** Where the erased tenant's files are still there it ends with an error that names the request, which stays pending for the provisioner. A password given with it is not kept, and the message says so.
  - **`tenant setup` asks,** once the slug and the host are given, whether a new use is declared, and its default is no.
  - **What was written late goes.** A request being answered as a tenant is erased may write rows under its slug after they were deleted, so they are deleted again as the new tenant is made. The new tenant's visibility epoch begins at the clock, every server drops what its memory holds of the slug, and the earlier tenants' tags are purged from the proxy.
  - **An earlier tenant's dumps are withdrawn,** since they are kept by the slug: a dump that saw none of the tenant's own partitions, or that does not say what it saw and is older than the tenant. They are deleted when the new tenant's first dump is written.
  - **An invitation is to own the wiki that its request made.** Once that wiki is erased the request gives none (`ts-invitation-not-created`); it gave one to own whichever wiki had the slug next.
  - **An offer of the primary role lapses** when the tenant it was made to is erased, or the next tenant with the slug could accept it.

  Chapter text: 08 §1.1, §1.4, §6.6, §7.5; 03 §12.2; 09 §9.7.

Replaced text: none.

### A8. The accounts' private rows go with their tenant

- **Date:** 2027-01-01
- **Source:** Direct: Claude, while building the erasure of accounts' private rows, 2027-01-01; unconfirmed
- **Change:** extends §10 (A3, A7)
- **Summary:** Erasing a tenant deletes what its accounts have in `private`, by the issuer code in the account's key, and deletes it again for what is written while the tenant is erased. The erasure found its rows by a table's `tenant` or `partition` column, and API keys, watchlists, preferences and the inbox have neither, so they stayed, though they gave no access. What was decided:

  - **Every table of `private` says how the erasure reaches it**, in `private-tables.toml`, and the check of 03 §9.9 holds that to the table's columns. An entry that does not say does not parse, so a later table cannot be forgotten.
  - **A login stays**, with its password, addresses and sign-in methods, also one that was used on the erased tenant alone. It is the instance's, no record says that it was made for a tenant, and its holder may delete it. The hashes of released names stay too: nothing tells whose they are.
  - **Before the erasure, and after it.** The server answers for the tenant until the registry says that it is erased, and a request that began before then has no time it must end by. So the rows are deleted before the erasing unit of work, again three seconds after the registry says it, and at each of the provisioner's looks for an hour. The alternative, to refuse such a write where it is made, would have every write to `private` ask whether its tenant still lives.
  - **What is left all the same is found from the log's erased tenants**, at each start of the provisioner, each `triplespace migrate` and each restore, and not by a migration: only the records of the log name every tenant that was erased, since the registry forgets one whose slug is used again, and SQL does not read a record; and the accounts' database has a URL of its own. It costs one read of the instance's `tenant:` records, and one scan of each table where there is an erased tenant, which is why not every look does it for ever. Where it fails, `triplespace migrate` says so in a note and does not fail, since an update script rolls back a migration that fails.
  - **The slug alone decides only while nobody has it**, which the partitions in `log.partition` tell, also during a rebuild. A row that says no account, written by a request to the erased tenant once a new one has the slug, is taken for the new one's.
  - **Without the accounts service's login an erasure waits**, and so does a request that needs `private`: for a slug used before, or with an owner login source. The provisioner says so at each look and carries out the rest, which it projects without addressing; the server addresses behind every write.
  - **A later tenant with a slug has released names of its own.** Their hashes are made with its issuer code in place of the slug; those of a slug's first tenant are as they were. A name that a second tenant released before this was built is free again.

  There is no command yet that moves a tenant to another instance (08 §6.3). When there is, what it leaves behind is deleted the same way. Chapter text: 08 §1.4, §6.6; 03 §9.9; 19 §2.3.

Replaced text: none.

### A9. A deletion can be cancelled until the tenant is erased

- **Date:** 2027-01-02
- **Source:** Direct: James, design discussion of 2027-01-02
- **Change:** amends §10 (A3)
- **Summary:** A request to cancel the deletion of a tenant is carried out for as long as the tenant is not erased, and no longer only until its grace period ends (0028 A26). A request is filed at once and carried out later, and the provisioner compared the end of the grace period with the time at which it came to the request. So one filed in time was refused where the provisioner was stopped or busy until after that end, and the tenant was erased in the same look. To compare the time of filing instead was the stricter alternative: it would refuse to keep a tenant that is still there, and an erasure cannot be undone. Chapter text: 08 §6.6.

Replaced text: 08 §6.6.

### A10. Calls made building the cancellation of a deletion until the erasure

- **Date:** 2027-01-02
- **Source:** Direct: Claude, while building A9, 2027-01-02; unconfirmed
- **Change:** amends §10 (A8)
- **Summary:** The calls made building A9:
  - **A request to cancel that waits keeps the tenant from being erased,** whoever filed it and whatever becomes of it. The provisioner read the requests once, as its look began, so that one filed during the look, or one put off because a transaction had the tenant's tables open, did not stop an erasure in the same look. It is asked again in the unit of work that erases, under the lock of the instance `log`, where requests are filed.
  - **The accounts' private rows are deleted after the erasure alone,** and not before it as well. They are deleted on the accounts service's connection, outside the unit of work that erases. Where that unit gave up, as it does while a backup runs (A5), the rows were gone and the tenant was not, which mattered little while its deletion could no longer be cancelled. What is lost is that a failure to delete them kept the tenant from being erased: now the erasure stands, and the rows stay until the provisioner's next look, within a minute and for an hour, its next start, or `triplespace migrate`, each of which deletes them as it does what is written late. So each of these now also deletes what an account of another tenant has of a record of an erased one, such as a notification, which only the earlier deletion did. Without a login that may delete them an erasure waits as before.

  Chapter text: 08 §6.6.

Replaced text: 08 §6.6.

### A11. What the log has lost is neither done again nor taken for an erasure

- **Date:** 2027-01-02
- **Source:** Direct: Claude, while building the provisioner's handling of a log that has lost records, 2027-01-02; unconfirmed
- **Change:** amends §4 (A7), §10 (A8, A10)
- **Summary:** Where the log has lost records, the provisioner does nothing for a request whose outcome may be among them, erases no wiki whose deletion a lost record may have cancelled, and gives nobody the address of a wiki that has partitions. After `triplespace rebuild --accept-lost` it went by the newest record left. Where that was the erasure of an earlier wiki with the slug, it deleted the private rows of the living one at every look, and then failed, which also held up every other request. Where it was the earlier wiki's deletion, it dropped the living wiki whole. What was decided:
  - **Such a request waits, and is not refused.** A refusal is a record for good, and the lost record may come back with a restore of an earlier backup. The cost is that a request which was never carried out waits as well, where anything was lost after it was filed, and has to be filed again; and that `Special:Tenants` shows it as pending for ever. Until now a request to undelete a wiki or to accept the primary role was carried out again where the record of it was lost, which put back what the log had lost. It now waits too, since nothing tells that from a request whose effect was undone since.
  - **What is lost after a request is told by time.** The instance `config` and the instance `log` are two partitions, so the records of the one are set against a request in the other by when they were appended (0013 A136), and by the checkpoints, which a lost record does not take with it. A request filed between the loss of the last records and the next checkpoint is taken for one from before it.
  - **A new request for the address is refused,** with `ts-tenant-invalid`, unlike one from before the loss: it gets an answer, and can be filed again.
  - **An erasure in doubt waits for the operator,** who cancels the deletion and deletes the wiki again. The cost is that a loss of any record after the deletion, whatever it was about, keeps a deleted wiki past its grace period until somebody acts.
  - **Whose the partitions are** is asked of the founding record, whose leaf the issuer code is made from, and not of the registry or of a new column.
  - **What waits is said once,** and no longer at every look, a minute apart. An erasure that waits is now among what a look reports, as a request is.
  - **A row that says its tenant is not looked for by its partition** when what an erased wiki left is deleted (A10). Of a wiki that stands, the row in `log.partition` may be lost, and its accounts' bindings to their logins went with the next wiki erased.

  No command registers the wiki again: Q2. Chapter text: 08 §1.4, §6.6.

Replaced text: 08 §6.6.
