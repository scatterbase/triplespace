# 08. Tenants and instances

This chapter describes how one deployment of Triplespace, an instance, hosts one or many wikis, its tenants: what an instance and a tenant each own, the partitions and configuration that split by scope, identity per tenant and the optional farm identity above it, a tenant read by other tenants as a provider, the tenancy policy and its three presets, aliases and the moving, leaving, joining and deletion of a tenant, the primary tenant whose accounts operate the instance and the farm slug that names the instance itself, the instance's own acts on a tenant's data (prerogatives and provisions, the instance attestation, authority records), tenant isolation in the query service and in packed storage, and what each later feature does at a tenant boundary. It assumes the log, partitions, records, attestations, key chains and export bundles of [01](01-log-and-records.md); the graphs, the update stream and the query service of [02](02-graphs-rdf-and-query.md); the `view` schema, the shared views and tenant overlays, the blob store and the caches of [03](03-storage-caches-and-search.md); the ID forms and identity clusters of [04](04-entities-and-identifiers.md); providers and ingest, including adoption, in [05](05-providers-and-ingest.md); actors, accounts, bindings and subsidiaries in [07](07-actors-and-accounts.md); and the permission catalogue, groups, global groups, blocks and ACLs in [09](09-security-and-moderation.md).

## 1. Instances and tenants

*Sources: [0018](../decisions/0018-tenants.md) §1; [0046](../decisions/0046-primary-tenant.md) §1, §6; [0040](../decisions/0040-instance-prerogatives.md) §2.*

### 1.1 An instance is one deployment; a tenant is one wiki on it

*Sources: [0018](../decisions/0018-tenants.md) §1; [0111](../decisions/0111-creating-a-tenant-by-request.md) §1, §6, A6, A7; [0006](../decisions/0006-log-integrity-and-erasure.md) A84.*

An **instance** is one deployment: one log, one Postgres, one set of mirror partitions, one instance key. A **tenant** is one wiki on it: a base URI, a slug, its own source partitions (§2), its own configuration (§2.5), its own users (§3). Every instance has at least one tenant. An instance that hosts one wiki is the picture the earlier ADRs drew, and nothing in them changes for it.

Each tenant has a **base URI**, which is the `{base}` of every earlier ADR for that tenant's data. The instance has a **farm base** for what it holds on behalf of every tenant: the mirror graphs, the instance configuration and the sync jobs. On a single-tenant instance the farm base is the tenant's base. Instance IRIs have their own path under the farm base, `{farm base}/instance/…` ([0046](../decisions/0046-primary-tenant.md) §7, in [02](02-graphs-rdf-and-query.md)).

**Tenants are told apart by host.** Every tenant's base has a host of its own, and no tenant is a path under another's host ([0018](../decisions/0018-tenants.md) A37): a browser isolates sites by origin, not by path, so tenants sharing a host would share their users' sessions with one another's scripts. The server chooses the tenant by the request's host alone ([20](20-web-tier.md) §5.3, requirement 5).

**An address is used once, unless a new use of it is declared** ([0111](../decisions/0111-creating-a-tenant-by-request.md) A6). A tenant's address is its slug (§1.2) and its host, and both stay used when the tenant is erased (§6.6), each by itself. A request for a new tenant that names a used slug or a used host is refused with `ts-address-used`, and the refusal names the earlier wiki, when it was erased and which of the two it had. What counts is every `tenant:` record the instance `config` holds, not the registry's row, which a later tenant of the slug overwrites: a slug taken again on another host leaves its first host used. Hosts are compared as they are between live tenants: without regard to the scheme, its default port or letter case, and also as an origin has them, which drops the scheme and keeps the port as it is written ([01](01-log-and-records.md) §4.2), so that two hosts are told apart only where their origins differ too ([0111](../decisions/0111-creating-a-tenant-by-request.md) A7). `https://a.example:443` is thus the host of `https://a.example` and that of `http://a.example:443`; a host written with a dot at its end is another one. An operator who means to use the address again says so in the request, which names what ended the earlier use (§1.4).

**A new use is a full reset.** The new tenant is another wiki that happens to have the address. Its entities, pages, revisions and accounts are numbered from 1 again, its issuer code is its own (§1.2), and nothing of the first wiki reaches it (§6.6). Its logs have names of their own as well, or two signed checkpoints of one size with different roots would stand under one name ([01](01-log-and-records.md) §4.2; [0006](../decisions/0006-log-integrity-and-erasure.md) A84): each use of a host is numbered, above every earlier use that the comparison finds; the `tenant:` record states the number as `use` where it is not the first; and the origin of each of the tenant's partitions, those made later included, is `{host}/use/{n}/log/{name}`. A partition made later takes the host and the number from the `tenant:` records in the log, since a registry that is behind may still have the erased wiki, and is not made where the last of them is an erased tenant's ([0111](../decisions/0111-creating-a-tenant-by-request.md) A7). Only the host is numbered, since only the host is in an origin: a slug taken again on a host never used before is that host's first use, and its origins are the plain ones. Uses that ended before this rule count ([0111](../decisions/0111-creating-a-tenant-by-request.md) A7).

One tenant is the instance's **primary tenant**: the tenant whose accounts operate the instance (§7). On a single-tenant instance it is the only tenant.

**Creating them.** `triplespace instance create` creates the instance with its primary tenant, from flags. Every later tenant is created by request (§1.4; [0111](../decisions/0111-creating-a-tenant-by-request.md) §1): `triplespace tenant create` files the request from flags, attested by the operator it names, and runs the provisioner on it at once, so that the command still ends with the tenant created or with the reason it was refused ([0111](../decisions/0111-creating-a-tenant-by-request.md) §6); a request filed from the site or the API is carried out by the running provisioner instead. `instance setup` and `tenant setup` do the same by question and answer at a terminal ([0018](../decisions/0018-tenants.md) A36). Each answer is checked as it is given, with the checks the command makes: the slug against the shared namespace and the slugs taken (§1.2), the base against the hosts taken, both against the addresses used before, where it asks whether a new use is declared, and by default does not take it to be ([0111](../decisions/0111-creating-a-tenant-by-request.md) A7), the wiki's name, the owner's account name and password, and for `tenant setup` the instance's current key. Then the answers are shown with the equivalent command line, and nothing is written until the operator confirms. `instance setup` asks about the instance (the database, the key file, the farm slug, the mirrors, which cannot be added later, and the farm base) and then about the primary tenant, which it creates with the instance as `instance create` does. Afterwards it offers to go on to `tenant setup`, which also runs alone against an existing instance, asks for the auth base a second tenant needs ([0089](../decisions/0089-the-auth-host-and-instance-logins.md) §1), and offers another tenant after each. The owner's password is typed twice and never echoed; left empty, the owner has none until `triplespace password set`. **A password that could not be set refuses the creation before anything is written** ([0018](../decisions/0018-tenants.md) A46), by any of the four commands: one under 8 characters ([07](07-actors-and-accounts.md) §2.2), and for a later tenant any password where logins come only from external identities ([07](07-actors-and-accounts.md) §2.7), unless `--owner-login-of` gives the owner a login that exists. `TRIPLESPACE_OWNER_PASSWORD` set to nothing, as a `.env` file may leave it, is no password.

### 1.2 Slugs, codes and the farm slug

*Sources: [0018](../decisions/0018-tenants.md) §1; [0046](../decisions/0046-primary-tenant.md) §6; [0040](../decisions/0040-instance-prerogatives.md) §2; [0079](../decisions/0079-derived-issuer-codes.md) §1, §2, §3, §4; [0111](../decisions/0111-creating-a-tenant-by-request.md) A6.*

**The slug names the tenant on its instance**: in the instance-scope `tenant` and `graph` records that register it and its partitions ([23](23-configuration-and-registry.md) §1.3), in hostnames by convention, in the CLI and the API's tenant list, and, if the tenant becomes a provider, in `providers.toml` (§4). It is chosen when the tenant is created and is unique on the instance: tenant slugs, provider slugs and registered issuer codes are one namespace there, and a slug may not take a name the registry has ([0015](../decisions/0015-record-format-and-partition-registry.md) §5). The slug of an erased tenant is taken again only by a request that declares a new use of it (§1.1; [0111](../decisions/0111-creating-a-tenant-by-request.md) A6). No slug can be empty ([03](03-storage-caches-and-search.md) §4.1). **A slug is a name, not an identity** ([0079](../decisions/0079-derived-issuer-codes.md) §3): it is in no actor key and in no record of the tenant's own partitions, since the records that hold it are instance-scope and do not travel (§6.2). Two instances may each have a `librarybase`, and a tenant that arrives where its slug is taken is registered under another (§6.3).

**A tenant's issuer code is derived from its founding record** ([0079](../decisions/0079-derived-issuer-codes.md) §1, §2). The founding record is the record at offset 0 of the tenant's `config` partition, the `key:` record that opens its key chain (§2.4). The issuer code is the first 26 characters of the lower-case RFC 4648 base32 encoding, without padding, of that record's Merkle leaf hash, `H(0x00 ‖ header)` ([01](01-log-and-records.md) §3.3): 130 bits in `a`–`z` and `2`–`7`, such as `vk3q7zcx2m4hrt6wd5nbfy2lpa`. The leaf covers the partition's random ID and a commitment over salted parts, so no two founding records share it. The code is fixed at creation and never changes: a move appends to the key chain and never touches offset 0 (§6.3), and erasure leaves the leaf in place ([01](01-log-and-records.md) §5). Nothing allocates it, so no registry of instances is consulted. Anyone may copy a founding record and present its code, but not extend the key chain it names: the code names the tenant, and control of it is the key chain. Registered issuer codes are at most 25 characters, so none can equal a derived one ([07](07-actors-and-accounts.md) §1.1).

**The farm slug is the instance's own slug.** It is chosen at `instance create` (`--farm-slug`, required, with no default derived from a tenant), registered in the same namespace of slugs, provider slugs and issuer codes, and **never changes**. It differs from every tenant slug, the primary tenant's included. A single-tenant instance has one too. `instance` itself is reserved in the shared namespace, so no tenant or provider can take it. The farm slug is a name and is in no key.

**The farm code** is derived as a tenant's issuer code is, from the instance's founding record: its first `key:` record, at offset 0 of the instance `config` partition ([23](23-configuration-and-registry.md) §1.2; [0079](../decisions/0079-derived-issuer-codes.md) §4). Every instance has one, because the operator actor needs it whether or not a farm issuer exists. It is what the farm's keys carry: the operator's actor key `instance:{farm code}` (§8.2), the farm issuer's code (§3.5) and the per-issuer farm partition names `actors/{farm}`, `accounts/{farm}` and `log/{farm}` (§2.1), where `{farm}` is the farm code.

### 1.3 Adoption

*Sources: [0018](../decisions/0018-tenants.md) §1.*

A tenant may be the continuation of a MediaWiki Wikibase that ran before Triplespace. *Adoption* writes that wiki's entities into the tenant's `local` partition under the IDs it minted, its accounts under their own numbers, and sets every sequence past the source's; the `tenant` record gains `adopted_from`. It is neither mirroring (nothing is prefixed, no mirror partition exists) nor a move under §6 (there is no bundle to verify). If the tenant is a provider, §4 applies to adopted entities unchanged. The adoption procedure itself ([0035](../decisions/0035-adopting-a-wikibase.md)) is in [05](05-providers-and-ingest.md).

### 1.4 Creating a tenant by request

*Sources: [0111](../decisions/0111-creating-a-tenant-by-request.md) §1, §2, §3, §4, §5; [0111](../decisions/0111-creating-a-tenant-by-request.md) §10, A6, A7, A8; [0039](../decisions/0039-files-and-media.md) A29.*

**A tenant after the first is created by request** ([0111](../decisions/0111-creating-a-tenant-by-request.md) §1). Deciding and doing are separate, as for every other written instance act (§8.4): an operator files a **tenant request**, and the **provisioner**, a process of the instance, carries it out. `instance create` is unchanged: it creates the instance and its primary tenant together, before any operator exists to file anything (§7.2). The other acts on a tenant are filed and carried out the same way, each request the authority of what the provisioner writes for it ([0111](../decisions/0111-creating-a-tenant-by-request.md) §10): freezing a tenant for a move (§6.3), deleting one (§6.6), and accepting the primary role (§7.5).

**The request** ([0111](../decisions/0111-creating-a-tenant-by-request.md) §2) is a `tenant/request` log event in the instance `log` (§2.1; [payloads.md](../api/payloads.md) §5), keyed `tenant:{slug}`, attested by an actor of the primary tenant who holds `ts-createtenant` ([09](09-security-and-moderation.md) §2.2), and it is the authority record of the tenant's creation (§8.4). Its content names the slug, the base, the wiki's name and the owner's account name, and may name an **owner login source**: an account of any tenant on the instance, by actor key, whose login the new owner account is to be bound to (below). Only the slug and the base are in its `params`, which the activity projection serves with the instance `log`'s other public events; the rest is under `request`, which nothing projects ([0111](../decisions/0111-creating-a-tenant-by-request.md) A1). A request for an address that was used before also **declares the new use** (§1.1; [0111](../decisions/0111-creating-a-tenant-by-request.md) A6): `new_use`, in both places, is the offsets in the instance `log` of the `tenant/erase` records that ended the last use of the slug and the last use of the host, one record where one tenant had both, and one more where the host's two comparisons (§1.1) find two tenants. The operator says only that a new use is meant, with `--new-use` on `tenant create`, `new_use: true` in the API's request, or the checkbox **This is a new use of an address that another wiki had** on `Special:Tenants`, and the program that files the request finds the offsets. Whoever may file the request may declare. Its comment part holds the public reason (§7.4). Filing a request is an ordinary write, for which the server needs no grant it does not already have ([03](03-storage-caches-and-search.md) §1.2); after appending one, the server sends `NOTIFY ts_tenant_request`.

**The provisioner** ([0111](../decisions/0111-creating-a-tenant-by-request.md) §3) is `triplespace provision`, a long-running process of its own beside `triplespace-server`. It holds the two things creating a tenant needs and the server does not have for it. One is the database role **`ts_provision`** ([03](03-storage-caches-and-search.md) §1.2): each partition's record table is created with the partition, and Postgres lets only the owner of `log.record` create a partition of it, so `ts_provision`, a member of `ts_server`, may execute two `SECURITY DEFINER` functions the database owner owns, and nothing beyond what `ts_server` may do in `log`, `view` and `ops`: `log.create_record_table(partition)`, which creates the record table of a partition already registered in `log.partition` and gives it its grants, and `log.create_sequence(tenant, kind)`, which creates one of the sequences a tenant numbers itself with, for a tenant that already has partitions, since creating a sequence in `log` needs a right `ts_server` does not have either ([0111](../decisions/0111-creating-a-tenant-by-request.md) A1). For the owner's account and its binding, which only the accounts service may write, the provisioner also connects with the accounts service's login, as the server does, and projects the new tenant on it, since the projections end in addressing, which writes `private` ([0111](../decisions/0111-creating-a-tenant-by-request.md) A1). Where it was given a login that may not write `private`, it projects without addressing, which the server does behind every write, and what needs `private` waits (§6.6; [0111](../decisions/0111-creating-a-tenant-by-request.md) A8). The other is the instance key, since the tenant's founding record is signed by it (§2.4). It waits on `LISTEN ts_tenant_request`, as the mail delivery worker waits on `ts_delivery` ([16](16-logs-feeds-and-notifications.md) §5.7), looks again at least once a minute in case a notification was missed, and holds an advisory lock while it works, so that two provisioners never work on the same request. `tenant create` (§1.1) is a provisioner too: it takes the lock before it files its request, which wakes a running provisioner, and keeps it until the request is carried out. Whoever comes second waits for the lock and finds the request done ([0111](../decisions/0111-creating-a-tenant-by-request.md) A7). `triplespace provision --once` carries out whatever is pending and exits.

**Carrying out a request** ([0111](../decisions/0111-creating-a-tenant-by-request.md) §4). A request is carried out as soon as the provisioner sees it: nothing waits for a delay or a second approval. The provisioner first checks it, and refuses it if any check fails:

1. its attestation verifies, and its actor is an actor of the primary tenant holding `ts-createtenant` there when the request is carried out, which, since a request is carried out as soon as it is seen, is its offset; `verify` makes the same check of it as of any authority record, at the offset (§8.4; [0111](../decisions/0111-creating-a-tenant-by-request.md) A1);
2. the slug and the base pass the checks `tenant create` has always made: the slug in the shared namespace and not taken (§1.2); the host no tenant's, nor the farm base's, nor the auth base's (§1.1); and an auth base set, since the instance already has a tenant ([0089](../decisions/0089-the-auth-host-and-instance-logins.md) §1);
3. where a tenant erased since had the slug or the host, `new_use` names exactly the erasures that ended the last use of each, so that a declaration written after one erasure does not cover a later one ([0111](../decisions/0111-creating-a-tenant-by-request.md) A6);
4. the owner login source, if one is named, is an account on the instance that has a login (below);
5. the request has been neither carried out nor refused already, which is asked again in the unit of work that creates the tenant or writes the refusal, where nobody else can be doing either: a tenant the request itself made is no earlier use of its address ([0111](../decisions/0111-creating-a-tenant-by-request.md) A7).

**A new use of a slug waits for the erased wiki's files** ([0111](../decisions/0111-creating-a-tenant-by-request.md) A6; [0039](../decisions/0039-files-and-media.md) A29). The new wiki's files go to the scope of the blob store the slug names, which is emptied for the erased wiki by the server's blob worker, and the provisioner has no blob store. So while the erased scope's row stands in `ops.blob_delete` ([12](12-files-and-media.md) §5.3), a request that passed the checks stays pending and the provisioner says why. `tenant create`, which would otherwise end with the tenant made, ends with the request's number and the reason, and a running provisioner creates the tenant once the files are gone. Nothing waits after a wiki that had no files, and a slug that is new does not wait for the files of the wiki that had its host.

It then creates the tenant in the order §1.2 requires: the partitions; the founding record at offset 0 of the tenant's `config`, under the founding attestation as before (§2.4); the issuer code derived from it; the `tenant:` record in the instance `config`, attested by `instance:{farm code}` with the request as its authority, as the primary tenant's is with the founding record (§7.2); and the provisions, with the `tenant:` record as their authority (§8.6). The `tenant:` record names the request it carries out, so a provisioner stopped partway resumes from what exists and never creates a tenant twice. A refused request gets a `tenant/refuse` log event in the instance `log` under the same key, attested by `instance:{farm code}` with the request as its authority, whose target is the request and whose `params.reason` gives the reason: `ts-not-entitled`, the actor not entitled; `ts-tenant-invalid`, a slug, base or name that fails the checks of item 2, the comment saying which, or a new use declared of an address nobody had, which a mistyped one would be ([0111](../decisions/0111-creating-a-tenant-by-request.md) A7); `ts-address-used`, an address used before without a declaration that covers it, the comment naming the earlier wiki and which of the slug and the host it had; `ts-auth-base-required`; or `ts-owner-no-login`, an owner login source with no login ([0111](../decisions/0111-creating-a-tenant-by-request.md) A1). A request with neither a `tenant:` record nor a refusal is **pending**.

**The owner's login** ([0111](../decisions/0111-creating-a-tenant-by-request.md) §5). The new tenant's owner account is created as before, in its `owner` group. When the request names an owner login source, the provisioner binds the new account to that account's login, `(login, n) → {issuer}:{id}`, in the new tenant's `accounts` partition ([07](07-actors-and-accounts.md) §2.1; [0089](../decisions/0089-the-auth-host-and-instance-logins.md) §4): the person signs in to the new wiki with the login they already have, and no password is typed into a form. A login reaches at most one account on each tenant, and a tenant just created has none, so the binding never collides. When no source is named, the owner account waits for an **invitation** ([0111](../decisions/0111-creating-a-tenant-by-request.md) §5): once the tenant exists, a holder of `ts-createtenant` asks for one on `Special:Tenants` or the API, and the accounts service issues a single-use code, 32 random bytes kept as their SHA-256 in `private.tenant_invitation` ([03](03-storage-caches-and-search.md) §4.16), valid for seven days, and shown once to the operator with the address to send, who passes it on. Its holder opens `{tenant base}/wiki/Special:CreateAccount?invite={code}` on the new tenant, which names the wiki and the owner account, chooses a password, and is signed in: a login is created for the owner account with that password and the account is bound to it (`GET` and `POST /auth/invitation`, [18](18-api.md) §3.2). Signing in there with a login the person already has waits for the auth host's pages ([0089](../decisions/0089-the-auth-host-and-instance-logins.md) §7); until then a request names such a login as the owner login source instead ([0111](../decisions/0111-creating-a-tenant-by-request.md) A2). Asking again replaces an unused invitation, and none is issued for an owner who has a login, or whose request named one; nor by the request of a tenant that has been erased, whose slug may be another's by then ([0111](../decisions/0111-creating-a-tenant-by-request.md) A7). At a terminal, `tenant create` may still set a password instead (§1.1). The binding is private like every binding; the request, which names the source, is in the instance `log`, which is `internal` (§7.4).

## 2. Partitions and configuration

*Sources: [0018](../decisions/0018-tenants.md) §2, §3; [0028](../decisions/0028-tenancy-policy.md) §2; [0046](../decisions/0046-primary-tenant.md) §2.*

### 2.1 Tenant partitions and instance partitions

*Sources: [0018](../decisions/0018-tenants.md) §2; [0028](../decisions/0028-tenancy-policy.md) §2; [0081](../decisions/0081-recovery-keys-and-continuations.md) §5; [0006](../decisions/0006-log-integrity-and-erasure.md) A84.*

**Each tenant has its own source partitions**, and the instance holds the shared ones:

| Scope | Partitions | Graph IRI |
|---|---|---|
| Tenant | `local`, `pages`, `log`, `config`, `actors`, `accounts` | `{tenant base}/graph/{name}` |
| Instance | `config`, `log`, `mirror/{provider}`, `actors/{provider}`, `log/{provider}`, `files/{repo}` | `{farm base}/instance/graph/{name}` ([0046](../decisions/0046-primary-tenant.md) §7) |

A tenant also has one `source/{name}` partition per entity source it declares ([0078](../decisions/0078-entity-sources.md) §4, in [05](05-providers-and-ingest.md)), which moves with it (§6.2); there is no fixed count of partitions per tenant. With farm identity (§3.5) the instance also holds the three **farm partitions**, under the per-issuer names [0015](../decisions/0015-record-format-and-partition-registry.md) §5 already reserves: `actors/{farm}` (`logged`, `full`, internal), `accounts/{farm}` (`logged`, `full`, private) and `log/{farm}` (`logged`, `full`, internal). Their graph IRIs are under `{farm base}/instance/graph/` ([0046](../decisions/0046-primary-tenant.md) §7).

The graph registry is keyed by (tenant, name), with the instance's own partitions under a null tenant; in the `view` tables the instance is the empty string ([03](03-storage-caches-and-search.md) §4.1). The names of [0015](../decisions/0015-record-format-and-partition-registry.md) §5 are unchanged; what a name denotes now depends on the tenant. Checkpoint origin lines ([0006](../decisions/0006-log-integrity-and-erasure.md) §6) use the tenant's host as it was when the partition was created or the tenant arrived on the instance, and an `alias` (§6.1) does not change them, so Librarybase's local log signs as `librarybase.org/log/local` ([0081](../decisions/0081-recovery-keys-and-continuations.md) §5), and the second wiki to have a host as `{host}/use/2/log/local` (§1.1; [0006](../decisions/0006-log-integrity-and-erasure.md) A84); an instance partition's is `{farm host}/instance/log/{name}`, so that the instance `config` and `log` cannot be confused with a tenant's when the farm base is a tenant's base ([0046](../decisions/0046-primary-tenant.md) §7).

**A mirror is opened when the instance is created or later.** `instance create --provider {slug}` opens a registry provider's `mirror/{slug}` partition with the instance, and `triplespace instance provider add {slug}` opens it on a running instance the same way: the partition and its `graph:` record in the instance `config`, attested by the instance citing its founding record ([0079](../decisions/0079-derived-issuer-codes.md) §4), in one transaction. A provider the instance already mirrors, one the registry does not know, and an entity source, which a tenant declares (§4.1), are refused. Nothing is loaded, so the mirror starts shallow ([05](05-providers-and-ingest.md) §5.3), holding what its tenants link; `provider add` also queues the provider's follower as a `follow` job ([16](16-logs-feeds-and-notifications.md) §2.2), unless given `--no-follow`. `instance create --provider` is to queue each provider's follower in the same way, with the same `--no-follow` ([0018](../decisions/0018-tenants.md) A44); until that is built, `triplespace job start follow --provider {slug}` queues it. No command closes a mirror ([0018](../decisions/0018-tenants.md) A40).

**The instance's own `log` and files.** The instance has its own `log` partition (internal) for operator records such as file takedowns, and `files/{repo}` mirror partitions for file repositories. File bytes live outside the log in a blob store whose **scope** is one per tenant by default (`files.separation = tenant`) or one for the instance ([0039](../decisions/0039-files-and-media.md) §4, §10, in [12](12-files-and-media.md); the blob store is in [03](03-storage-caches-and-search.md) §8).

**Scale.** A farm with thousands of tenants has several list partitions per tenant in `log.record`. Postgres tolerates that; whether it performs well is a measurement the farm profile of [0013](../decisions/0013-postgres-storage.md) §11 has to add before it is relied on.

### 2.2 Partition IDs are 64-bit and random

*Sources: [0018](../decisions/0018-tenants.md) §2.*

The header's partition field was "a number assigned when the partition is created", stored as a `smallint`. It is inside the hash, so a partition cannot be renumbered, and two instances would assign the same small numbers. A partition's ID is 64 random bits drawn when it is created and never changes. The registry maps it to (tenant, name); `log.partition.partition` and `log.record.partition` are `bigint`; six more bytes per header. This is what makes a tenant's partitions importable by another instance without rehashing (§6). The instance `config` partition is the one exception: its ID is 0, the log's entry point, found before the registry it holds is read, and the only ID a random draw never yields ([0018](../decisions/0018-tenants.md) A42); a tenant's `config` partition is random like every other. Offset 0 of the instance `config` holds the instance's first `key:` record, the **founding record**, carried under the founding attestation ([01](01-log-and-records.md) §2.4): no actor, a signature by the key it registers, and no authority, since nothing exists yet to cite. The farm code is derived from its leaf (§1.2).

### 2.3 Per-tenant sequences

*Sources: [0018](../decisions/0018-tenants.md) §2.*

The revision, log and page IDs of [0015](../decisions/0015-record-format-and-partition-registry.md) §2 are per tenant, because MediaWiki clients expect one sequence per wiki. The provider-ranged revision ID then works across tenants without a new rule: Librarybase's revision 900 is `900` at home and `LB_number << 40 | 900` when another tenant reads it (§4).

### 2.4 The tenant's `config` partition carries a key chain

*Sources: [0018](../decisions/0018-tenants.md) §2, §3, A43; [0079](../decisions/0079-derived-issuer-codes.md) §1; [0006](../decisions/0006-log-integrity-and-erasure.md) A73.*

The instance key is registered in the instance `config` partition (§2.2), which does not travel with a tenant. So every `key:` record of the instance, at registration and at every rotation, is also appended to each tenant's `config` as a `key:` record. A tenant's partitions then verify from the tenant's bundle alone. A tenant's `config` partition begins, as the instance's does, with a `key:` record: the current instance key, copied in as the first entry of its key chain. The first of them, at offset 0, is the tenant's **founding record**, and it carries the **founding attestation** ([01](01-log-and-records.md) §2.4): no actor, a signature by the key it registers, and the authority `(instance config, 0)`, the instance's own founding record (§2.2). Its leaf names the tenant, since the tenant's issuer code is derived from it (§1.2), so nothing that needs the code, an actor key or an authority record of the tenant's own, has to exist before it. Every later copy, at each rotation, is a written instance act carrying the ordinary instance attestation with the instance `config` record as authority (§8.3, §8.6); `triplespace key rotate` appends them in the transaction that appends the instance's record, so no tenant's chain stops at a key the instance has left ([01](01-log-and-records.md) §4.3; [0018](../decisions/0018-tenants.md) A43). A tenant that still lacks one, created by an earlier release, is given it by `triplespace key repair`: the body of the instance's own record, with the authority that record has, and the time of the rotation ([01](01-log-and-records.md) §4.3; [0006](../decisions/0006-log-integrity-and-erasure.md) A73).

### 2.5 Configuration by scope

*Sources: [0018](../decisions/0018-tenants.md) §3; [0046](../decisions/0046-primary-tenant.md) §2; [0082](../decisions/0082-source-form-and-the-shared-view.md) §5, §5.2; [0083](../decisions/0083-write-path-in-three-tiers.md) §3; [0014](../decisions/0014-caches-and-search.md) A39.*

The config kinds of [0015](../decisions/0015-record-format-and-partition-registry.md) §3 split by scope:

| Scope | Kinds |
|---|---|
| Instance `config` | `key`, `graph`, `provider`, `issuer`, `keyed-type`, the instance `reconcile` and `role` records (below), and three kinds of this ADR and [0046](../decisions/0046-primary-tenant.md) §2: `tenant` (slug, base URI, `adopted_from` and, if the tenant is a provider, its code and number), `alias` (§6.1) and `primary` (§7.2). The other instance-scope kinds later ADRs add are listed in [0015](../decisions/0015-record-format-and-partition-registry.md) §3 |
| Tenant `config` | `namespace`, `role`, `reconcile`, `site`, `group`, graph ACLs ([0023](../decisions/0023-moderation.md) §3), the key chain of §2.4, `providers`: the list of providers whose graphs contribute to this tenant's resolved view and search ([0018](../decisions/0018-tenants.md) §6, in [03](03-storage-caches-and-search.md) §7), with Wikidata as the default, and the tenant-scope kinds later ADRs add, listed in [0015](../decisions/0015-record-format-and-partition-registry.md) §3 |

The `tenant` record carries no primary flag; the role is the `primary` record's (§7.2). Instance-level records are attested by actors of the primary tenant (§3.4).

**The instance `reconcile` record is the policy record** under which every shared row of `view` (`tenant = ''`, [03](03-storage-caches-and-search.md) §7) is computed: `reconcile:default` in the instance `config` holds the provider order among registry providers, the tier-2 link properties, the normalizer overrides, the identifier properties that drive tier-3 inference ([04](04-entities-and-identifiers.md) §4.3), the role bindings the constraint checker and the adapters read (the `role` kind has an instance-scope record beside the tenant ones, [06](06-statements-and-properties.md)), and the languages that populate shared `view.term` (`entities.term_languages` at instance scope). Every shared row names the policy record it was computed under in its `policy` column; only `default` exists, and resolution profiles, a shared view computed once per distinct policy record with tenants bound to one, can be added later by adding records and rebuilding, with no change to the log. **A tenant's `reconcile` narrows; it does not reorder.** It may hide a provider from its own view and API, restrict its own display languages, switch tier-3 inference off for itself, and add link properties and an order for the tenant's own entity sources (§4.1), whose graphs are read per tenant anyway. It may not reorder shared providers, change a shared normalizer, rebind a shared role or add inference properties; a tenant-scope write that tries is refused with **`ts-instance-policy`**, and the tenancy presets (§5.1) say so. A tenant whose role bindings differ from the instance's gets overlay rows for everything the difference touches, which on a Wikidata mirror is everything, so in practice a tenant on a farm does not rebind the constraint roles.

A tenant's configuration records project to `view.registry`; the tenant's `read` ACL records on a namespace or tenant target move on the tenant's visibility epoch in `ops.visibility_epoch` ([03](03-storage-caches-and-search.md) §4.6, §9.4; [09](09-security-and-moderation.md) §5.1) and project to `view.tenant`, which holds a counter of its live `statement` and `property` read ACLs, which composition consults before it looks any up ([09](09-security-and-moderation.md) §4.4).

## 3. Identity per tenant, and farm identity

*Sources: [0018](../decisions/0018-tenants.md) §4; [0028](../decisions/0028-tenancy-policy.md) §2.*

### 3.1 Each tenant is an issuer

*Sources: [0018](../decisions/0018-tenants.md) §4; [0079](../decisions/0079-derived-issuer-codes.md) §1.*

Its issuer code is the code derived from its founding record (§1.2), its actor model is numeric, and its actor IRI template is `{tenant base}/user/{id}`. An edit on Librarybase is attested by `librarybase:42`; the same person editing example.wiki is `example:17`, a different actor. `local` in the earlier ADRs is read as "the current tenant's issuer" and is no longer an issuer code of its own.

**Examples write the slug.** A 26-character code is hard to read in prose, so this and the other chapters write a tenant's actor keys with its slug: `librarybase:42` stands for `{Librarybase's issuer code}:42`, as the user part is already an opaque number. The `{tenant}` issuer template of `issuers.toml` is instantiated with the code.

### 3.2 Authentication is uncoupled from identity

*Sources: [0018](../decisions/0018-tenants.md) §4; [0089](../decisions/0089-the-auth-host-and-instance-logins.md) §2, §4; [0102](../decisions/0102-strict-names-from-the-provider.md) §1.*

Authentication is uncoupled from identity, as OAuth is ([0089](../decisions/0089-the-auth-host-and-instance-logins.md) §2, §4). A person authenticates to the instance as an **instance login**, on the auth host, through the login's password and its bindings to identity providers ([07](07-actors-and-accounts.md) §2.8); a tenant account binds to a login ([0007](../decisions/0007-actor-identity.md) §3), in the tenant's `accounts` partition. One login may be bound to `librarybase:42` and to `example:17`; that makes them the same person's accounts, not the same actor, and they are linked only by the opt-in act of [0007](../decisions/0007-actor-identity.md) §7 or by farm identity (§3.5). The instance is its own single sign-on: one login and one password for every tenant, and accounts that stay per tenant. Whether identity is per tenant or farm-wide does not change how a person logs in. Strict names ([07](07-actors-and-accounts.md) §2.10; [0102](../decisions/0102-strict-names-from-the-provider.md) §1) are the instance's choice to couple the two: every account's name is then derived from its login's provider identity.

### 3.3 Attribution keeps the account and the tenant it was made under

*Sources: [0018](../decisions/0018-tenants.md) §4.*

Attribution keeps the account and the tenant it was made under, as [0007](../decisions/0007-actor-identity.md) §7 requires. An edit made on Librarybase stays `librarybase:42` on every instance that ever holds it and under every domain Librarybase ever uses. An edit imported from another wiki ([0008](../decisions/0008-namespaces-and-document-pages.md) §9) is attributed to that wiki's issuer and numeric ID, or to an `imported` surrogate ([0007](../decisions/0007-actor-identity.md) §5), and never to an account on the importing tenant; no account is created by an import, and a contributions page for such an actor says whose user they are and that these are imported edits ([0018](../decisions/0018-tenants.md) §8, in [19](19-site-ui.md)). This is the provenance MediaWiki loses.

### 3.4 The farm has no user base by default

*Sources: [0018](../decisions/0018-tenants.md) §4; [0028](../decisions/0028-tenancy-policy.md) §2.*

Instance-level records are attested by actors of the primary tenant. Memberships and blocks stay in each tenant's `actors` partition as [0016](../decisions/0016-permissions-and-access-control.md) §3 has them, which is where a farm wants them: groups are per wiki. Under a tenancy policy with farm identity, the farm *is* an issuer with accounts, but those accounts edit nothing: they are the identity a person carries across the farm, publicly linked to the tenant accounts created from them, and what global groups and global blocks key on ([0028](../decisions/0028-tenancy-policy.md) §2–4; global groups and blocks are in [09](09-security-and-moderation.md)). Every record is still attested by a tenant actor, and instance-level records by the primary tenant's, so the attribution rule of §3.3 does not change.

Every record in a tenant's partitions is attested **either by one of the tenant's own actors, or by the instance** (§8).

### 3.5 The farm as an issuer

*Sources: [0028](../decisions/0028-tenancy-policy.md) §2; [0079](../decisions/0079-derived-issuer-codes.md) §4; [0089](../decisions/0089-the-auth-host-and-instance-logins.md) §13.*

With `identity.farm_issuer` other than `none` (§5.1), the instance registers an issuer whose code is the **farm code** (§1.2); actor model `numeric`, `login = true`. Its accounts are **farm accounts**: actors `{farm}:{id}` with names, kinds and statuses like any account ([0007](../decisions/0007-actor-identity.md) §4), held in the three instance partitions `actors/{farm}`, `accounts/{farm}` and `log/{farm}` (§2.1). Farm account IRIs are `{farm base}/instance/user/{id}` ([0046](../decisions/0046-primary-tenant.md) §7). A farm account binds to an instance login exactly as a tenant account does ([07](07-actors-and-accounts.md) §2.8; [0089](../decisions/0089-the-auth-host-and-instance-logins.md) §13), and a login has at most one; the farm, like every tenant, holds no credential of its own: logins do. **A farm account edits nothing.** It is a person's identity across the farm, not an actor on any tenant's data, and the rule of §3.4 stands: every record on a tenant is attested by that tenant's actor, and instance-level records by the primary tenant's.

What this preserves: `librarybase:42` is still the actor of every edit made on Librarybase, on every instance that ever holds it (§3.3). What it adds: `librarybase:42` and `example:17` are publicly the accounts of `{farm}:123`, so a farm can act on the person rather than on each account.

### 3.6 Shared names and automatic linking

*Sources: [0028](../decisions/0028-tenancy-policy.md) §2, A28; [0087](../decisions/0087-account-registration-and-challenges.md) §6; [0089](../decisions/0089-the-auth-host-and-instance-logins.md) §13.*

With `identity.shared_names = on`, the farm keeps one **name registry**, of its farm accounts' names: one unique index for the farm issuer, not one over every tenant's accounts ([0028](../decisions/0028-tenancy-policy.md) A28). A tenant account's name is checked against it when the account is created, and it can be created only under the name of the farm account creating it. A person who signs up to the farm, on the auth host, chooses a name once. On first visit to a tenant that admits them, the tenant creates `{tenant}:{n}` under that name, binds it to the farm subject in the tenant's `accounts` partition, and, with `identity.auto_link = on`, appends the public `link-account` record of [0007](../decisions/0007-actor-identity.md) §7 between the tenant account and the farm account. The consent [0007](../decisions/0007-actor-identity.md) §7 requires is given once, at farm signup, where the form says in plain words that accounts created on the farm's wikis will be publicly linked to the farm account. A person who declines has no farm account and, under the `community` preset, no account at all.

**Turning shared names on later** is refused while any two tenants hold the same name for accounts that are not linked to one farm account, or any tenant name collides with a farm name. `triplespace-cli tenancy check` lists the collisions; each is resolved by renaming or linking. This is why the identity switches need `owner` (§5.1): the check is the cost of a farm that grew before it decided to be one.

**Under approval.** A tenant with `account.approval` on does not create the tenant account on a farm account's first visit: it files an account request whose credential is the farm subject, and creates, binds and links the account as above when a holder of `confirmaccount` approves it ([0087](../decisions/0087-account-registration-and-challenges.md) §6; [07](07-actors-and-accounts.md) §2.6). Signing up to the farm itself is not challenged, since creating the login was and farm accounts edit nothing.

### 3.7 Renames and vanishing cascade

*Sources: [0028](../decisions/0028-tenancy-policy.md) §2.*

Renaming a farm account renames every linked tenant account in one batch of actor records, one per tenant, as [0008](../decisions/0008-namespaces-and-document-pages.md) §6 already batches page moves. Vanishing a farm account vanishes each linked account under [0007](../decisions/0007-actor-identity.md) §4's procedure and then the farm account. Subsidiaries ([0024](../decisions/0024-subsidiary-accounts.md)) belong to tenant accounts and are unaffected: the operator relation is per tenant, and there is still no cross-tenant bot (§10.3).

**Cascades are instance acts.** The actor records a farm-account rename or vanish writes into each linked tenant are instance prerogatives: attributed to the instance operator, signed by the instance key, citing the farm account's record in `actors/{farm}` as authority (§8.6). A tenant bureaucrat cannot rename a linked account away from its farm name while shared names are on.

## 4. A tenant as a provider; reading across tenants

*Sources: [0018](../decisions/0018-tenants.md) §5; [0028](../decisions/0028-tenancy-policy.md) §5; [0080](../decisions/0080-tenants-as-entity-sources.md) §2, §3, §5.*

### 4.1 A tenant's local graph is, to every other tenant, a foreign source graph

*Sources: [0018](../decisions/0018-tenants.md) §5; [0080](../decisions/0080-tenants-as-entity-sources.md) §2, §3; [0082](../decisions/0082-source-form-and-the-shared-view.md) §3, §5.*

**A tenant is read by another tenant as an entity source** ([0080](../decisions/0080-tenants-as-entity-sources.md) §1–2; [0078](../decisions/0078-entity-sources.md), in [05](05-providers-and-ingest.md) §6). The reader declares an `entity-source` record whose `tenant` field is the provider's issuer code (§1.2), and names it, `lb` say. Nothing is needed on the provider's side, and no registry entry: any public tenant can be read. On the same instance there is no sync job and no partition, because the provider's `local` partition is the source.

**A registry code is promotion.** A tenant that many tenants read may be given a code, a slug and a provider number in `providers.toml` ([0015](../decisions/0015-record-format-and-partition-registry.md) §5) by a commit, as Librarybase has `LB`, `librarybase` and 2. Its entry's `issuer` is the tenant's issuer code, which binds the code to the tenant wherever it is hosted, and its IDs, `LBQ6`, then mean one thing on every instance ([0080](../decisions/0080-tenants-as-entity-sources.md) §3). **The binding is enforced on the instance that hosts the tenant.** An instance refuses a sync job for a provider whose registry `issuer` is a tenant of this instance, since the tenant's `local` partition is the source and a mirror of it would be a stale copy; and it refuses to adopt or import a tenant under a code for which it holds a live mirror partition until that partition has been frozen, its `entity_source` rows dropped and composition switched to reading the tenant's `local` (§6.3). The rules below hold for both, with the reader's source name where there is no code.

- **IDs are rewritten when read, not when written.** Librarybase stores `Q6`; example.wiki's projections read Librarybase's partition and rewrite `Q6` to `lb:Q6` (or `LBQ6` for a promoted provider), `P12` to `lb:P12`, exactly as an adapter rewrites `Q42` to `WDQ42` at ingest ([0002](../decisions/0002-source-graphs-and-mass-ingest.md) §4). Revision and page IDs are ranged by the reader's number for the source, or the provider number. References to global entities, `WDQ42` or `domain:x`, pass through unchanged. This is the same read-side rewrite that turns a stored ID into the form a consumer prefers ([04](04-entities-and-identifiers.md); [0082](../decisions/0082-source-form-and-the-shared-view.md) §3), with the provider form as the stored one.
- **References to the provider's entity sources are rewritten by IRI** ([0078](../decisions/0078-entity-sources.md) §8). Librarybase's `mhc:Q1` becomes a registry provider's ID where the IRI is a provider's, or the reader's own source ID where the reader declares a source with the same IRI templates; otherwise every statement that uses it is withheld from the reader and counted on its `Special:Providers`. An unpublished source's references never cross.
- **`https://example.wiki/entity/LBQ6` is an alias** of `https://librarybase.org/entity/Q6`, which is canonical, as [0002](../decisions/0002-source-graphs-and-mass-ingest.md) §4 already says for foreign entities.
- **Reconciliation is unchanged.** A Librarybase assertion about `WDQ42` is, on example.wiki, a foreign assertion with an `LB` source chip ([0003](../decisions/0003-statement-ui.md) §6), and example.wiki's local graph wins over it ([0002](../decisions/0002-source-graphs-and-mass-ingest.md) §3). Librarybase's `same-as` and `convert` records are tier-1 links for Librarybase and tier-2 links for everyone else ([04](04-entities-and-identifiers.md) §4.3), ranked where the reading tenant's `reconcile` puts `lb` among its own sources, or, for a promoted provider, where the instance policy puts `LB` (§2.5).
- **Opt-in.** A tenant reads a provider's graph only if it declares it as a source, or, for a promoted provider, lists it in its `providers` list (§2.5). A tenant that has not opted into Librarybase never sees it. Which tenants may name which, and whether a provider may restrict its readers, are the tenancy switches of §4.2.
- **Every public tenant can be referenced.** Its entities' IRIs are their global names; a tenant that reads it names them by its source name or the registry code ([0080](../decisions/0080-tenants-as-entity-sources.md) §7).
- **Leaving the instance changes nothing for referrers.** When a provider tenant moves away (§6), readers on the old instance switch from reading it directly to the Triplespace adapter (§4.4), and `lb:Q6` and `LBQ6` mean what they always meant; a deleted tenant is one that moved away with no destination (§6.6). A source names the provider by issuer code, and a registry code by its entry's `issuer`, so neither depends on where the provider is hosted.

A provider tenant's entities appear in a reading tenant's update stream under the reading tenant's rewriting (§10.5).

### 4.2 Who may read whom; reader lists

*Sources: [0028](../decisions/0028-tenancy-policy.md) §5; [0018](../decisions/0018-tenants.md) §5; [0080](../decisions/0080-tenants-as-entity-sources.md) §5.*

**Who may read whom.** `providers.between_tenants` governs entity sources that name a tenant of the same instance ([0080](../decisions/0080-tenants-as-entity-sources.md) §5). With `operator`, only the farm operator can write such a source, or set `files.share` and `pages.share`; the hosting case, where tenants have no business reading each other unless the operator says so. With `opt-in`, any tenant may name any public tenant of the instance, which is what §4.1 describes. A source naming a tenant on another instance is an ordinary entity source, which no tenancy switch governs.

**Reader lists.** With `providers.reader_lists = on`, a provider tenant may restrict who reads it with a `config` record of kind `provider-readers` in its own `config`: `mode` (`allow` or `deny`) and a list of tenants by **issuer code**, never by slug, since the record travels with the provider and a slug may name another tenant after a move (§1.2), in the shape of [0026](../decisions/0026-sitelinks.md) §3's sitelink lists. A tenant not admitted sees the provider as if it had no code. It is a list, not a new ACL kind, evaluated where the reading tenant's projections open the provider's partition. Reading is anonymous: a reading tenant is the `universe` principal of the provider and sees its public form, so a provider may keep confidential entities, which are simply not part of what it provides, and a private tenant provides nothing ([0056](../decisions/0056-security-model.md) §6, in [09](09-security-and-moderation.md)). Reader lists decide which tenants may read; visibility decides what they read.

### 4.3 Private tenants

*Sources: [0018](../decisions/0018-tenants.md) §5; [0080](../decisions/0080-tenants-as-entity-sources.md) §5.*

A **private tenant**, one whose `tenant` ACL restricts `read` ([0056](../decisions/0056-security-model.md) §3, in [09](09-security-and-moderation.md)), cannot take a code or be read as a source (a source naming one is refused with `ts-source-private`): its partitions are exported as `private` for every purpose but the operator's own backups and a move (§6.2), and nothing of it is read by another tenant. It has no graphs in the shared query store, no public endpoint, no stream and no dump; with `query.isolation = store` it has a query service of its own, answering principals that satisfy its `tenant` ACL (§9.1). Whether a tenant may be private at all is the `security.restrictions` switch (§5.2).

### 4.4 Across instances: the Triplespace adapter

*Sources: [0028](../decisions/0028-tenancy-policy.md) §5; [0080](../decisions/0080-tenants-as-entity-sources.md) §2.*

A provider tenant on another instance, or one that has moved away (§6), is read by a **Triplespace adapter**, `scatter-adapter-triplespace`, in the ingest layer ([0005](../decisions/0005-crate-organization.md) §2, in [22](22-crates-and-stack.md)). It bootstraps from the provider's local-graph source dump ([0022](../decisions/0022-federation.md) §1) and then follows the provider's activity stream ([0020](../decisions/0020-change-feeds.md) §4), filtered to `source = local`, with `Last-Event-ID` as its version cursor, rewriting references to the reader's own entities back to bare IDs and verifying each batch against the provider's checkpoint and key chain unless the provider is registered `trust = stream` ([0022](../decisions/0022-federation.md) §2), writing `put`, `redirect` and `tombstone` records into the reader's `source/{name}` partition for a tenant source, or a `mirror/{provider}` partition for a promoted provider, as any adapter does. For a tenant source it first checks that the founding record at offset 0 of the provider's key chain derives the source's `tenant` code (§1.2), which binds the code to the chain it verifies against. Same-instance reading is direct (§4.1), cross-instance reading is a sync over the stream, and a tenant that leaves the instance is switched from the first to the second with no change in what its readers see.

## 5. The tenancy policy and its presets

*Sources: [0028](../decisions/0028-tenancy-policy.md) §1, §8; [0056](../decisions/0056-security-model.md) §11; [0052](../decisions/0052-page-repositories-and-title-inheritance.md) §9.*

### 5.1 The policy is instance configuration, with three presets

*Sources: [0028](../decisions/0028-tenancy-policy.md) §1; [0056](../decisions/0056-security-model.md) §11; [0082](../decisions/0082-source-form-and-the-shared-view.md) §5; [0108](../decisions/0108-routes-modules-and-tenancy-switches-checked-against-the-running-code.md) §2.*

The **tenancy policy** is a set of switches, each a `config` record of kind `tenancy` in the instance `config` partition ([0015](../decisions/0015-record-format-and-partition-registry.md) §3), keyed `tenancy:{switch}`. Three **presets** ship in `docs/registry/tenancy.toml` and are what `triplespace-cli instance create --tenancy {preset}` writes; every switch can then be changed on its own with `ts-config` at the farm base, except the identity switches, which need `owner` because they are hard to reverse (§3.6). A single-tenant instance is the `isolated` preset and never notices any of this. Under every preset the shared rows of `view` are computed under the instance's policy record (§2.5): a tenant on a farm may narrow what it sees of the shared providers and never reorders them, and `ts-instance-policy` is the refusal whichever preset is in force.

| Switch | Values | `isolated` | `community` | `enterprise` |
|---|---|---|---|---|
| `identity.farm_issuer` | `none`, `optional`, `required` | `none` | `required` | `optional` |
| `identity.required_issuer` | an issuer code, or none: every tenant account must bind to it | none | none | the corporate identity provider |
| `identity.shared_names` | `off`, `on` | `off` | `on` | `on` |
| `identity.auto_link` | `off`, `on` | `off` | `on` | `on` |
| `groups.global` | `none`, `inherited` | `none` | `inherited` | `inherited` |
| `blocks.global` | `ip`, `farm-actor` | `ip` | `farm-actor` | `farm-actor` |
| `providers.between_tenants` | `operator`, `opt-in` | `operator` | `opt-in` | `opt-in` |
| `providers.reader_lists` | `off`, `on` | `off` | `on` | `on` |
| `discussion.cross_tenant` | `off`, `read-only` | `off` | `read-only` | `read-only` |
| `notifications.cross_tenant` | `off`, `home` | `off` | `home` | `home` |
| `config.template` | `none`, `defaults`, `locks` | `none` | `defaults` | `locks` |
| `feeds.farm_wide` | `off`, `global-groups`, `everyone` | `off` | `global-groups` | `everyone` |
| `search.farm_wide` | `off`, `global-groups`, `everyone` | `off` | `off` | `everyone` |
| `filters.global` | `none`, `inherited` ([0030](../decisions/0030-edit-filters.md) §8) | `none` | `inherited` | `inherited` |
| `wikitext.ceiling` | `subset`, `expansion`, `lua`: how much of template expansion and Lua a tenant may turn on ([0042](../decisions/0042-template-expansion-and-parsoid.md) §2) | `lua` | `lua` | `lua` |
| `security.restrictions` | `none`: tenants are public and `read` is restricted by moderation only; `tenant`: a tenant may be private as a whole, and nothing finer; `any`: tenants may also restrict pages, entities, namespaces and sets ([0056](../decisions/0056-security-model.md) §11) | `any` | `none` | `any` |
| `query.isolation` | `dataset`, `store` (§9.1) | `store` | `dataset` | `dataset` |

Every switch that says "farm actor" or "global" requires `identity.farm_issuer` to be at least `optional`; the registry rejects a preset or a record that does not satisfy that. `meta=siteinfo&siprop=triplespace` reports the preset and the switches, so a client and the UI know what exists.

The identity switches are §3.5–3.7, the provider switches §4.2, `config.template` §5.3, `security.restrictions` §5.2, the discussion and notification switches §10.1–10.2; `groups.global`, `blocks.global` and `filters.global` are in [09](09-security-and-moderation.md), `feeds.farm_wide` and `search.farm_wide` ([0028](../decisions/0028-tenancy-policy.md) §9) in [16](16-logs-feeds-and-notifications.md) and [03](03-storage-caches-and-search.md) §11.4, `wikitext.ceiling` in [11](11-rendering-templates-and-modules.md).

**The code is checked against the switch table** ([0108](../decisions/0108-routes-modules-and-tenancy-switches-checked-against-the-running-code.md) §2; [24](24-documentation.md) §11). Every read of a switch goes through the settings snapshot's `switch` or the policy's `get`, which report it to the probe as a `tenancy` line ([22](22-crates-and-stack.md) §4.9); CI fails a run that read a name which is neither a switch `tenancy.toml` lists nor the ceiling of a `bound = "ceiling"` setting, which is a tenancy record keyed by the setting ([23](23-configuration-and-registry.md) §3.1), or that read a switch as a setting. The `tenancy:locked` list is not a switch and is not reported.

### 5.2 `security.restrictions`, and global groups in ACLs

*Sources: [0056](../decisions/0056-security-model.md) §11.*

`isolated` is the hosting preset and the single-tenant default: whoever operates the instance decides. `community` follows the Wikimedia practice that a public wiki has no private pages; a community farm that wants them sets `tenant` or `any`. The switch is reported in `siprop=triplespace` beside the others, and changing it from `any` to `none` is refused while any confidential restriction exists; `tenancy check` lists them.

**Global groups in ACLs.** With `groups.global = inherited`, an ACL may name a global group. Group names are one namespace on a farm: a tenant cannot create a group with a global group's name, and a global group cannot take a name any tenant uses, which `tenancy check` verifies as it does account names. A hosting instance has no global groups, so there is no group that reads every tenant; a community farm's `steward` reads a private tenant only where that tenant's ACL names it, and an enterprise's `platform-admin` likewise. The read-everything role, where an organisation wants one, is a decision each tenant's ACL makes, or a locked template makes for it (§5.3).

### 5.3 Shared machinery: templates and locks

*Sources: [0028](../decisions/0028-tenancy-policy.md) §8; [0052](../decisions/0052-page-repositories-and-title-inheritance.md) §9; [0085](../decisions/0085-settings-and-preferences.md) §2.1.*

With `config.template = defaults`, the instance `config` may hold records of kind `template`, keyed `template:{kind}:{code}`, each holding a tenant-config record (namespaces, groups, `thread-status`, `site` settings, `view-pin`, and any other tenant kind of [0015](../decisions/0015-record-format-and-partition-registry.md) §3) that `tenant create` writes into a new tenant's `config`, except a `site` template, which is not written: it is the instance's **default** for that setting, read whenever a tenant without a record of its own resolves the setting, so changing it reaches every such tenant at once ([0085](../decisions/0085-settings-and-preferences.md) §2.1; [23](23-configuration-and-registry.md) §3.1). A tenant may then change them. With `locks`, the instance also holds `tenancy:locked`, a list of `{kind}:{code}` keys; a tenant `config` record for a locked key is refused with `ts-locked`, and changing a locked template re-writes it into every tenant. The instance sitelink deny list ([0026](../decisions/0026-sitelinks.md) §3) is the one such rule every preset has; templates and locks generalise it to any setting an enterprise wants uniform.

**Template records are instance acts** (§8.1, §8.6): under `defaults` they are **provisions**, which the tenant may replace, except `site` templates, which are evaluated defaults and write nothing into the tenant; under `locks` they are **prerogatives**, and `ts-locked` is a case of `ts-prerogative`.

An instance-scope `page-repo` ([0052](../decisions/0052-page-repositories-and-title-inheritance.md), in [13](13-mirrored-pages.md)) is shared machinery under `config.template`: provisioned under `defaults`, locked under `locks`, as file repositories are. The rest of [0052](../decisions/0052-page-repositories-and-title-inheritance.md) §9, the permissions, is in [09](09-security-and-moderation.md).

### 5.4 Operator rules every preset has

*Sources: [0028](../decisions/0028-tenancy-policy.md) §8.*

File takedowns and expunges are a second operator rule every preset has, beside the sitelink deny list: they apply to every tenant, no tenant can override them, and they are made through the primary tenant or a global group ([0039](../decisions/0039-files-and-media.md) §10, in [12](12-files-and-media.md)).

## 6. Aliases, moving, leaving, joining and deleting a tenant

*Sources: [0018](../decisions/0018-tenants.md) §9, §10; [0028](../decisions/0028-tenancy-policy.md) §5, §10; [0040](../decisions/0040-instance-prerogatives.md) §8; [0024](../decisions/0024-subsidiary-accounts.md) §7.*

### 6.1 Aliases

*Sources: [0018](../decisions/0018-tenants.md) §9; [0079](../decisions/0079-derived-issuer-codes.md) §3.*

When a tenant, provider or issuer changes its base URI, the change is an `alias` record in the instance `config`, keyed by the old host and carrying the new base and the date. Its effects:

- Projections emit every IRI from the current template; nothing is rewritten in the log.
- The metadata graph carries one triple per alias, `<{old base}/> dcterms:isReplacedBy <{new base}/>`, using the term [0001](../decisions/0001-revision-metadata-rdf.md) §6 reserved. Consumers holding old dumps rewrite prefixes; nothing is emitted per actor or per entity.
- The old host serves redirects for as long as anyone controls it.

So `domains.wikibase.cloud` becoming `internetdomains.wiki` is one record and one triple, every entity IRI ever emitted stays resolvable, and no actor key changes, since actor keys carry the issuer code, not the host or the slug.

### 6.2 Moving a tenant: what moves

*Sources: [0018](../decisions/0018-tenants.md) §10; [0040](../decisions/0040-instance-prerogatives.md) §8, A15; [0024](../decisions/0024-subsidiary-accounts.md) §7; [0085](../decisions/0085-settings-and-preferences.md) §2.3; [0089](../decisions/0089-the-auth-host-and-instance-logins.md) §14; [0103](../decisions/0103-export-transfer-and-backup.md) §3; [0124](../decisions/0124-hybrid-sealing.md) §3.*

The tenant's six partitions (§2.1), and the mirror partition of each of its entity sources, `source/{name}` ([0078](../decisions/0078-entity-sources.md) §4), as a **transfer** ([01](01-log-and-records.md) §8), except `accounts`, which is private and never transferred as records ([0007](../decisions/0007-actor-identity.md) §8): every present part in full, hidden, suppressed and restricted ones included, and every file version the partitions reference (`--blobs include`). **The transfer is sealed whole** to the encryption key the receiving instance supplies for the move ([07](07-actors-and-accounts.md) §8.5), the partitions, their blobs and every extract below, not the private extract alone, since it holds what the instance shows no anonymous reader; until the move completes, any copy of it is held as a backup is ([20](20-web-tier.md) §5.3) ([0103](../decisions/0103-export-transfer-and-backup.md) §3). It is sealed as a backup's sealed sections are ([01](01-log-and-records.md) §8.2): encrypted in chunks under a data key of its own, and that key sealed to the move's key, a hybrid sealing key, with a context naming the move ([01](01-log-and-records.md) §8.6; [0124](../decisions/0124-hybrid-sealing.md) §3). One sealing serves backups and transfers, so the private extract needs no scheme of its own. The bundle carries the tenant's IDs (in headers), its surrogates ([0009](../decisions/0009-keyed-entity-types-and-domain.md) §7), its actors, memberships and blocks, its configuration and its key chain. Three extracts and a digest go with it:

- the **retention extract**, every record in the instance's `mirror/*` and `log/{provider}` partitions keyed to an entity the tenant has set `retain` on, including backfilled upstream revisions, which [0002](../decisions/0002-source-graphs-and-mass-ingest.md) §5 warns may be unrecoverable later;
- the **binding digest**, an HMAC of each external (issuer, subject) of the login bound to each account in the tenant's `accounts`, listed under the account, keyed with a secret passed operator to operator, so the receiving instance learns nothing until a subject logs in; the accounts' `(login, n)` bindings mean nothing on another instance and are not carried;
- on a cooperative move, the **private extract**, every account's user data bundle sealed to a key the receiving instance supplies and applied only when the account is reclaimed ([0027](../decisions/0027-preferences-and-portability.md) §4, in [07](07-actors-and-accounts.md));
- and the **authority extract**, every authority record the bundle's instance attestations cite, with an inclusion proof against a signed checkpoint of the authority's partition. Each is carried with its attestation part withheld (`[null, leaf]`, as an erased part is stored under [0015](../decisions/0015-record-format-and-partition-registry.md) §1), so that the operator's identity does not leave the instance while the record still verifies; content and comment are withheld too where the act's kind makes them confidential (a `confidential` takedown, an expunge's hash, [0039](../decisions/0039-files-and-media.md) §10). This is the same arrangement as the retention extract: what the tenant's history depends on travels with it. Every bundle of a tenant carries this extract, not a transfer's alone, and a public export's shows less of it (01 §8.5; [0040](../decisions/0040-instance-prerogatives.md) A15).

A setting the tenant inherited from its old instance's defaults travels as no record: it takes the new instance's default, and only values the tenant set itself move ([0085](../decisions/0085-settings-and-preferences.md) §2.3; [23](23-configuration-and-registry.md) §3.1). Prerogatives of the old instance stop binding once the tenant is registered elsewhere; they stay in history, verifiable through the old key (§8.7). Subsidiary API keys do not travel, since nothing private does; the operator relation travels in the actor records, and the operator reissues keys after reclaiming their own account (§10.3). Views, indexes and caches are rebuilt on arrival.

### 6.3 Procedure

*Sources: [0018](../decisions/0018-tenants.md) §10; [0079](../decisions/0079-derived-issuer-codes.md) §3, §5; [0080](../decisions/0080-tenants-as-entity-sources.md) §2; [0081](../decisions/0081-recovery-keys-and-continuations.md) §3; [0086](../decisions/0086-theming.md) §1; [0103](../decisions/0103-export-transfer-and-backup.md) §7; [0111](../decisions/0111-creating-a-tenant-by-request.md) §10, A4.*

**Cooperatively.** An operator of the old instance files a request to freeze the tenant (§1.4), and the provisioner freezes it read-only ([0111](../decisions/0111-creating-a-tenant-by-request.md) §10); the export that begins the move writes the final checkpoint, since a tenant frozen and never moved needs none ([0111](../decisions/0111-creating-a-tenant-by-request.md) A3). A frozen tenant is refused writes by the database itself: freezing puts a row-level trigger on each of the tenant's record tables that refuses every insert with SQLSTATE `TSFRZ`, so nothing that writes, the server, the ingester, a job or a process with the role's login, can append to it, and unfreezing removes the trigger. The one record it lets through is a `key:` record in the tenant's `config`: a rotation of the instance key gives every tenant its copy in one transaction (§2.4), so a frozen tenant that refused it would keep the whole instance on a key it must leave ([0111](../decisions/0111-creating-a-tenant-by-request.md) A4) ([0018](../decisions/0018-tenants.md) A39; [03](03-storage-caches-and-search.md) §1.2). The server answers such a write as MediaWiki answers one to a wiki in read-only mode, `readonly`, and `meta=siteinfo` reports `readonly`; `Special:Tenants` shows the tenant as frozen. An operator unfreezes it by filing a request the same way. The tenant's status, `active`, `frozen` or `deleted`, is a field of its `tenant:` record in the instance `config`, which the provisioner writes, with the request as its authority, in the same transaction as the trigger ([0111](../decisions/0111-creating-a-tenant-by-request.md) A3). The new instance supplies its public key, and the old instance appends a `key:` rotation record to the tenant's key chain naming the new key and the final checkpoint, signed by the old key as [0006](../decisions/0006-log-integrity-and-erasure.md) §6 rotation is. The new instance runs `verify` on the bundle, registers the six partitions under their existing IDs, replays projections and rebuilds search, re-appends the retention extract as a job with `pav:retrievedFrom` naming the old instance, and maps the tenant's `providers` list onto its own mirrors, which is trivial because provider slugs come from the same registry. `verify` recomputes the tenant's issuer code from the founding record in the bundle and checks that the actor keys of the tenant's own actors use it (§1.2). The tenant is registered under that code and a slug of the new instance's choosing, its old one if free; nothing in the bundle changes when it is not. A palette or type set of the tenant's whose name the registry or the new instance uses is **keyed** with the tenant's slug there, `foo` becoming `foo~librarybase`, with every setting, `extends` and preference that names it, as a provision whose authority is a job record in the instance `log` listing the renames (§8.6; [19](19-site-ui.md) §5.9); preferences that arrive later with a reclaimed account (§6.4) are mapped through the same renames. A name never refuses the move. DNS moves, or an alias record is written (§6.1). If the tenant is read by other tenants, its readers on the old instance switch from reading it directly to the adapter (§4.4), and readers on the instance it joins switch the other way, freezing their `source/{name}` partitions; what they show does not change ([0080](../decisions/0080-tenants-as-entity-sources.md) §2).

**Non-cooperatively**, when the old instance has gone or refuses, the bundle comes from backups or from the old instance's public exports, and the new instance appends a **continuation** instead of a rotation (§6.8): `recovered` if the tenant's recovery keys sign it, `unauthorized` if not. Reclaiming is manual.

**What a continuation carries depends on its mode** ([0103](../decisions/0103-export-transfer-and-backup.md) §7). From a backup, only the tenant's own partitions are taken: never `private`, never another tenant's, whoever hands the backup over. An `unauthorized` continuation carries the export scope ([01](01-log-and-records.md) §8), the visible form only. A `recovered` one may also carry the tenant's read-restricted and hidden parts, which belong to its community, whose recovery-key holders authorized the move; the new instance holds them sealed and loads them only once the set's delay has passed without a cancellation (§6.8). Suppressed and confidential parts never travel this way: suppression protects third parties, whose protection does not depend on who holds the tenant's keys, and they arrive as their commitments.

**The primary tenant cannot leave.** It cannot be frozen for a move, moved or deleted until the primary role has been transferred to another tenant (`ts-primary-tenant`, §7.6).

### 6.4 Account reclaiming

*Sources: [0018](../decisions/0018-tenants.md) §10; [0088](../decisions/0088-external-identity-providers.md) §8; [0089](../decisions/0089-the-auth-host-and-instance-logins.md) §14.*

Bindings do not travel, so a user proves on the new instance that they are `librarybase:42` in one of three ways: by logging in on the new instance with a login that holds one of the account's identities in the binding digest, which binds the account to that login; by the old instance vouching, acting as an identity provider for a grace period; or by a bureaucrat recording a manual reclaim as a `reclaim/reclaim` log event, which is MediaWiki's practice of confirming identity on the home wiki. An account never reclaimed keeps its name and its history and cannot log in.

**An adopted MediaWiki wiki vouches through an issuer** that reaches its users, while the tenant's `reclaim.vouching` names it: a login the source confirms as its user `n` reclaims `{code}:{n}` ([07](07-actors-and-accounts.md) §2.5). Every reclaim, vouched or manual, writes a public `scatter:v0/reclaim` record in the tenant's `log` beside the private binding, with `method` `vouched` or `manual`; that record, not the binding, is what `reclaim/reclaim` projects from.

### 6.5 Leaving and joining a farm

*Sources: [0028](../decisions/0028-tenancy-policy.md) §10; [0040](../decisions/0040-instance-prerogatives.md) §8.*

When a tenant **leaves** a farm with farm identity, its accounts keep their names and their public links, which now point at farm accounts on another instance: the farm account IRI `{farm base}/instance/user/{id}` ([0046](../decisions/0046-primary-tenant.md) §7) still resolves, and the link is what [0007](../decisions/0007-actor-identity.md) §7 calls a foreign account link. Global groups and global blocks stop applying the moment the tenant is registered elsewhere, as the old instance's prerogatives stop binding (§8.7). Bindings do not travel and reclaiming proceeds as in §6.4; the farm may act as the vouching identity provider, which is the natural case.

When a tenant **joins** a farm with shared names, its accounts are checked against the farm's name registry (§3.6). Colliding names are renamed by the joining tenant's bureaucrats, or the person proves both are theirs and they are linked. Only then is the tenant's identity switched on.

### 6.6 Deleting a tenant

*Sources: [0028](../decisions/0028-tenancy-policy.md) §5; [0018](../decisions/0018-tenants.md) §5; [0111](../decisions/0111-creating-a-tenant-by-request.md) §10, A5, A6, A7, A8, A9, A10; [0039](../decisions/0039-files-and-media.md) A26, A29.*

An operator deletes a tenant by filing a request, which the provisioner carries out as it does a tenant request (§1.4; [0111](../decisions/0111-creating-a-tenant-by-request.md) §10). Deleting a tenant is the same as moving one away without a destination: its partitions are frozen, retained read-only for a grace period, the instance setting `tenants.delete_grace_days` (default 90 days; [0028](../decisions/0028-tenancy-policy.md) A26; [23](23-configuration-and-registry.md)), its providers switch nothing (there is no new home), and its former referrers see its entities as they would see an upstream that has gone silent: the last mirrored state, with the identity line saying the provider is gone. An operator may cancel the deletion for as long as the tenant is not erased, by filing a request to undelete it, which makes the tenant active again; the end of the grace period is in its `tenant:` record and on `Special:Tenants`. After the grace period the provisioner erases the tenant, which the registry tells it of and the tenant's last record in the log confirms ([0111](../decisions/0111-creating-a-tenant-by-request.md) A7), an instance prerogative whose authority is a `tenant/erase` record it appends to the instance `log` (§8.6): every row the tenant has in `view`, `ops` and `private` is deleted, the rows keyed by its blob scope included, and the scope's bytes are left to the blob worker, which deletes the scope whole once nothing names it ([12](12-files-and-media.md) §5.3; [0039](../decisions/0039-files-and-media.md) A26) and is told to by a row of `ops.blob_delete` where the tenant may have stored anything ([0039](../decisions/0039-files-and-media.md) A29), and its record tables, sequences and checkpoints are dropped, so that the tenant's packed-storage domain and its child table go with them (§9.2), by a fourth function owned by the database owner, `log.drop_tenant_storage` ([03](03-storage-caches-and-search.md) §1.2). No `erase` records are written over the partitions first, since dropping them removes those records too; the `tenant/erase` record is what remains, and the `tenant:` record's status becomes `erased`, which takes the tenant off every list ([0111](../decisions/0111-creating-a-tenant-by-request.md) A3). The primary tenant cannot be deleted until the primary role has been transferred (`ts-primary-tenant`, §7.6).

**A deletion can be cancelled until the tenant is erased** ([0111](../decisions/0111-creating-a-tenant-by-request.md) A9, A10). The provisioner erases a tenant at its first look after the grace period, so nobody should count on more time than that. But it may come late, where it was stopped or where a transaction had the log open, and a tenant that is still there can still be kept: a request to cancel its deletion is carried out whether it was filed before the grace period ended or after. While such a request waits, the tenant is not erased. The provisioner looks for one again in the unit of work that erases, where it holds the log that requests are filed in: one filed before that is found, and the erasure is left; one filed after it finds the tenant erased and is refused with `ts-tenant-state`. An erasure that is put off, for this or for any other reason, has deleted nothing.

**Its accounts' private data goes with it** ([0111](../decisions/0111-creating-a-tenant-by-request.md) A8). The rows that are an account's are found by the issuer code that its key begins with, which is the tenant's and is never given to another (§1.2): API keys, watchlists, preferences, the inbox, the passwords and addresses of a time before logins, sessions and bindings to a login. Those that say the tenant alone, such as a counted sign-in attempt, are found by its slug, and what an account of another tenant or of the farm has of one of its records, such as a notification, by the partition of that record, which is gone. The registry `private-tables.toml` says for every table of `private` how the erasure reaches it, so that one added later is not forgotten ([03](03-storage-caches-and-search.md) §9.9). What is not the tenant's stays: another tenant's accounts and the farm's, whose codes are their own, and a **login**, with its password, its addresses and its sign-in methods, which is the instance's and may be used on other wikis; whoever holds it deletes it ([07](07-actors-and-accounts.md) §2.8). So do the hashes of released names, which say neither whose a name was nor on which wiki.

**What is written while the tenant is erased goes as well.** The server answers for the tenant until the registry says that it is erased, and a request that began before then has no time it must end by. So the provisioner deletes these rows three seconds after the registry says it: of what the tenant had, and of what was written by every request that had ended by then, nothing is left. It deletes none before the erasure is recorded, since they go on another connection, and an erasure that was then put off would leave a tenant that can still be kept without them ([0111](../decisions/0111-creating-a-tenant-by-request.md) A10). What a longer request writes goes at the provisioner's next look, at least once a minute, for an hour after the erasure; where the provisioner is run from a timer (`--once`), its next run is that look. What is left all the same, by a request longer than that, by an erasure of an earlier version or by a backup that still held such rows, is deleted each time the provisioner starts, by `triplespace migrate`, and by a restore before anything is served from it ([03](03-storage-caches-and-search.md) §6.1), for every tenant that the log says is erased. A later tenant with the slug loses nothing by this, since what says an account goes by the issuer code, and what says the slug alone goes only while no tenant has the slug. Once one has, a row that says the slug alone is taken for its own, also in the rare case that a request to the erased tenant wrote it after the new one was made. Where this deletion fails, the provisioner or `triplespace migrate` says so and goes on, since the erasure is recorded and the migrations are applied; the next one takes the rows.

**Without the accounts service's login** (§1.4) the provisioner may not delete these rows. An erasure then waits, and so does a request for a tenant that has a slug used before, whose rows have to be gone first, or that names an owner login source, which is a row of `private`. The provisioner says so each time it looks, and carries out everything else.

**The address stays used, and nothing of the erased wiki reaches the next** ([0111](../decisions/0111-creating-a-tenant-by-request.md) A6, A7). The slug and the host are not free once a tenant is erased: a new wiki has either only by a declared new use (§1.1), and has the slug only once the erased wiki's files are gone (§1.4). A request that was being answered as the tenant was erased may have written rows under the slug after they were deleted, so the unit of work that makes the new tenant deletes what stands under the slug in `view`, `ops` and `private` again. It also begins the tenant's visibility epoch at the clock, as a restore does, so that no cache key and no validator of the erased wiki is one of the new wiki's ([03](03-storage-caches-and-search.md) §12.1); has every server drop what its memory holds of the slug; and queues the purge of everything a proxy holds of the earlier wiki, which it keeps by the host ([03](03-storage-caches-and-search.md) §9.6). The erased wiki's dumps are withdrawn ([09](09-security-and-moderation.md) §9.7), and an offer of the primary role that was made to it is no offer to the new wiki (§7.5). The names that its accounts released are not reserved on the new wiki, whose accounts have names of their own ([19](19-site-ui.md) §2.3; [0111](../decisions/0111-creating-a-tenant-by-request.md) A8).

**The other wikis are not held up** ([0111](../decisions/0111-creating-a-tenant-by-request.md) A5). Dropping a record table takes the whole log from every reader and writer, and Postgres waits for that until no transaction has the log open. So the tables are dropped last, after the rows that take time, and the provisioner waits at most two seconds: where a transaction has the log open for longer, as a backup does, it says so, does nothing, and tries again at its next look, within a minute. Unfreezing a tenant, and deleting one that is already frozen, wait no longer than that for whoever reads the tenant's own tables. Freezing one waits only for the tenant's own writers, for as long as they take, and no reader waits for it.

### 6.7 Rehosting an instance

*Sources: [0013](../decisions/0013-postgres-storage.md) §4; [0018](../decisions/0018-tenants.md) §10; [0103](../decisions/0103-export-transfer-and-backup.md) §4, A24, A25.*

Rehosting an instance whole is a backup restored by the binary, `triplespace export --scope backup` then `triplespace restore` ([01](01-log-and-records.md) §8.2; [0103](../decisions/0103-export-transfer-and-backup.md) A2, A9), or a Postgres restore plus the rejects files. No ID, key or attestation changes, and a change of farm base is an alias (§6.1). Rehosting is a **backup** restored ([01](01-log-and-records.md) §8): everything travels, `private` included, under the custody rules of [20](20-web-tier.md) §5.3, and no export policy limits it ([0103](../decisions/0103-export-transfer-and-backup.md) §4). `triplespace verify` on the backup, wherever it was copied to, says without a database whether a restore would find all of it there ([01](01-log-and-records.md) §8.3; [0103](../decisions/0103-export-transfer-and-backup.md) A24). On a single-tenant instance, moving the only tenant is rehosting the instance, and deleting it is decommissioning the instance (§7.6).

**The restore takes the data, and the binary gives the roles and grants** ([0013](../decisions/0013-postgres-storage.md) A97; [03](03-storage-caches-and-search.md) §1.2). The roles `triplespace-db` makes are the server's, not the database's, so a dump does not carry them. The procedure is:

```sh
pg_dump -Fc -f instance.dump "$OLD_DATABASE_URL"
pg_restore --no-owner --no-privileges -d "$NEW_DATABASE_URL" instance.dump
triplespace migrate --database "$NEW_DATABASE_URL"
```

`triplespace migrate` applies nothing on a database the same binary wrote, and creates the roles the new server lacks and gives every grant that is missing, which is all of them here. On a server without the roles, `pg_restore` reports two errors even so: `log.record`'s two row-level security policies name the roles, and `migrate` creates them ([03](03-storage-caches-and-search.md) §1.2; [0013](../decisions/0013-postgres-storage.md) A98). A restore that keeps the dump's privileges also works once `migrate` has run, but reports an error for each grant to a role the server did not yet have.

**A copy that Postgres makes runs no restore** ([0103](../decisions/0103-export-transfer-and-backup.md) A25). A database from `pg_restore`, from a base backup or from a recovery to a point in time has the epochs and IDs the old one had at that moment ([01](01-log-and-records.md) §8.2), and counts on from them. After a move that stopped the old instance first, nothing is given twice. Where the old one ran on, or the copy lacks its last transactions, a cursor of an update stream that the old one gave after that moment can pass as current on the copy until the stream's next epoch, and the two name their entries in Valkey alike. Such a copy is therefore given a Valkey of its own, or an empty one, and its streams are begun again by turning `updates.enabled` off and, after a minute, on. Whatever epoch either begins after the copy was made is its own, being numbered by the clock.

### 6.8 Recovery keys and continuations

*Sources: [0081](../decisions/0081-recovery-keys-and-continuations.md) §1, §3, §4; [0125](../decisions/0125-hybrid-signatures.md) §4.*

**A tenant's community may hold recovery keys, which no host ever sees.** A `config` record of kind `recovery-key` in the tenant's `config` holds one or more public keys, each with its algorithm, a `threshold` `k` (default 1) and a `delay` (default 72 hours, at least 24), with the **recovery signatures** that authorize it ([01](01-log-and-records.md) §3.3, tag `0x07`). **A recovery key is hybrid,** `ed25519+ml-dsa-44` ([01](01-log-and-records.md) §3.4), and a set that lists a key of another algorithm is refused ([0125](../decisions/0125-hybrid-signatures.md) §4): a recovery key is kept for years, signs rarely, and is what lets a community leave a host, so it is the key a forger would most want and the one least burdened by a larger signature; and none exists yet, so there is no classical recovery key to carry. A recovery signature is `{key, alg, sig}`, as an attestation's is. Registering the first set is an act of `owner` and carries a signature by every listed key. Replacing the set, including its threshold or delay, carries signatures by `k` keys of the current set and by every new key. Removing it carries `k` signatures of the current set. A record without them is refused with `ts-recovery-signature`, and `verify` ignores one. A host can append records under any account but cannot forge these, so once a set is registered no host can change it. Keys are generated off the instance by `triplespace-cli recovery-key generate`, which makes a hybrid key.

**A move the old instance does not sign is a continuation.** The new instance B appends a `config` record of kind `continuation`, code `continuation:{n}`, holding:

- `from`: for each partition, the old instance A's last signed checkpoint, verbatim with any witness cosignatures;
- `tail`: for each partition, the offset range after that checkpoint, which only B attests;
- `key`: B's instance key, now the current key of the tenant's chain;
- `origin_host`: B's host for the new origin lines (§2.1);
- `mode`: `recovered` if its recovery signatures meet the threshold of the set in force at `from`, otherwise `unauthorized`;
- `signatures`: any recovery signatures.

B's instance attestation signs it ([0040](../decisions/0040-instance-prerogatives.md) §3), with B's import job as authority. That one signature per partition, over A's own roots, is the batch re-signing; no record is re-signed and A's checkpoint signatures stay verifiable. The tail verifies structurally against A's tree but is attested by B alone. B must continue from the latest A checkpoint it can obtain, from the bundle, from A's still-served checkpoints or from a witness. Continuing from an older one is a fork, which `verify` and readers report as such. `triplespace-cli tenant import --continue` writes the draft, which names B's key and host. Holders sign it on their own machines with `triplespace-cli recovery sign`, and the import appends it once the threshold is met. A cooperative move may also carry recovery signatures but does not need them.

**A recovered continuation waits.** B serves the tenant at once. But readers on other instances act on a `recovered` continuation only after the set's `delay` has passed since its first witnessed checkpoint, or since its own time if the tenant has no witnesses ([01](01-log-and-records.md) §4.3). Within the delay, a `continuation-cancel:{n}` record signed by `k` keys of the authorizing set voids it, whichever instance appends it. The old host's key can neither cancel nor contest it: leaving a host without its consent is what recovery keys are for.

### 6.9 Leaving for MediaWiki

*Sources: [0130](../decisions/0130-leaving-for-mediawiki.md) §1, §5, A1.*

**A tenant can be written whole as a MediaWiki dump that a stock MediaWiki with Wikibase imports**, so that a wiki is not lost if Triplespace is. `triplespace mediawiki-dump --tenant {slug} --out {directory}` reads the database, or a replica of it, in one snapshot, and needs no server. It writes every document page, talk page and local entity with full history, as `Special:Export` writes a revision ([21](21-special-pages.md) §4.2) but with no limit on pages or revisions, and with what only Triplespace has written as something MediaWiki or Wikibase has (§6.10). The new wiki is taken to have the MediaWiki extensions whose content the tenant uses; the dump names them. It is not a transfer (§6.2) or a backup (§6.7): what it changes cannot be changed back, and it proves nothing about the log.

The directory holds:

- **`pages.xml`**: what anyone may read. Parts hidden from the public are written as MediaWiki writes revision-deleted content.
- **`restricted.xml`**, only where `--reader` names an account: what that account may read and the public may not. Of a page or an entity that `pages.xml` holds, it has the revisions that file left out or wrote with a part hidden that the account may read, such as the name of a hidden account, and no other: imported after `pages.xml`, they join the page's history beside the revision-deleted ones (0130 A1). A part hidden by `action=revisiondelete` is written hidden in both files, since no read gives one of a live revision to anyone ([0126](../decisions/0126-every-store-says-how-erasure-and-hiding-reach-it.md) Q16). A talk page is written whole in one file or the other. It is a file of its own because MediaWiki has no restriction on reading a page: once imported, it is as public as the wiki. A tenant the public may not read ([0018](../decisions/0018-tenants.md); §4.3) is refused without `--reader`, and is written wholly here with it.
- **`LocalSettings.triplespace.php`**: the site's Project namespace, and each namespace that holds pages and that neither MediaWiki nor an extension defines, with its number, name and case, those of other wikis' entities (§6.10) included. Without them the importer puts `Table:Journals` in the main namespace.
- **`after-import.sql`**: Wikibase's ID counters, set to the last item and property ID the tenant has given out. An import leaves them at 1, and the first item made afterwards would be refused as `Q1`.
- **`stand-ins.tsv`**: the local ID each other wiki's entity was given (§6.10).
- **`manifest.json`**: what was written, under which content model and as which; the extensions needed; and how many of what was left out.

**Nothing is left out silently.** Not carried, and counted: deleted pages and entities, what the reader may not read, files' bytes, corrections of another wiki's statements (a rank, a suppression: the statement is not on the new wiki to be corrected), and an entity whose local state is not composed. Not carried at all: accounts beyond the names of authors, preferences, watchlists, protections and other ACLs, blocks and logs ([0130](../decisions/0130-leaving-for-mediawiki.md) Q3–Q5). The steps are in the guide [Leaving for MediaWiki](../guides/leaving-for-mediawiki.md).

### 6.10 What only Triplespace has, in MediaWiki

*Sources: [0130](../decisions/0130-leaving-for-mediawiki.md) §2, §3, §4, §8.*

**Every content model that no MediaWiki extension provides names the core model its content is written as**, in `mediawiki` in [`content-models.toml`](../registry/content-models.toml): `text` for a source text (`markdown`, `yaml`), `json` for a definition (tables, boards, scopes, sprints, queries) and for a keyed entity, `wikitext` for a discussion. A model without one does not pass the registry's test. A model of MediaWiki's or of an extension's (`Scribunto`, `sanitized-css`, `wikibase-lexeme`) is written as itself.

- **A talk page is wikitext**, the rendering `prop=revisions` gives ([10](10-pages-and-content-models.md) §4.3), with a revision for each revision of its threads, by whoever made that one. A thread that no exported talk page has is a page of its own.
- **A keyed entity is a page of JSON** at its title, `Domain:example.org`, holding its canonical JSON, statements included. In a statement it is its key, a string, and a property of its data type (`wikibase-domain`, `-keyword`, `-notation`, `-remote`) is an `external-id`.
- **A lexeme, form or sense named as a value is its URL**, and a property of those types a `url`, since every one is another wiki's until local lexemes are built ([0066](../decisions/0066-lexemes.md)).
- **A data type an extension provides** (`edtf`, `localMedia`, `math`, `musical-notation`) is written as itself.

**Another wiki's entity becomes a stand-in**, since stock Wikibase has no ID for one and refuses an item whole over one foreign property. Each foreign item or property that the tenant's local graph names, as a property, a value or a badge, or makes statements about, is written as a local entity, and is named by that ID wherever it stood. A stand-in holds:

- the tenant's own statements about it, with their history and their GUIDs;
- the labels, descriptions and aliases it was last known by here, or its Triplespace ID as a label where none are known, and for a property its data type;
- a statement of a property made for the purpose, *stands for (Triplespace export)*, `P1000000000`, with its URL (`http://www.wikidata.org/entity/Q42`).

The last two come in one revision at the end, by `Triplespace export`, so that no editor is given words that are not theirs. Another wiki's own statements are not copied: they are that wiki's, and still there.

**Each Wikibase has a range of numbers of its own, and its entities keep their numbers in it.** `WDQ42` is `Q1000000042` and `WDP31` is `P1000000031`, in every export of every tenant. The tenant's own numbering is untouched, and goes on below the ranges on the new wiki; and two exports made apart name one entity by one ID. A Wikibase item or property number has room up to 2,147,483,647:

| Numbers from | Kept for |
|---|---|
| 1 | The tenant's own items and properties; an export of a tenant that has given out 1,000,000,000 is refused |
| 1,000,000,000 | Wikidata |
| 1,400,000,000 | Librarybase |
| 1,450,000,000 | Internet Domains Wikibase |
| 1,500,000,000 | OpenStreetMap Wiki data items |
| 1,600,000,000 | Statements on the tenant's pages (below) |
| 1,900,000,000 | Everything else: a provider whose IDs are not item or property numbers (`OAW2741809807`), a tenant's entity sources, and a number too large for its range. A digest of the ID picks the number |

A range is never moved. A Wikibase that joins the provider registry is given one, or a test fails. In the last range two entities can pick one number: within an export the later takes the next that is free, and two exports made apart could then disagree, which the first four ranges rule out.

**Each other wiki also has a namespace, where its entities have their own IDs.** `Wikidata entity:Q42` is a page that redirects to `Item:Q1000000042`. It is a namespace of redirects because Wikibase keeps every item in one namespace: it refuses an item in a second, and its importer then leaves the page out and still reports success. Provider number *n* has namespace 20000 + 2*n*. Only a whole tenant's dump has these pages, since its settings file names the namespaces (§6.9).

**A page's statements will go the same way** ([0038](../decisions/0038-page-metadata-and-categories.md) §1), once Triplespace has them to export: an item for each page that carries statements, numbered 1,600,000,000 plus the page's ID, and a namespace in which the page's title leads to it. WikibaseMediaInfo, the one extension that attaches statements to a page, does so for File pages alone, and names an entity by the page's ID, which an import does not keep ([0130](../decisions/0130-leaving-for-mediawiki.md) Q1).

## 7. The primary tenant

*Sources: [0046](../decisions/0046-primary-tenant.md) §1–6; [0018](../decisions/0018-tenants.md) §1, §10.*

### 7.1 The primary tenant is where the instance's operators have their accounts

*Sources: [0046](../decisions/0046-primary-tenant.md) §1; [0018](../decisions/0018-tenants.md) §1.*

**The primary tenant is the tenant whose accounts operate the instance.** An instance has exactly one at every point in its log (§7.2). The role is about identity: it says whose accounts may exercise instance rights, and whose actors may attest records the instance holds on its own behalf. It is **not a storage location** for instance records (§7.4), and it gives **no authority over other tenants' data** beyond what instance rights already give, exercised through instance acts (§8).

What the role carries:

| | |
|---|---|
| **Instance rights** | Evaluated on the primary tenant, or through a global group at the farm base ([0028](../decisions/0028-tenancy-policy.md) §3); held on any other tenant they grant nothing at instance scope ([0046](../decisions/0046-primary-tenant.md) §8, [0040](../decisions/0040-instance-prerogatives.md) §9, in [09](09-security-and-moderation.md)) |
| **Attestation of instance records** | Records in instance partitions that are not an upstream's or a farm account's are attested by actors of the primary tenant (§7.4), including the authority records of instance acts (§8.4) |
| **The instance's owners** | `owner` on the primary tenant is the instance's `owner`: the group that holds `ts-keys` and `ts-primary`. `owner` on any other tenant is that wiki's owner, whose `all_permissions` include instance rights that grant it nothing there |
| **The instance's bots** | Instance jobs (mirror syncs, provider backfills) run as subsidiaries of primary-tenant accounts ([0024](../decisions/0024-subsidiary-accounts.md) §1; §7.5) |
| **Bootstrap** | `triplespace-cli instance create` creates the instance key, the primary tenant, its `owner` and its sync subsidiaries ([0016](../decisions/0016-permissions-and-access-control.md) §3) |
| **Defaults** | The operator actor's display name defaults to the primary tenant's site name (§8.2); on a single-tenant instance the farm base is the primary tenant's base (§1.1) |

What it does not carry: the primary tenant's records are not instance records; its blocks, ACLs and groups apply to its own accounts and content only; it is a guest under §8.1, so an instance act on it is attested by the instance like any other; farm accounts, global groups and global blocks live in the farm partitions, not in it ([0028](../decisions/0028-tenancy-policy.md) §2–4); and it needs no provider code.

**"An actor of the primary tenant" means primary when the record was appended.** Evaluating an instance right, and verifying the attestation of an authority record (§8.4, §8.7), look up which tenant held the role at that record's offset in the instance `config` (§7.2). A record attested by an operator of a former primary tenant stays valid.

**On the primary tenant, its groups are the instance's groups for instance rights.** Whoever holds an instance right there exercises it across the farm: a primary-tenant `bureaucrat` approves OAuth consumers, as Meta's OAuth administrators do for Wikimedia. A farm whose primary tenant is a community wiki either confines instance rights to `owner` there, by its own group records, or uses an operations tenant (§7.3).

### 7.2 The `primary` record

*Sources: [0046](../decisions/0046-primary-tenant.md) §2, A12.*

The role is held by one `config` record of an instance-scope kind, **`primary`**, keyed `primary`, whose content is the tenant's slug and, for a transfer, the offer it accepts (§7.5). The `tenant` record keeps slug, base URI and, for a provider tenant, its code and number, and carries no primary flag (§2.5).

`instance create` writes the instance `config` in this order: offset 0 the founding record (§2.2); `graph:config`, by which the partition registers itself ([0015](../decisions/0015-record-format-and-partition-registry.md) §3); the `farm` record, with the farm code derived from the founding record; the `graph:` records of the instance's own partitions, each before that partition's first record; the settings and tenancy records; then the primary tenant's `tenant:` record and the first `primary` record. Every record after offset 0 that it writes is attested by `instance:{farm code}` with the founding record as authority, since no account of the primary tenant exists yet to attest them ([0046](../decisions/0046-primary-tenant.md) A12). A single-tenant instance therefore needs no authority record and no `ts-prerogative` path before its first entity. The instance `config` partition is `logged` and `full`, so its history answers "which tenant was primary at offset *n*" without a separate table, which §7.1 relies on.

### 7.3 Any tenant may be primary

*Sources: [0046](../decisions/0046-primary-tenant.md) §3.*

The primary tenant may be a wiki with content, as Librarybase is on its own instance, or an **operations tenant** created only to hold the operators' accounts and the instance's bots, with no pages or entities. An operations tenant may be private (its partitions with the `private` export policy, §4.3), since nothing about the role needs to be public; the public face of instance acts is the operator actor and `Special:InstanceAction` at the farm base ([0040](../decisions/0040-instance-prerogatives.md) §7, in [21](21-special-pages.md)).

This is a choice each instance makes, not a tenancy switch. By archetype (§5.1): an `isolated` hosting farm will usually want an operations tenant, so that no customer's wiki carries its operators; a `community` farm will usually make its Meta-style wiki primary; an `enterprise` farm, its platform team's wiki.

### 7.4 Instance records live in instance partitions

*Sources: [0046](../decisions/0046-primary-tenant.md) §4; [0111](../decisions/0111-creating-a-tenant-by-request.md) §4.*

Every record in an instance partition is attested by an upstream actor (for what a sync job writes into `mirror/*`, `actors/{provider}`, `log/{provider}` and `files/{repo}`, the job's ID in the attestation naming the primary-tenant subsidiary that ran it), by a farm account (for its own records in `actors/{farm}`, `accounts/{farm}` and `log/{farm}`, and for what members of global groups write), or by an actor of the primary tenant, for everything else, except what the instance attests itself: offsets 1 and 2 of the instance `config` (§7.2), and the `tenant:` and `tenant/refuse` records the provisioner writes when it carries out a tenant request, attested by `instance:{farm code}` with the request as their authority (§1.4; [0111](../decisions/0111-creating-a-tenant-by-request.md) §4); the full rule, and the mirror sync job records and OAuth consumer events it sends to the instance `log`, are in [01](01-log-and-records.md) §1.4. It is the instance counterpart of §8.1's rule for a tenant's partitions. Nothing the instance holds on its own behalf is written into the primary tenant's partitions, so a transfer (§7.5) moves no records and splits no history. The instance `log` stays `internal`; its public records (job records, consumer events, the public reasons of authority records) are served at the farm base by the same projections as a tenant's log.

### 7.5 Transferring the role

*Sources: [0046](../decisions/0046-primary-tenant.md) §5; [0079](../decisions/0079-derived-issuer-codes.md) §4; [0111](../decisions/0111-creating-a-tenant-by-request.md) §10, A7.*

**By offer and acceptance.** A member of `owner` on the primary tenant offers the role to another tenant on the instance with `ts-primary`: a `primary/offer` record in the instance `log` naming the tenant, with an expiry of seven days. It is made to the wiki that has the slug then, and lapses when that wiki is erased ([0111](../decisions/0111-creating-a-tenant-by-request.md) A7). One owner's offer is enough: the acceptance is the second party ([0046](../decisions/0046-primary-tenant.md) A11). A member of `owner` **on the offered tenant** accepts by filing an acceptance, a request in the instance `log` citing the offer (`POST /tenancy/acceptance` on that tenant, or **Accept the primary role** on its own `Special:Tenants`; [0111](../decisions/0111-creating-a-tenant-by-request.md) A3); the provisioner checks it as it checks a tenant request (§1.4) and appends the new `primary` record, attested by `instance:{farm code}` with the acceptance as its authority ([0111](../decisions/0111-creating-a-tenant-by-request.md) §10). Acceptance is the receiving tenant's consent to its groups becoming the instance's (§7.1), and is the one write to an instance partition that an actor of a non-primary tenant may attest; it is refused without an open offer naming that tenant. The offerer may withdraw an open offer (`primary/withdraw`). The new `primary` record projects as `primary/transfer` in the instance `log`.

**Effects, from the offset of the new `primary` record:**

- Instance rights are evaluated on the new primary tenant. `owner` on the former primary is that wiki's owner and nothing more.
- Authority records and instance acts made before stay valid (§7.1); nothing is re-attested.
- Instance jobs already running finish under the subsidiaries that started them; new ones need subsidiaries of the new primary's accounts. `triplespace-cli primary accept` creates them beside the accepting account, as `instance create` does ([0024](../decisions/0024-subsidiary-accounts.md) §1), and the former primary's sync subsidiaries are left for that tenant's bureaucrats to retire.
- The operator actor keeps its key `instance:{farm code}` and its IRI. Its display name follows the new primary's site name unless the instance has set its own name.
- Farm accounts, global groups and global blocks are untouched; they never belonged to the primary tenant.

A transfer is not an instance act on either tenant: it writes nothing into either tenant's partitions.

### 7.6 The primary tenant cannot leave

*Sources: [0046](../decisions/0046-primary-tenant.md) §5; [0018](../decisions/0018-tenants.md) §10.*

Moving the primary tenant away, deleting it, or freezing it for a move is refused with `ts-primary-tenant` until the role has been transferred. On a single-tenant instance there is no tenant to transfer to: moving the only tenant is rehosting the instance (§6.7), and deleting it is decommissioning the instance.

## 8. Instance prerogatives

*Sources: [0040](../decisions/0040-instance-prerogatives.md) §1–6, §8; [0018](../decisions/0018-tenants.md) §4; [0028](../decisions/0028-tenancy-policy.md) §2, §8.*

### 8.1 Instance acts, prerogatives and provisions

*Sources: [0040](../decisions/0040-instance-prerogatives.md) §1, A10, A12, A13; [0018](../decisions/0018-tenants.md) §4.*

An **instance act** is anything the instance does to a tenant's data on its own authority rather than the tenant's. It takes one of two forms, and the first is preferred:

- **Evaluated.** An instance rule is applied when a tenant's data is read or written, and nothing is written to the tenant. Global groups and blocks ([0028](../decisions/0028-tenancy-policy.md) §3–4), IP blocks, the instance sitelink deny list ([0026](../decisions/0026-sitelinks.md) §3), global filters' refusals ([0030](../decisions/0030-edit-filters.md) §8) and file takedowns ([0039](../decisions/0039-files-and-media.md) §10) are evaluated.
- **Written.** A record is appended to the tenant's own partition, because the tenant's log itself has to change: something must be erased from it, or a record the tenant's projections read must exist in it. A written act is used only when an evaluated one cannot do the job.

An instance act is a **prerogative** when it is **binding**: the tenant cannot refuse, undo or lower it (§8.5). It is a **provision** when it is not: the instance writes a starting value, and the tenant may change it like any of its own records. Templates written into a new tenant under `config.template = defaults` (§5.3) are provisions; locked templates are prerogatives.

**The rule.** Every record in a tenant's partitions is attested either by one of that tenant's actors, or by the instance under §8.3. Nothing else. A tenant's actors are its issuer's accounts, its `local:` accounts and its surrogates, `actor:{n}`, which it mints for the anonymous and imported authors of its own records ([07](07-actors-and-accounts.md)) ([0040](../decisions/0040-instance-prerogatives.md) A13). **Another wiki's author is allowed beside the job that wrote the record**: an import, an adoption or a talk-page conversion credits each revision to its original author ([0007](../decisions/0007-actor-identity.md) §5), often another issuer's account, and the record names the job that imported it ([0040](../decisions/0040-instance-prerogatives.md) A12). The operator is not allowed so; an operator's job writes in a tenant under §8.3. The tenant whose partition it is, and every tenant on the instance including the primary one, is a **guest** of the instance for this purpose: a prerogative on the primary tenant is attested by the instance like any other. A record whose attestation names no actor because its source hid the user (an adopted or forked revision's hidden author, [13](13-mirrored-pages.md) §3) is allowed in a tenant's partitions or a mirror only when it names the job that wrote it ([0040](../decisions/0040-instance-prerogatives.md) A10).

**An operator's change to a tenant from the command line is a written instance act.** `member`, `group` and `acl`, `role`, `source`, `reconcile` and `settings` on a tenant, and `password set`, file an `instance/act` authority record (§8.4) and write the tenant's records under §8.3 as provisions, signed by the instance key the command is given (`--key-file`, the instance's current key, without which nothing is written). The server's own instance acts, the renames strict names makes, are likewise refused when the server holds no instance key, rather than written as the operator alone ([0040](../decisions/0040-instance-prerogatives.md) A13). The tenant may change them like its own; a `site` setting written so is the tenant's own value, unlike a template's ([0085](../decisions/0085-settings-and-preferences.md) §2.1). An act that would change nothing writes nothing, its authority record included ([0040](../decisions/0040-instance-prerogatives.md) A10, A11).

### 8.2 The instance as an actor

*Sources: [0040](../decisions/0040-instance-prerogatives.md) §2, A10; [0079](../decisions/0079-derived-issuer-codes.md) §4.*

The instance is an actor of a reserved issuer, **`instance`**, with actor model `provider-only` ([0007](../decisions/0007-actor-identity.md) §1, §6): changes are attributed to the instance as a whole, as OpenAlex's are to OpenAlex. Its actor key is `instance:{farm code}` (§1.2); its IRI is `{farm base}/instance/operator` ([0046](../decisions/0046-primary-tenant.md) §7); and its display name is the message "{instance name} operator" (by default the site name of the primary tenant).

**The person who acted is not the actor.** Every instance act has an **authority record** (§8.4) attested by the operator who carried it out, an actor of the primary tenant, or by the instance itself for an act from the command line, which has no account to act as (§8.4). That attestation is visible only to `ts-viewoperator` ([0040](../decisions/0040-instance-prerogatives.md) §9, in [09](09-security-and-moderation.md)). A guest's history, logs, RDF, feeds and notifications show the instance operator, as Wikimedia shows office actions under a role account. The reason is the one James gave: these are exceptional acts outside editorial scope, and the people who carry them out, often in response to legal notices, should not become the target of the guest community's disagreement with them.

**The operator actor edits nothing editorial.** It cannot be logged into, holds no group memberships on any tenant, and appears only on records written under §8.3.

### 8.3 The instance attestation

*Sources: [0006](../decisions/0006-log-integrity-and-erasure.md) A81; [0040](../decisions/0040-instance-prerogatives.md) §3; [0079](../decisions/0079-derived-issuer-codes.md) §4; [0125](../decisions/0125-hybrid-signatures.md) §1.*

A written instance act carries, in the attestation part of the record appended to the guest ([01](01-log-and-records.md) §2.4), an **instance attestation**:

| Field | Holds |
|---|---|
| `actor` | `instance:{farm code}` |
| `authority` | The authority record's partition, offset and leaf hash ([0006](../decisions/0006-log-integrity-and-erasure.md) §5) |
| `job` | The job that wrote it, where one did (§8.4) |
| `binding` | `true` for a prerogative, `false` for a provision |
| `signature` | `{key: <instance key ID>, alg: <the key's algorithm>, sig: <the signature>}`, by the instance key current when the record is appended: `ed25519` and 64 bytes, or `ed25519+ml-dsa-44` and 2,484 ([01](01-log-and-records.md) §3.4; [0125](../decisions/0125-hybrid-signatures.md) §1) |

**The signature** is over `H(0x06 ‖ H(0x03 ‖ content) ‖ H(0x03 ‖ comment) ‖ authority)`, where `authority` is the canonical CBOR of the `authority` field. Tag `0x06` joins the table of [0006](../decisions/0006-log-integrity-and-erasure.md) §2 ([01](01-log-and-records.md) §3.3); like `0x04` and `0x05` ([0015](../decisions/0015-record-format-and-partition-registry.md) §1) it never appears in the header tree. It has the shape of a client signature ([0015](../decisions/0015-record-format-and-partition-registry.md) §1), with the instance key in place of an actor's and the authority bound into the preimage, so the same verification code checks both. It covers the content and the comment and no part a type adds. So of an `erase` record the instance attests, an expunge's or a reclamation's (§8.6), it signs what was erased and the public comment, and not the `basis` that says why ([01](01-log-and-records.md) §5.1), which is held only by the commitment in the record's header and the checkpoints over that; whether it should sign it is open ([0006](../decisions/0006-log-integrity-and-erasure.md) Q10).

**Why the instance key.** It is the one key a guest's bundle already trusts: the first `key:` record of the guest's `config` and the key on every one of its checkpoints (§2.4). Signing instance acts with it adds no trust the guest does not already extend. It makes that trust auditable record by record, and it lets a third party holding only the guest's bundle tell an instance act from a tenant edit and check it, without the primary tenant's partitions.

**Only the instance writes them.** The write path refuses any submitted record whose attestation names the `instance` issuer, and any attestation with an `authority` field, with `ts-prerogative`. The server writes instance attestations itself, after checking the authority record and the operator's rights.

**The founding attestation is the third form**, and the record at offset 0 of a `config` partition is the only one that carries it ([01](01-log-and-records.md) §2.4): no `actor`, a `signature` by the key the record registers, and for a tenant's founding record the `authority` `(instance config, 0)`; the instance's own founding record has no authority at all. It is what lets the tenant's issuer code and the farm code be derived from a leaf rather than minted (§1.2), and what lets a single-tenant instance come into being with no account to attest its first records (§7.2).

### 8.4 Authority records

*Sources: [0040](../decisions/0040-instance-prerogatives.md) §4, A10, A11; [0111](../decisions/0111-creating-a-tenant-by-request.md) §4.*

**Every written act has an authority record**, a record in an **instance partition** (§2.1) that says what the instance decided and why. It is attested by the operator who acted, and its comment part holds the public reason. The authority is whatever record already expresses the decision:

| Act | Authority record |
|---|---|
| Instance key registration and rotation | The `key:` record in the instance `config` |
| Tenant creation | The `tenant/request` record in the instance `log`, for the `tenant:` record and every other record the provisioner writes in instance partitions; the `tenant:` record, which the instance attests, for the provisions written into the new tenant (§1.4; [0111](../decisions/0111-creating-a-tenant-by-request.md) §4) |
| Template provisions and locked templates | The `template:` and `tenancy:locked` records in the instance `config` |
| Farm account rename and vanish cascades | The actor record in `actors/{farm}` |
| Global filter `block` and `degroup` | The global filter record, in the instance `log` (§8.6), with the hit's coordinates in the guest record's content |
| Expunge | The `expunge` record in the instance `log` ([0039](../decisions/0039-files-and-media.md) §10) |
| Reclamation, tenant deletion, and any other scheduled or bulk act | The **job record** in the instance `log` |
| An operator's change to a tenant from the command line (§8.1), and the renames strict names make when a provider changes a username ([0102](../decisions/0102-strict-names-from-the-provider.md) §3) | An **`instance/act`** log event in the instance `log`, keyed `act:{tenant}` (`act` for one over several tenants, as `logins migrate` is), naming the tenant and the command, with the public reason in its comment ([0040](../decisions/0040-instance-prerogatives.md) A11) |

**Jobs that act on the instance's authority record in the instance `log`.** [0011](../decisions/0011-logs.md) §6.3 puts every job record in the local log. A job that writes instance acts into guests (a reclamation run, the propagation of an expunge, the erasure of a deleted tenant, a cascade of renames) records its start, finish and counts in the instance `log`, keyed by job ID, and that job record is the authority its writes cite. Mirror syncs are unchanged in this respect; their job records also go to the instance `log` ([01](01-log-and-records.md) §1.4).

**Operators act from the primary tenant.** An authority record is attested by an actor of the primary tenant, or by a farm account acting through a global group at the farm base ([0028](../decisions/0028-tenancy-policy.md) §3), and only with an instance right ([0040](../decisions/0040-instance-prerogatives.md) §9, in [09](09-security-and-moderation.md)). The exception is the shell: an `instance/act` filed from the command line, or by the server for strict names, is attested by the instance with no authority of its own, since whoever holds the database and the instance key already holds every right ([0040](../decisions/0040-instance-prerogatives.md) A10). "The primary tenant" means the tenant that held the role when the authority record was appended, as the history of the `primary` record shows (§7.1), and `verify` checks it so; an authority record attested by an operator of a former primary tenant stays valid after a transfer.

### 8.5 Binding

*Sources: [0040](../decisions/0040-instance-prerogatives.md) §5.*

A prerogative binds the guest in three ways:

1. **It cannot be superseded by the guest.** A guest write that would replace or retire a binding record is refused with `ts-prerogative`, naming the authority's public reason. Only another instance act, on the same or a later authority, can change it.
2. **It cannot be erased or hidden by the guest.** No part of a binding record can be the target of a guest's `erase` or `record` ACL ([0023](../decisions/0023-moderation.md) §2). The instance can erase it, as an instance act.
3. **Where the guest's own records share a key with it, the prerogative is a floor.** A block, a group membership or a setting can come from both the guest and the instance. They are evaluated as two layers, and the guest's layer cannot lower the instance's: a guest unblock lifts only the guest's own block, and a global filter's block holds until it expires or the instance lifts it. A guest may still add to it, by blocking longer or more widely.

A provision binds nothing: the guest's next record on the same key replaces it in the ordinary way, and the provision stays in history as the instance's.

### 8.6 The written acts

*Sources: [0040](../decisions/0040-instance-prerogatives.md) §6; [0028](../decisions/0028-tenancy-policy.md) §2, §8; [0085](../decisions/0085-settings-and-preferences.md) §2.1; [0086](../decisions/0086-theming.md) §1.*

| Act | Written into the guest | Binding | Notes |
|---|---|---|---|
| **Instance key** registration and rotation (§2.4) | `key:` records in `config` | Yes | The copies carry the instance attestation with the instance `config` record as authority |
| **Tenant creation** and template **provisions** (§5.3, `defaults`), of every kind but `site`, whose templates are evaluated defaults ([0085](../decisions/0085-settings-and-preferences.md) §2.1) | `config` records | No | |
| **Locked templates** (§5.3, `locks`) | `config` records, re-written on every change | Yes | `ts-locked` is a case of `ts-prerogative`; the code `ts-locked` is kept for compatibility |
| **Farm account rename and vanish** (§3.7) | Actor records in `actors` | Yes | A guest bureaucrat cannot rename a linked account away from its farm name while shared names are on |
| **Tenant deletion** (§6.6) | Nothing: the partitions are dropped after the grace period | Yes | The `tenant/erase` record in the instance `log` is the authority ([0111](../decisions/0111-creating-a-tenant-by-request.md) A3) |
| **Global filter `block` and `degroup`** ([0030](../decisions/0030-edit-filters.md) §4, §8, in [09](09-security-and-moderation.md)) | `block` and `membership` records in `actors` | Yes, for the block's duration | Global filters live in the **instance `log`**; they remain `scope = global` filters with the same evaluation order. Hits stay in the guest's `log`, attested by the actor whose write was hit, since the hit records that actor's act |
| **Expunge** ([0039](../decisions/0039-files-and-media.md) §10, in [12](12-files-and-media.md)) | `erase` records over upload content parts | Yes | The erasures carry the instance attestation, with the `expunge` record as authority |
| **Reclamation** ([0039](../decisions/0039-files-and-media.md) §9, in [12](12-files-and-media.md)) | `erase` records over upload content parts | Yes | The reclamation job record in the instance `log` is the authority |
| **Keying a palette or type set** ([0086](../decisions/0086-theming.md) §1, in [19](19-site-ui.md) §5.9) | The `palette` or `typeset` record under its keyed name, the old one's deletion, and the `site` and `palette` records that name it, in `config` | No | Written when the tenant joins (§6.3), when the instance takes the name with `key=tenants`, or by `registry sync`; a job record in the instance `log` listing the renames is the authority |

The evaluated acts of §8.1 write nothing into guests and need no attestation. Each has its authority record in an instance partition already (a global group, a block in `actors/{farm}`, the `sitelink-policy:deny` record, a `blob` ACL), and that record is attested by the operator who wrote it, visible under the rule of §8.2.

**A new instance act** needs only to say which form it takes, what its authority record is, and whether it binds. If it is written, it uses §8.3.

### 8.7 Verification and moving a tenant

*Sources: [0040](../decisions/0040-instance-prerogatives.md) §8; [0006](../decisions/0006-log-integrity-and-erasure.md) A73, A76.*

**`verify`** ([01](01-log-and-records.md) §8) level 2 checks every instance attestation: the signature against the guest's key chain, by a key that was the instance's when the record was appended ([01](01-log-and-records.md) §8.3; [0006](../decisions/0006-log-integrity-and-erasure.md) A73); that the record's `actor` and `authority` are well formed; and, that the authority's leaf hash matches, against the record itself where the bundle holds it and against the authority extract otherwise (§6.2; 01 §8.5). An instance attestation whose authority is in neither is reported as **authority not included**, which is a warning, since a bundle may be written before the authority is under a checkpoint; a bad signature is a failure, and so is an authority that is not the record cited ([0006](../decisions/0006-log-integrity-and-erasure.md) A76).

**After a move,** the old instance's acts stay verifiable through the old key, which stays in the guest's key chain. The new instance's acts are signed by the new key. A guest that leaves takes no prerogative with it as a rule: bindings from the old instance stop binding once the tenant is registered elsewhere, as global groups and blocks stop applying (§6.5). The records remain in history, attested by the old instance's operator.

## 9. Tenant isolation in the query service and in packed storage

*Sources: [0059](../decisions/0059-query-service.md) §4; [0058](../decisions/0058-packed-record-storage.md) §8.*

### 9.1 Query isolation: by dataset, or by store

*Sources: [0059](../decisions/0059-query-service.md) §4; [0082](../decisions/0082-source-form-and-the-shared-view.md) §5.*

**`query.isolation = dataset`** (the default). One store holds every public tenant's graphs, and **one shared resolved graph**: the instance's, computed under the instance policy record (§2.5) from the shared rows of `view`, beside a small overlay graph per tenant holding the entities that tenant has overlaid ([02](02-graphs-rdf-and-query.md) §7.3). A tenant's **dataset** is the set of graphs its own `full` stream would carry: the shared resolved graph with its overlay graph shadowing it, its metadata graph, and the source graphs of the providers it has opted in to. The service fixes the dataset through the SPARQL Protocol, `default-graph-uri` and `named-graph-uri` ([SPARQL 1.1 Protocol](https://www.w3.org/TR/sparql11-protocol/) §2.1.4): the resolved graph as the tenant sees it, the shared graph shadowed by its overlay, is the default graph, so a query written for the Wikibase-compatible dump runs unchanged, and for a tenant with no overlay it is the shared graph itself; the rest are the named graphs, so `GRAPH ?g` ranges over them and nothing else. Forty tenants mirroring Wikidata share one copy of its resolved triples. Oxigraph and QLever both honour the protocol's dataset. A query whose text carries `FROM` or `FROM NAMED` is refused (`ts-query-dataset`), because the protocol says the protocol's dataset overrides the query's and the service does not rely on a store getting that right. The dataset is computed from the tenant's provider policy at each request, so a tenant that drops a provider stops seeing it at once, before the store has forgotten anything.

**`query.isolation = store`.** A tenant may instead have its own embedded store, under `query.path/{tenant}`, fed from its own filtered deltas (the rows its `full` stream would carry), and queried with no other tenant's graphs present. This is for the tenant whose separation requirement is that its queries never touch a store holding anyone else's data, or that another tenant's fault never slows its queries. It costs that tenant its own copy of every provider graph it uses. `store` is **only ever embedded** on a farm: there the setting is refused with `remote`, because a store per tenant would mean a QLever per tenant. On a single-tenant instance the remote store holds one tenant's graphs and satisfies `store`. On a farm the two may mix: a tenant `config` setting `query.isolation` overrides the instance default, and a `store` tenant's graphs are excluded from the shared store.

**A private tenant** (§4.3) has no graphs in the shared store, as it has no public form, and under `dataset` it has no query service. Under **`store`** it has one: its own embedded store is fed from its own deltas, computed in the form the `tenant` ACL's group may read (nothing under any finer restriction) in place of a public form that would be empty, and the service answers only principals that satisfy that ACL, through `Special:Query`, the MCP tools and compiled queries. What a private tenant lacks is the public endpoint, the stream and the dump, and nothing else.

The store is instance infrastructure, like OpenSearch ([0028](../decisions/0028-tenancy-policy.md) §9, §12): one service, every tenant's public data, isolation at query time. `query.isolation` is a row of the tenancy policy's switch table (§5.1): `store` under the `isolated` preset, `dataset` under the shared presets. The two lines this adds to the deployment boundary of [0056](../decisions/0056-security-model.md) §10 are in [09](09-security-and-moderation.md); the service itself and its backends are in [02](02-graphs-rdf-and-query.md) §7.

### 9.2 Storage domains

*Sources: [0058](../decisions/0058-packed-record-storage.md) §8.*

A **domain** is the scope within which a fragment ([03](03-storage-caches-and-search.md) §3.3) is stored once.

- **By default each tenant is its own domain,** covering all its partitions, and the instance's shared partitions (those with a NULL tenant: the provider mirrors) form domain `''`. A tenant's rows refer only to its own domain's fragments.
- **An instance may choose one domain for everything** with `storage.dedup_scope = "instance"`, as [0039](../decisions/0039-files-and-media.md) §4 lets it share file storage. It is told what it gives up: a tenant's fragments can no longer be dropped with its partitions, and erasure sweeps cover every tenant's rows.
- **Keyed refs and separate domains keep storage inside the 0056 boundary.** No tenant's write can learn, even through timing, whether another tenant holds the same bytes. When a tenant's partitions are dropped after the `erase` records of its deletion (§6.6), its domain's child table goes with them. Moves ship logical bundles, which know nothing of fragments.
- **A `private` partition is never packed.** The accounts partition's child table is owned by the accounts role ([0013](../decisions/0013-postgres-storage.md) §4), and its content must not land in a table that `ts_server` reads.

Rows of a tenant's local graph do not refer to fragments in the shared domain, even where a local statement cites the same reference as the mirror. That would couple the shared domain's sweeps and erasures to every tenant's rows. Whether the saving is worth that coupling is open ([0058](../decisions/0058-packed-record-storage.md) Q2).

## 10. Features at a tenant boundary

*Sources: [0028](../decisions/0028-tenancy-policy.md) §6, §7; [0024](../decisions/0024-subsidiary-accounts.md) §7; [0025](../decisions/0025-oauth-server.md) §7; [0032](../decisions/0032-sparql-update-stream.md) §4; [0052](../decisions/0052-page-repositories-and-title-inheritance.md) §9.*

### 10.1 Discussion

*Sources: [0028](../decisions/0028-tenancy-policy.md) §6.*

With `discussion.cross_tenant = read-only`, the talk page of an entity mirrored from a provider tenant shows, beneath the local threads, the **provider tenant's threads about that entity**, read-only, with a link to reply there, provided the provider tenant's `discussion.share` setting (its `site` configuration, default on under this switch) allows it. The threads are read through the same partition access as the entity data (§4.1), never copied, and never fed into the reading tenant's feeds, search or notifications. Threads about entities the reading tenant does not mirror are not shown. Under `off`, [0019](../decisions/0019-discussions.md) §2's rule stands unchanged: a mirrored entity's talk page holds local threads only.

### 10.2 Notifications

*Sources: [0028](../decisions/0028-tenancy-policy.md) §7.*

With `notifications.cross_tenant = home`, a person's **bell aggregates the inboxes of every tenant account linked to their farm account**. The join is made by `triplespace-notify` under the accounts role, over the public link table and the private inboxes the person owns, and is what Echo's cross-wiki notifications are. A mention that resolves to a **farm account**, because the person has no account on the mentioning tenant or because the mentioner wrote the farm name, is delivered to the inbox of the person's **home tenant**: a farm preference ([0027](../decisions/0027-preferences-and-portability.md) §1, key `farm.home_tenant`, default the tenant where the farm account was created). Cross-tenant delivery for the `talk`, `reply`, `watch`, `rights` and `job` reasons needs nothing new, since each fires on the tenant that holds the account. Under `off`, [0021](../decisions/0021-notifications.md) §2's rule stands: only a tenant's own accounts have inboxes there, and a mention of `librarybase:42` on another tenant addresses nobody.

### 10.3 Subsidiary accounts and API keys

*Sources: [0024](../decisions/0024-subsidiary-accounts.md) §7.*

Identity is per tenant, so a subsidiary belongs to the tenant its operator belongs to, and a bot that works on two tenants of a farm is two subsidiaries with two operators and two sets of keys. There is no cross-tenant bot, as there is no cross-tenant account. When a tenant moves (§6.2), the operator relation travels in the actor records and keys do not, since nothing private does; the operator reissues keys after reclaiming their own account.

### 10.4 OAuth tokens and consumers

*Sources: [0025](../decisions/0025-oauth-server.md) §7.*

A token is a credential of one subsidiary, and a subsidiary belongs to one tenant (§10.3), so a token acts in one tenant. A person who uses a tool in two tenants authorizes it twice, once on each tenant's host, and gets two subsidiaries or chooses two existing ones. The consent page is served on the tenant host where the person is logged in, and the tokens work only against that tenant's API; the same consumer record serves both. On a farm with a shared account database (§3.5) this is unchanged: the farm actor logs in, but the subsidiary created is a tenant actor with the farm actor's tenant account as operator.

Consumer registration and approval are instance-level ([0025](../decisions/0025-oauth-server.md) §2, in [07](07-actors-and-accounts.md)), so under the `isolated` preset the instance operator approves consumers and every tenant may then allow or deny them; under `community`, holders of `mwoauthmanageconsumer` in a global group do; under `enterprise`, the operator approves and locks a `consumer-policy` template.

### 10.5 The update stream: shared deltas and overlay deltas

*Sources: [0032](../decisions/0032-sparql-update-stream.md) §4; [0082](../decisions/0082-source-form-and-the-shared-view.md) §5.*

A tenant's stream ([02](02-graphs-rdf-and-query.md) §6) is the sequence of changes to **what that tenant's resolved view shows**. Under the shared views of [03](03-storage-caches-and-search.md) §7, most of a tenant's view is shared rows computed once for the instance under its policy record (§2.5); only entities the tenant has touched have overlay rows. The shared query store holds the same shape, one shared resolved graph and an overlay graph per tenant (§9.1).

- **A shared-row delta is stored once**, with the instance's empty-string tenant and `provider` set. It appears in the stream of every tenant whose `providers` list (§2.5) includes that provider and which has no overlay for the entity. A change to a Wikidata item is one row, read by a thousand tenants' streams. A tenant that hides a provider in its `reconcile` filters those rows out of its own stream; it cannot change what the shared row says.
- **A shared-row delta is rendered under a reserved base**, `https://tenant.invalid/`, since the one thing in a mirrored entity's RDF that depends on the reading tenant is its base: the document node, and any node of a statement not named as its upstream names it. A tenant's stream writes its own base in place of the reserved one, in IRIs only, and the result is byte for byte what its dump holds; a test renders one mirrored entity for two tenants to hold the renderer to that (0032 A16).
- **An overlay delta is the tenant's own**, stored with its `tenant`. It is computed against the state *that tenant's stream last showed*: when a tenant first overlays an entity, the old state is the shared state, so the delta removes the shared triples that change and adds the overlay's; when an overlay goes away, the reverse. While an overlay exists, shared deltas for that entity are filtered out of the tenant's stream and the overlay is recomposed instead ([03](03-storage-caches-and-search.md) §7).
- **An overlay has a span.** The consumer records, in `view.rdf_overlay`, the `seq` at which a tenant began to overlay a shared entity and the `seq` at which it stopped; a shared delta inside a span is not part of that tenant's stream, and one before or after it is, whenever it is read. A tenant's read restriction on a shared entity is an overlay with nothing in it: the tenant's own delta removes the entity, and shared deltas for it are left out for as long as the restriction stands (0032 A16).
- **The farm base** serves the instance-level source graphs only, `graphs=mirror/{provider}`, for a consumer that wants a provider's mirror without any tenant's view; there is no resolved view at the farm base.
- **A provider tenant's entities** appear in a reading tenant's stream under the reading tenant's rewriting (§4.1): `LBQ6` with Librarybase's canonical IRI, exactly as its dump shows them.

### 10.6 Page repositories

*Sources: [0052](../decisions/0052-page-repositories-and-title-inheritance.md) §9.*

Writing a `page-repo` record, `pages.repos` or `pages.share` needs `ts-config`, as every `config` kind does ([0016](../decisions/0016-permissions-and-access-control.md) §2); reading a foreign page needs `read`, the repository's own content being public by definition. An instance-scope `page-repo` is shared machinery under `config.template` (§5.3).
