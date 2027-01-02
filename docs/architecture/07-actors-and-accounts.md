# 07. Actors and accounts

This chapter describes who acts in Triplespace: what an actor is and how it is named, how a local user logs in, how accounts are linked and vanished, the subsidiary accounts that automated edits run under, their API keys and OAuth tokens, the rate limits every class of request is counted against, the instance's OAuth server, and the preferences and private state that belong to an account. It assumes the record header and erasure of [01](01-log-and-records.md), the metadata graph of [02](02-graphs-rdf-and-query.md), and the `view.actor` table, the `private` schema, the sessions and the rate-limit counters of [03](03-storage-caches-and-search.md). Tenants and the farm are in [08](08-tenants-and-instances.md); groups, blocks and the permission catalogue in [09](09-security-and-moderation.md); the account routes in [18](18-api.md); the account pages in [19](19-site-ui.md).

## 1. What an actor is

*Sources: [0007](../decisions/0007-actor-identity.md) §1, §2, §4, §5, §6, §8.*

### 1.1 An actor is an issuer and a subject

*Sources: [0007](../decisions/0007-actor-identity.md) §1; [0079](../decisions/0079-derived-issuer-codes.md) §1, §2, §4; [0088](../decisions/0088-external-identity-providers.md) §1.*

Actors are namespaced by **issuer**, as entities are namespaced by provider ([04](04-entities-and-identifiers.md)). The issuer is the authority that assigns the account. The subject is the ID it assigned.

**The issuer is not the provider.** One provider may involve several issuers, and some issuers provide no content:

| Issuer | Code | Actor model | Actors come from |
|---|---|---|---|
| Each tenant | Its issuer code, derived from its founding record ([08](08-tenants-and-instances.md) §1.2) and written by its slug in examples, such as `librarybase`; `local` names the current tenant's ([0018](../decisions/0018-tenants.md) §4) | Numeric | The tenant's users (§2) |
| Wikidata | `wikidatawiki` | Numeric | Wikidata revisions and logs, in the Wikidata mirror |
| Wikimedia central accounts | `wikimedia-central` | Numeric, never published | Wikimedia OAuth only (§2) |
| OpenAlex | `openalex` | Provider only | None. Changes are attributed to OpenAlex as a whole (§1.5). |
| Password on this instance (§2.2) | `password` | Numeric, the tenant's own user IDs | None. A login provider only |
| The farm, where the tenancy policy gives it identity | The farm code ([08](08-tenants-and-instances.md) §1.2) | Numeric | Farm accounts, which edit nothing ([0028](../decisions/0028-tenancy-policy.md) §2) |
| The instance as operator | `instance` | Provider only | Instance acts written into a tenant ([0040](../decisions/0040-instance-prerogatives.md) §2) |
| Surrogates on a tenant (§1.4) | `actor`; like `local`, never registered and read as the current tenant's | Numeric, minted by the tenant | IP edits, imported edits under an unregistered prefix, fediverse actors |

Another Wikibase or Miraheze wiki gets an issuer of its own, keyed by its wiki ID.

**The issuer registry is configuration.** Like the provider registry ([0002](../decisions/0002-source-graphs-and-mass-ingest.md) §4), it is data passed in by the caller and recorded in the log ([0004](../decisions/0004-identity-clusters-and-equivalence.md) §9). Each entry records:

- the issuer code;
- the actor model: `numeric` or `provider-only`;
- the actor IRI template (§1.2);
- the API used to resolve names and central IDs, where there is one;
- which providers' adapters attribute actors to it;
- whether it may serve as an identity provider for local login;
- for an issuer that serves login through OAuth, its `oauth` table: the authorization, token and profile endpoints, whether its subjects are CentralAuth or local user IDs, where a consumer is registered, and what a login button names it (§2.7).

**A registered issuer code is at most 25 characters.** Tenant issuer codes and the farm code are derived, always 26 characters of base32 ([08](08-tenants-and-instances.md) §1.2), so no registered code can equal one, and the registry refuses a longer code at build time.

**For Wikibase issuers, the subject is the numeric user ID.** A name is used only where no ID exists (§1.4).

**The `instance` issuer** has one actor, the operator: actor key `instance:{farm code}`, IRI `{farm base}/instance/operator` ([0046](../decisions/0046-primary-tenant.md) §7). It is the actor of every instance act written into a tenant; the person who carried the act out is recorded only on the act's authority record ([0040](../decisions/0040-instance-prerogatives.md) §2).

**An actor key** is the compact form `{issuer}:{id}`, such as `wikidatawiki:12345` or `local:42`. It is what the attestation part of a record carries ([01](01-log-and-records.md) §2.3); a record's header never names the actor responsible for it, and carries an actor key only as the key of an actor record, whose subject the actor is. [0006](../decisions/0006-log-integrity-and-erasure.md) §3 requires a header key to be an identifier, never content, and an actor key is an identifier that never contains a name. `view.activity`'s issuer index filters on the tenant's issuer code ([03](03-storage-caches-and-search.md) §4.5).

### 1.2 Actor IRIs

*Sources: [0007](../decisions/0007-actor-identity.md) §2.*

| Actor | IRI | Example |
|---|---|---|
| Local user | `{base}/user/{id}`, under the tenant's base | `{base}/user/42` |
| Farm account | `{farm base}/instance/user/{id}` ([0046](../decisions/0046-primary-tenant.md) §7) | |
| The instance as operator | `{farm base}/instance/operator` ([0046](../decisions/0046-primary-tenant.md) §7) | |
| User of a MediaWiki issuer | `{article path}Special:Redirect/user/{id}` | `https://www.wikidata.org/wiki/Special:Redirect/user/12345` |
| Actor with no stable ID (§1.4) | `{base}/actor/{n}`, a surrogate minted by the instance | `{base}/actor/7` |
| Provider as a whole (§1.5) | The agent IRI in the provider registry | The provider's Wikidata item, for example |
| Wikimedia central account | None | Central IDs are never published (§2.1) |

**The upstream IRI is canonical for foreign actors**, as it is for foreign entities ([0002](../decisions/0002-source-graphs-and-mass-ingest.md) §4). `Special:Redirect/user/{id}` is minted in the issuer's own URL space, and MediaWiki supports it on every wiki. It survives renames, and it dereferences to the account's current user page. An issuer whose wiki has no such page names another template in the registry.

**An IRI never contains a name or an IP address.** Both can change and both can be erased. The IRI must still be valid afterwards.

**Local user IRIs are instance data**, under the instance's base URI ([0001](../decisions/0001-revision-metadata-rdf.md) §5, [0005](../decisions/0005-crate-organization.md) §5).

### 1.3 Names are attributes, kept in actor records

*Sources: [0007](../decisions/0007-actor-identity.md) §4; [0024](../decisions/0024-subsidiary-accounts.md) §1, §2; [0025](../decisions/0025-oauth-server.md) §3.*

**Change sets and revisions carry actor keys, never names.** Each actor's name, kind and status live in **actor records**: log records whose header key is the actor key. The payload type is `scatter:v0/actor`, and the body holds:

- the actor's kind: `registered`, `temporary`, `bot`, `anonymous` (§1.4), `imported` (§1.4), `provider` (§1.5) or `federated` (§1.4, [0022](../decisions/0022-federation.md) §8);
- its current name, if it has one;
- its status: `active`, `renamed`, `vanished` or `hidden`, and, for a subsidiary account, `retired` ([0024](../decisions/0024-subsidiary-accounts.md) §2) and `pending` ([0025](../decisions/0025-oauth-server.md) §3);
- for surrogates only, the raw value the surrogate stands for (§1.4);
- for a `bot`, its **operator**: the actor key of the primary account that owns it (§4.1).

The `hidden` status is set by an `actor` ACL restricted to `suppress` ([0023](../decisions/0023-moderation.md) §5; [09](09-security-and-moderation.md)).

This puts every name and IP address in one place per actor, so each can be erased in one place.

**Local actors** are recorded in the `actors` graph (§1.6) with full history. A rename appends a new record.

**Foreign actors** are recorded in one `actors/{provider}` graph per provider, with history policy `latest`. Adapters split what upstream sends. Wikidata's XML dumps and API give a name and an ID for each revision. The ID goes into the revision, and the name goes into an actor record. When upstream renames or vanishes an account, the next sync appends an actor record with the new name. Compaction then removes the old name. The upstream `renameuser` event itself is kept in the provider log without names ([0011](../decisions/0011-logs.md) §6.2; [16](16-logs-feeds-and-notifications.md)).

**RDF carries only the current name.** In the metadata graph, an actor node gets `sioc:name` from its latest actor record, and no past names. The name is not emitted if the actor is hidden, as [0001](../decisions/0001-revision-metadata-rdf.md) §4 already requires.

Actor records are projected to `view.actor`, whose columns, including `operator` and the status values, are in [03](03-storage-caches-and-search.md) §4.5. Two of its columns are not from actor records: `created_at`, the time of the actor's first record, and `editcount`, maintained by the activity projection from the actor's local `edit` rows, erased ones included and job rows excluded; the implicit `autoconfirmed` group is computed from them ([09](09-security-and-moderation.md) §3.1).

### 1.4 Actors with no stable numeric ID

*Sources: [0007](../decisions/0007-actor-identity.md) §5; [0103](../decisions/0103-export-transfer-and-backup.md) §6, A23; [0126](../decisions/0126-every-store-says-how-erasure-and-hiding-reach-it.md) A61.*

| Case | Treatment |
|---|---|
| **Upstream temporary accounts** | Temporary accounts are ordinary user rows with numeric IDs, so they get normal issuer IRIs with kind `temporary`. The IP behind a temporary account is never requested or stored. |
| **Upstream IP edits,** made before temporary accounts | The IP gets a surrogate, `actor:{n}` with the IRI `{base}/actor/{n}`, of kind `anonymous`. The IP is kept only in the surrogate's actor record. The same IP maps to the same surrogate through an index projected from actor records. The IP is shown in history views as upstream shows it, and is never projected to RDF. |
| **Imported edits** (`imported>Name`, or another interwiki prefix) | At import time, the adapter resolves the name to the source wiki's numeric ID if the source is a registered issuer, and records the actor under that issuer. Otherwise the actor gets a surrogate of kind `imported`, whose record holds the prefix and the name. |
| **Upstream revisions whose user is hidden** (`userhidden`) | The revision carries a `hidden` marker and no actor key. MediaWiki hides the user ID as well as the name, so there is nothing more to record. |
| **States with no revision metadata** | Observed states from JSON dumps carry no actor ([0002](../decisions/0002-source-graphs-and-mass-ingest.md) §8.3). Their actor is known only after a backfill from the API or the XML history dumps. |
| **Fediverse actors** replying to a federated talk page | A surrogate `{base}/actor/{n}` of kind `federated`, whose actor record holds the remote actor IRI and its last-seen name; the IRI is content, never a key ([0022](../decisions/0022-federation.md) §8). |

**Surrogates are minted by the tenant, in sequence,** from `log."{tenant}.actor_surrogate"` ([03](03-storage-caches-and-search.md) §2.3). Their actor key is `actor:{n}`: like `local`, the code `actor` is never registered, reads as the current tenant's, and is reserved in the shared namespace of slugs and issuer codes; outside the tenant a surrogate is named by its IRI. Its actor record is in the tenant's `actors` partition, keyed by that key. Surrogates carry no information about what they stand for. If a surrogate's actor record is erased, the surrogate stays behind as an opaque anonymous actor, shown by its key, and its revisions stay grouped. A holder of `ts-erase` asks for it by the record ([01](01-log-and-records.md) §5.1), since a surrogate has no account that could ask to vanish. An IP or a name seen after that erasure gets a new surrogate, which shares nothing with the erased one: a later import of the same author does not bring the name back onto the old revisions, and the two are not one actor again (0126 A61).

**RDF, dumps, the update stream and federation carry no surrogate's raw value.** They name a surrogate by its IRI, `{base}/actor/{n}`, and nothing else; the raw value it stands for, an upstream IP address among them, stays in the actor record, which transfers and backups carry with the `actors` partition ([0103](../decisions/0103-export-transfer-and-backup.md) §6).

**The MediaWiki XML export names an author as the page's history does** ([0103](../decisions/0103-export-transfer-and-backup.md) A23). It is the history in another format, and the history shows an imported author's name and the address of an upstream edit made with no account, as upstream shows them. So `<contributor>` holds `imported>Name` or the IP address. Where a restriction is in effect the export honours it for everyone who asks ([09](09-security-and-moderation.md) §6.3): a revision whose user is hidden, or whose author's name is, has a contributor marked deleted, and a page the export's reader may not see is not in it. A surrogate whose raw value was erased is named by its key.

### 1.5 Providers without individual actors

*Sources: [0007](../decisions/0007-actor-identity.md) §6, A30; [0024](../decisions/0024-subsidiary-accounts.md) §1, §6.*

OpenAlex publishes no per-change attribution. Its changes are attributed to:

- the provider as a whole, an agent of type `prov:Organization` whose IRI comes from the provider registry;
- the import job that brought the change in ([0002](../decisions/0002-source-graphs-and-mass-ingest.md) §8.3; [05](05-providers-and-ingest.md)), which is a `prov:Activity`.

Such a provider has one actor record, of kind `provider` (§1.3), in its `actors/{provider}` graph (§1.6), written when the provider is registered; its agent type is `prov:Organization`. Every attestation names an actor key, but OpenAlex's mirror records do not name the provider's: as for every load whose source names no editor, each record's attestation names the actor of the job that wrote it, and the provider is the partition's ([01](01-log-and-records.md) §1.4; [0007](../decisions/0007-actor-identity.md) A30).

**The job's own actor is separate.** A job records who ran it on this instance. That is a local actor, a bot account. It is not the upstream actor. A local bot account is a `prov:SoftwareAgent` with `prov:actedOnBehalfOf` pointing at its operator's local account. Every bot account is a **subsidiary** of a primary account (§4.1), the operator is an attribute of its actor record, and a job's actor is always such a subsidiary, so "the account that ran a job" ([0002](../decisions/0002-source-graphs-and-mass-ingest.md) §8.3, [0011](../decisions/0011-logs.md) §6.3) is always a subsidiary, and its operator is always known (§4.6).

### 1.6 The actor graphs and private state

*Sources: [0007](../decisions/0007-actor-identity.md) §8; [0103](../decisions/0103-export-transfer-and-backup.md) §2.*

Three kinds of graph are in Triplespace's registry for actors; the first two fill the "destructible data" row of [0005](../decisions/0005-crate-organization.md) §4.1. Each tenant has its own `accounts` and `actors` partitions ([0018](../decisions/0018-tenants.md) §4); under farm identity, the farm's are instance partitions ([0028](../decisions/0028-tenancy-policy.md) §2; [08](08-tenants-and-instances.md)). The graph catalogue is in [02](02-graphs-rdf-and-query.md).

| Graph | Illustrative IRI | Kind | Written by | History | Integrity | Export |
|---|---|---|---|---|---|---|
| **Accounts** | `{base}/graph/accounts` | Source | Login and account management only | Full | `logged` | **Private** |
| **Actors** | `{base}/graph/actors` | Source | Account management, renames, links | Full | `logged` | Internal only |
| **Foreign actors**, one per provider | `{base}/graph/actors/wikidata` | Source | That provider's sync jobs | `latest` | `hashed` | Internal only |

**`private` is an export policy.** A private graph is never projected into any graph, never placed on a feed, and never in an export or a transfer ([0006](../decisions/0006-log-integrity-and-erasure.md) §9; [01](01-log-and-records.md) §8), including a bundle made for verification; only the operator's backups carry it ([0103](../decisions/0103-export-transfer-and-backup.md) §2). Its integrity can be checked only by the instance itself.

The metadata graph ([0001](../decisions/0001-revision-metadata-rdf.md) §2) projects from the actor graphs: actor nodes, current names, kinds and links. It never reads the accounts graph.

**Private state** belongs to an account but is not a record at all: secrets, API keys (§5), the watch set ([0020](../decisions/0020-change-feeds.md) §3), and the inbox, contact details and notifier key ([0021](../decisions/0021-notifications.md) §3, §5). It lives in the `private` schema ([03](03-storage-caches-and-search.md) §1.2, §4.16) under the rules of the `private` export policy. §8.3 says which of it a person can carry to another instance.

## 2. Local users and delegated authentication

*Sources: [0007](../decisions/0007-actor-identity.md) §3; [0035](../decisions/0035-adopting-a-wikibase.md) §5; [0024](../decisions/0024-subsidiary-accounts.md) §4; [0025](../decisions/0025-oauth-server.md) §5; [0057](../decisions/0057-web-tier.md) §13; [0087](../decisions/0087-account-registration-and-challenges.md) §1–§7; [0088](../decisions/0088-external-identity-providers.md) §1, §2, §3, §4, §5, §6, §7, §8, §9; [0089](../decisions/0089-the-auth-host-and-instance-logins.md) §1–§16.*

### 2.1 User IDs and bindings

*Sources: [0007](../decisions/0007-actor-identity.md) §3; [0079](../decisions/0079-derived-issuer-codes.md) §6; [0089](../decisions/0089-the-auth-host-and-instance-logins.md) §2, §3, §4.*

**The instance mints its own user IDs.** They are sequential, start at 1 and are never reused. A local user's identity is `local:{id}`, whatever the user logged in with. On a tenant that adopts an existing Wikibase, the sequence starts past the source's highest user ID, and the source's accounts are written as `{code}:{id}` actor records, `{code}` being the tenant's issuer code ([08](08-tenants-and-instances.md) §1.2), under their own numbers, without bindings, reclaimable as [0018](../decisions/0018-tenants.md) §10 describes (§2.5).

**Logging in uses bindings, in two steps** ([0089](../decisions/0089-the-auth-host-and-instance-logins.md) §2–§4). A person authenticates to the instance as a **login** (§2.8), through the login's bindings, which map an identity-provider subject to it, for example `(wikimedia-central, 7654321) → login:17`; the login then reaches a tenant account through the account's own binding, `(login, 17) → local:42`. The rules are:

- A login may hold several bindings of providers, a password among them, and may add or remove them. A tenant account holds at most one binding, to a login, and a login reaches at most one account on each tenant.
- A provider subject is bound to at most one login.
- Tokens and other secrets are never written to the log. They live in an operational store.
- The `sub` claim is normalized. The legacy form `7654321` and the newer form `mw:CentralAuth:7654321` are the same subject.
- A login's bindings live in the instance's private `logins` partition, and a tenant account's binding to its login in that tenant's `accounts` partition. One login may be bound to accounts on several tenants; that makes them one person's accounts, not one actor ([0018](../decisions/0018-tenants.md) §4).

**Keying local users on OAuth's `sub` is rejected.** An instance could then never change or add identity providers. The central ID is also not what Wikidata attributes edits to.

**API keys are credentials of subsidiary accounts only** (§5.1). A primary account authenticates through its login and never holds a key.

**Farm identity.** Under a tenancy policy with farm identity, a person signs up to the farm once. Tenant accounts are created from the farm account, under its name, and publicly linked to it ([0028](../decisions/0028-tenancy-policy.md) §2; [08](08-tenants-and-instances.md)).

**Bindings are private.** They go to the `accounts` graph (§1.6) and the instance's `logins` graph, which are never projected, exported or placed on a feed. The instance may use a binding for its own decisions, such as requiring a Wikimedia account in good standing to edit. It never shows which provider a user logs in with.

**Logging in does not link identities.** A binding proves that the user controls a Wikimedia account. It does not mean the user consents to that account being linked to their local account in the graph. Linking is a separate act that only the user can perform (§3.1).

### 2.2 The built-in password issuer

*Sources: [0007](../decisions/0007-actor-identity.md) §3; [0089](../decisions/0089-the-auth-host-and-instance-logins.md) §3.*

One issuer is operated by the instance itself, `password`, registered in `issuers.toml` with `builtin = true`. Its subject is a login's ID, so a password is the binding `(password, 17) → login:17` ([0089](../decisions/0089-the-auth-host-and-instance-logins.md) §3), and the hash lives in `private.password`, keyed by login ([0013](../decisions/0013-postgres-storage.md) §4), never in the log; one password serves every tenant account bound to the login. It is an identity provider and nothing else: no actor is ever attributed to it, and it is a form on the auth host's `Special:UserLogin` (§2.8; [19](19-site-ui.md)). Whether the auth host offers it is the instance default of the `site` setting `login.password`, and whether a tenant admits a login authenticated by it is the tenant's value; `triplespace-cli instance create` turns it on and sets the first administrator's password on the first login ([0016](../decisions/0016-permissions-and-access-control.md) §3), and an instance that registers an external provider may turn it off or leave it as a fallback. This is the single-user fallback Scatterbase asks for, and it is how an instance with no external identity provider is administered. It reverses the rejection of `sub` as a key only to this extent: the instance consumes providers, and is one, for its own users, never for other sites. OpenID Connect is left open by [0025](../decisions/0025-oauth-server.md).

### 2.3 Temporary accounts

*Sources: [0007](../decisions/0007-actor-identity.md) §3; [0087](../decisions/0087-account-registration-and-challenges.md) §2.*

**Anonymous local editing uses temporary accounts.** If an instance allows editing without logging in, each such editor gets a local temporary account with a numeric ID. Local change sets never carry an IP address as their actor. IP addresses collected for abuse handling stay in an operational store and are never written to the log; seeing one there requires `ts-viewip` *(new)*, default `sysop` ([09](09-security-and-moderation.md)). Where a tenant lists the `tempaccount` trigger, the save that would create a temporary account needs a solved challenge (§2.6); the temporary account then holds the session, so the editor is asked once.

### 2.4 Sessions

*Sources: [0024](../decisions/0024-subsidiary-accounts.md) §4; [0025](../decisions/0025-oauth-server.md) §5; [0057](../decisions/0057-web-tier.md) §13; [0089](../decisions/0089-the-auth-host-and-instance-logins.md) §5, §9; [0119](../decisions/0119-the-shared-cache-in-valkey.md) §3.*

A person's edits are attributed by session, a program's by credential (§5.4). Session state lives in Postgres, `private.session`, through `triplespace-accounts`, whether or not a shared cache is configured ([0025](../decisions/0025-oauth-server.md) §8; [03](03-storage-caches-and-search.md) §9.2): adding or removing Valkey moves no session, and an outage of it logs no one out. A session opened with an API key records the key ID, and one opened with an OAuth token records the token ID, so that revoking either ends every session it opened (§5.5, §7.6). Request handles, authorization codes and device codes of the OAuth flows are kept in Valkey where a shared cache is configured and answers, and otherwise in `private` through `triplespace-accounts` ([03](03-storage-caches-and-search.md) §9.8), never in process, so that any replica of an API pool can finish a flow another began (§7.4).

**The central session** (§2.8). On the auth host a session holds a login and how it was authenticated, not an account. A tenant session opened through a login code records the login and the central session it came from, so that logging out everywhere can end it: `private.session` has two columns for them, so the tenant sessions a central session opened are found by one indexed read. Changing or removing a sign-in method ends every other session of the login and the tenant sessions they opened.

### 2.5 Adopted accounts

*Sources: [0035](../decisions/0035-adopting-a-wikibase.md) §5, A16, A17, A21; [0079](../decisions/0079-derived-issuer-codes.md) §6, §9; [0088](../decisions/0088-external-identity-providers.md) §8; [0089](../decisions/0089-the-auth-host-and-instance-logins.md) §14.*

**Source accounts become tenant accounts by number.** The tenant is the source's issuer ([0018](../decisions/0018-tenants.md) §4), so the source's user 42 is `{code}:42`, under the tenant's issuer code. Where the registry already knows the source wiki as an issuer (`librarybase` in `issuers.toml`), its entry gains `tenant`, the adopting tenant's issuer code, and `{registered code}:{n}` becomes an input form of `{tenant code}:{n}`: canonicalized wherever an actor key is accepted, never stored or output. A reader that meets `librarybase:42` in a mirror of the source wiki and the tenant's own key reads one account ([0079](../decisions/0079-derived-issuer-codes.md) §9). Adoption writes an actor record (§1.3) for every account in the source's user list: kind `registered`, the current name, status `active`, and no binding. A source account that was vanished is written with status `vanished` and no name; for a source account whose name is hidden, adoption writes the `actor` ACL restricted to `suppress` that sets `hidden` for any local account (§1.3), and no name. Source group memberships become membership records ([0016](../decisions/0016-permissions-and-access-control.md) §3; [09](09-security-and-moderation.md)), with one exception: a source bot account has no structural operator (§4.1), so it is adopted as an ordinary account without the `bot` group, keeps its history, and its operator, once reclaimed, creates a subsidiary in its place.

**Adopted accounts cannot log in until reclaimed.** The source has no binding digest, so reclaiming is the manual path of [0018](../decisions/0018-tenants.md) §10: a bureaucrat records a `reclaim/reclaim` log event, or, while the source wiki is still up, the source vouches by acting as an identity provider for a grace period. An account never reclaimed keeps its name and its history, exactly as after a move.

**Vouching** ([0088](../decisions/0088-external-identity-providers.md) §8). With the tenant setting `reclaim.vouching` naming an issuer that serves login (§2.7), a login with no account on the tenant whose central session was authenticated through that issuer (§2.8) asks the source who the person is, from the subject and username the login code carries: the subject itself where the issuer's `subject` is `local`, or, where it is `central`, the `userid` that `list=users&usprop=centralids` on the source's users API (the `users_api` of the registry entry whose `tenant` is this tenant) returns for the provider's username, when that user's `CentralAuth` ID is the subject. If `{code}:{n}` is an adopted account with no binding, one change set appends its binding to the login and a public `scatter:v0/reclaim` record with `method: vouched` in the tenant's `log` partition, projected as `reclaim/reclaim` ([16](16-logs-feeds-and-notifications.md) §2.3), and the person is logged in with `ts-reclaimed`. An account already held answers `ts-reclaim-taken`; a source that cannot be reached, `ts-reclaim-unavailable`, and nothing is created; a source that names no user leaves the login unbound. The grace period is the time the setting is on.

**The owner.** `triplespace-cli instance create` creates `local:1` as the sole member of `owner` ([0016](../decisions/0016-permissions-and-access-control.md) §3). On an adopting tenant, `instance create --adopt {source base} --owner {user_id}` creates the owner under the source's user ID instead, with the same password binding, sets the user-ID floor from the source, and writes `adopted_from` ([0035](../decisions/0035-adopting-a-wikibase.md) §1; [05](05-providers-and-ingest.md)); the adoption job then finds the owner's actor record already present and leaves it. "`local:1`" in 0016 §3 reads as "the owner account" on such a tenant. The owner must therefore be the source's account under its own user ID and name: the adoption is refused, before writing anything, when a source account's name is held by an account under another ID or a source ID is held under another name, since account names are unique on a tenant ([0035](../decisions/0035-adopting-a-wikibase.md) A16). The names are compared under the lock that an account is made and renamed under, and the accounts are written before it is let go, so that none registered meanwhile takes a name of theirs (0035 A21). An account that vanished here (§3.2) shows a placeholder, which is not compared: the adoption run again leaves the account as it is ([0035](../decisions/0035-adopting-a-wikibase.md) A17).

### 2.6 Registration, challenges and approval

*Sources: [0007](../decisions/0007-actor-identity.md) §3; [0087](../decisions/0087-account-registration-and-challenges.md) §1, §2, §3, §5, §6, §7; [0089](../decisions/0089-the-auth-host-and-instance-logins.md) §6, §8.*

**`createaccount` decides whether an account may be made at all** ([09](09-security-and-moderation.md) §2.2): `universe` by default, and a private tenant, or any tenant that closes registration, takes it from `universe`; no setting repeats it. A person first creates a login on the auth host (§2.8), with a login name and a password or through an external issuer, and then an account on a tenant by choosing a public name there on the first visit ([19](19-site-ui.md) §2.3). `action=createaccount` serves both, at the auth base and on the tenant ([18](18-api.md) §2.3). How an account then comes to exist is three choices: whether a challenge stands in front of the form and whether the account is made at once or requested, each a setting that resolves through the instance's defaults and locks ([23](23-configuration-and-registry.md) §3.2), and which sign-in methods it admits, which is the issuer registry, `login.issuers` and `login.password` (§2.2, §2.7).

**A challenge is a proof of work** the instance asks of a client before an act that creates an identity or guesses at one. It does not test that the client is a person; it makes each account cost a few seconds of computation, which is nothing to a person and a great deal to a script that wants thousands. The acts are the triggers listed in `challenge.triggers`, named as ConfirmEdit names its own:

| Trigger | The act it guards |
|---|---|
| `createaccount` | Creating a login with a password, on the auth host (§2.8) |
| `tempaccount` | The save that would create a temporary account (§2.3) |
| `badlogin` | A `password` login, on the auth host or through `clientlogin` on a tenant, once the caller's address key (§6.3) has failed 3 times within 5 minutes or the named login 20 times within 10 minutes, counted across every host |

A login created through an external issuer is not challenged, since the issuer has decided who may hold an account there; nor is creating a tenant account from a login, which was challenged or vouched for when it was made; nor is a subsidiary's bot-password login, whose secret cannot be guessed. On the auth host, which is no tenant, the triggers, difficulty and throttle resolve as the instance defaults of their settings. A challenge is issued for one trigger, one tenant (on the auth host, the instance, whose farm code stands for the tenant's) and one session, and a solution is accepted once.

**The work.** A challenge is the string `1.{tenant}.{trigger}.{bits}.{expires}.{salt}.{mac}`: the format version, the tenant's slug ([0087](../decisions/0087-account-registration-and-challenges.md) A8), the trigger, the difficulty, the expiry 10 minutes after issue in seconds since the epoch, 16 random bytes, and the first 16 bytes of HMAC-SHA256, base64url, over the rest, a zero byte and the session ID, under a key derived from the instance signing seed as the CSRF tokens' key is, with its own domain separator. A solution is a decimal `n` of at most 20 digits such that SHA-256 of `{challenge}:{n}` begins with at least `bits` zero bits. Checking is the MAC, the expiry, the tenant and trigger, the hash, and that the challenge is unspent; a challenge that passes is spent until it expires, as a Valkey key or a row of `private.challenge_spent` ([03](03-storage-caches-and-search.md) §5, §12.3). `bits` is `challenge.bits` (default 20) plus one for each account created from the caller's address key in the last 24 hours, read from the `createaccount` counter (§6.2), up to `challenge.max_bits` (default 24). The browser solves it in a Web Worker, with a solver written in JavaScript and held to the crate's test vectors, while the person fills in the form; without JavaScript the guarded act is refused with an explanation ([20](20-web-tier.md) §3.1).

**Exemptions.** `skipcaptcha` (`bot`, `sysop`) exempts its holder from every trigger, so an administrator can create an account for someone who cannot run the challenge. The instance's own acts are not challenged: `instance create`, adoption (§2.5), farm auto-creation ([08](08-tenants-and-instances.md) §3.6), and approving a request.

**Approval.** With `account.approval` on, registering files a **request** instead, on ConfirmAccount's model and with its names. The request is a row of `private.account_request`, never a record: the chosen name and its case-folded key, the credential the account will be bound to (a login, or under farm identity the farm subject), an optional statement of up to 1,000 characters (`account.request_statement`), the caller's address key, and, once decided, the decision, reviewer, time and reason. An account that is never approved never enters the log, and a pending request holds its name against the name-taken check. A holder of `confirmaccount` (`bureaucrat`) reviews at `Special:ConfirmAccounts`, seeing the address key only with `ts-viewip`; **approving** creates the account and its binding as one change set, logged as `newusers/create2` with the reviewer as performer ([16](16-logs-feeds-and-notifications.md) §2.3); **rejecting** records a reason in `private`. A login with the credential of a pending request answers `ts-account-pending`, and of a rejected one `ts-account-rejected` with the reason for 7 days, after which the row is deleted; an open request is deleted after `account.request_expiry` (30 days). No email is sent, since the address would be unverified. In approval mode an account created for another person is made at once only by a holder of `confirmaccount`; anyone else's is filed as a request.

### 2.7 External identity providers

*Sources: [0007](../decisions/0007-actor-identity.md) §3; [0088](../decisions/0088-external-identity-providers.md) §1, §2, §3, §4, §5, §6, §7, §9; [0089](../decisions/0089-the-auth-host-and-instance-logins.md) §3, §6, §10; [0101](../decisions/0101-requiring-an-external-sign-in-method.md) §1, §2, §4; [0102](../decisions/0102-strict-names-from-the-provider.md) §4; [0122](../decisions/0122-credential-registries.md) §2, §3, A2.*

**An external issuer serves login through OAuth 2.0.** Its registry entry carries an `oauth` table: the authorization, token and profile endpoints, `subject` (`central` for a CentralAuth ID, `local` for the wiki's own user ID) and where a consumer is registered (§1.1). The registry ships one, `wikimedia-central`; Miraheze's is deferred ([0088](../decisions/0088-external-identity-providers.md) Q4). The instance is a confidential client using the authorization code grant with PKCE (`S256`), registered with the provider for identity only. It exchanges the code, calls the profile endpoint once, takes `sub`, normalized from `mw:CentralAuth:{id}` or `mw:local:{id}` to the bare number, `username`, and the display name, `name`, where the profile has one ([0122](../decisions/0122-credential-registries.md) §3), and discards both tokens: no provider's token is ever stored, and every other field of the profile is ignored. Requests leave through the instance's egress with a 10-second timeout.

**GitHub and LinkedIn serve login too** ([0122](../decisions/0122-credential-registries.md) §2). LinkedIn's profile endpoint is OpenID Connect's userinfo, with `sub` and `name` and no username; GitHub's is not OpenID Connect, and its user endpoint returns a numeric `id`, `login` and `name`. An issuer's `oauth` table therefore maps the profile's fields, `subject_field`, `username_field` and `name_field`, which default to `sub`, `username` and `name`, and takes `subject = "provider"` for an issuer whose subjects are its own IDs, kept as given: GitHub's are numbers, LinkedIn's opaque strings, and an issuer without a username field is named by its subject where a username is needed. The table may also name a `scope`, which the authorization request then carries, for a provider that answers the profile call only under one: LinkedIn's userinfo needs `openid profile`, while Wikimedia and GitHub name none and are asked for none ([0122](../decisions/0122-credential-registries.md) A2). A provider's own subject is trimmed and otherwise kept as given, and is refused when it is empty, longer than 255 bytes, or holds white space or a control character. The token and profile calls ask for JSON, since GitHub's token endpoint answers form-encoded otherwise. The `github` and `linkedin` entries are in `issuers.toml`, and their strict-name prefixes, `GitHub-` and `LinkedIn-`, are reserved as every OAuth issuer's are (§2.10).

**The display name is kept** ([0122](../decisions/0122-credential-registries.md) §3) on the binding beside `username`, in a `name` column of `private.binding`, and refreshed at every login: trimmed, without control characters, at most 255 characters, and cleared when the profile gives none. It is private like the binding until the holder links that account (§3.1), when the link carries it; a credential registry shows it on an award, naming the issuer it came from ([25](25-credential-registries.md) §3).

**Client credentials** are rows of `private.oauth_client`, one per issuer for the whole instance ([03](03-storage-caches-and-search.md) §4.16): a tenant has no consumer of its own, since a provider returns only to the URL its consumer was registered with and that URL is the auth host's (§2.8). The secret is sealed with XChaCha20-Poly1305 under the **instance sealing key**, a subkey of the signing seed (`ts-seal-v1`), with the table and issuer as associated data; `private.publication_credential` and `private.upstream_grant` are sealed the same way. `triplespace-cli oauth-client set`, `list`, `callback` and `remove` write and show them; no API route does, and none returns a secret. Rotating the signing seed means setting them again.

**The auth host offers an issuer** when it has `login = true` and an `oauth` table, a credential exists, and the instance default of `login.issuers` (default `*`) lists it. A tenant's own `login.issuers` and `login.password` say which methods it **admits** (§2.8). A save, a tenant's or an instance default, that would leave a tenant admitting nothing the auth host offers is refused with `ts-no-login-method`. An issuer no longer offered unbinds no one; the login's page shows its bindings as unavailable.

**A flow** is a ten-minute handle, in Valkey as `oauthc:{state hash}` or in `private.oauth_flow`: the tenant, the session it began in, the issuer, its purpose (`login`, `create` or `link`), the PKCE verifier, the name chosen for `create`, `returnto`, the door it came through, and the outcome. The `state` is 32 random bytes, of which only the hash is kept. The provider returns to one URL for the instance, the auth host's `/auth/{issuer}/callback` (§2.8; [18](18-api.md) §3.2), which is the URL the operator registers; it refuses a flow whose issuer, tenant or expiry does not match, and exchanges the code. The **site's door** is `POST /auth/{issuer}/start` with the session's login token (or CSRF token for `link`), reached without JavaScript; a page carrying an issuer's button widens its `form-action` to the origin of the issuer's authorization endpoint, since a browser applies `form-action` to the start route's redirect ([20](20-web-tier.md) §3.1); the callback applies the outcome to the session the flow began in, refuses any other, and redirects. The **Action API's door** is AuthManager: an issuer request `TriplespaceIssuerAuthenticationRequest:{issuer}` with a button field `tsissuer-{issuer}`, a `REDIRECT` to the provider, and a `*continue` call with the `state` the callback appended to the client's return URL, which must be on the origin the request was made to ([18](18-api.md) §2.3). The provider's code never leaves the API.

**Logging in.** A bound identity authenticates its login on the auth host, as a password does, and updates the binding's `last_used`; neither challenge trigger applies. An identity bound to no login is kept as the auth host's **pending identity** until the flow expires, and creating a login for it asks only for a login name (§2.8); a subject already bound to a login is refused with `ts-oauth-bound`, which says to log in instead. On a tenant, a login with no account there is answered, in order: by an account request whose credential is the login, `ts-account-pending` or `ts-account-rejected` (§2.6); by vouching (§2.5), where `reclaim.vouching` names the issuer that authenticated the login; and otherwise by keeping it as the session's **pending login**, answered `RESTART` (`authmanager-authn-no-local-user-link`) by the API and continued to `Special:CreateAccount` by the site. `action=createaccount&createpreservestate=1` with a name creates the account bound to the login, with no password and no challenge; the `createaccount` throttle counts it (§6.2). Under `account.approval` it files a request whose credential is the login.

**Sign-in methods** are a login's (§2.8). `private.binding (tenant, issuer, subject, holder, partition, offset, added, last_used, username, name)`, unique on `(tenant, issuer, subject)`, indexes bindings, written in the transaction that appends the binding record and pointing at it so that it can be erased: a login's external identities with the empty tenant and the login as holder, and each tenant account's binding to its login with the tenant and issuer `login`; `username` is what the provider's profile last called an external identity, refreshed at every login, from which strict names derive (§2.10; [0102](../decisions/0102-strict-names-from-the-provider.md) §1). A password's index is `private.password`, keyed by login. **Adding** one is the flow with purpose `link`, on the auth host's `Special:Account` or `action=linkaccount` at the auth base; a subject bound to another login is `ts-oauth-bound-elsewhere`, and one already bound to this login changes nothing; under strict names a login holds one identity, and a second is `ts-strict-identity` (§2.10; [0102](../decisions/0102-strict-names-from-the-provider.md) §4). **Removing** one, `action=unlinkaccount` or **Remove**, erases the binding record with reason class `privacy` ([01](01-log-and-records.md)) and deletes the row; removing the last way to log in, counting a password, is `ts-last-binding`, and under the requirement below the last external identity is `ts-external-required`, password or not. Neither appears in any log, feed or export.

**An instance may require an external sign-in method** (`login.external_required`, an instance setting, off by default; [23](23-configuration-and-registry.md) §3.3; [0101](../decisions/0101-requiring-an-external-sign-in-method.md) §1). With it on, every login holds at least one external identity. A login is created only from an identity an issuer has authenticated, never from a name and a password: on the auth host's `Special:CreateAccount`, through `action=createaccount`, for another person, and under `account.approval` alike, a password is answered `ts-external-required`; and the last external identity of a login cannot be removed, whether or not the login has a password. `triplespace-cli password set` still sets or replaces the password of a login that exists, and makes no login for an account that has none. The password is what bootstraps an instance: `instance create` sets the first administrator's, who binds an external identity and then enacts the requirement. After that a password is a fallback method of the logins that have one, offered or not as `login.password` says: the requirement removes nothing, and an instance that wants external sign-in only turns `login.password` off as well, which `ts-no-login-method` allows once an issuer is offered.

**Enacting the requirement** ([0101](../decisions/0101-requiring-an-external-sign-in-method.md) §2) is a save of the instance's settings, refused with `ts-external-required-unmet` until three things hold, so that no one is locked out: the auth host offers at least one external issuer; every login holds an external identity; and no credential is still keyed by a tenant account, which `logins migrate` (§2.8) resolves. The refusal says how many logins hold none. `triplespace-cli logins check` names them, since login names are private and only the operator sees them, and reports whether the requirement is on and what stands in its way. Turning the requirement off is allowed at any time and changes no login.

**Errors** are `ts-oauth-denied` (the person declined at the provider), `ts-oauth-state` (an unknown, expired or mismatched flow, or another session), `ts-oauth-failed` (the provider could not be reached or answered wrongly), `ts-oauth-returnurl`, `ts-oauth-bound`, `ts-oauth-bound-elsewhere`, `ts-last-binding`, `ts-no-login-method`, `ts-external-required` and `ts-external-required-unmet`, and for vouching `ts-reclaimed`, `ts-reclaim-taken` and `ts-reclaim-unavailable`.

### 2.8 Instance logins and the auth host

*Sources: [0089](../decisions/0089-the-auth-host-and-instance-logins.md) §1, §2, §3, §4, §5, §6, §7, §9, §11, §12, §13, §15, §16, A9; [0100](../decisions/0100-email-addresses-and-verification-codes.md) §6; [0101](../decisions/0101-requiring-an-external-sign-in-method.md) §1, §2; [0102](../decisions/0102-strict-names-from-the-provider.md) §1.*

**A login is how a person authenticates to the instance.** It has an instance-wide ID and a **login name**, and it is authenticated by its sign-in methods: a password (§2.2), external identities (§2.7), or both. A login is not an actor: nothing is attributed to it, it is in no public record, and only its holder sees that it exists. Its records are in the instance's private `logins` partition, one `scatter:v0/login` record keyed `login:{n}` holding the name, beside the binding records of its external identities; `private.login (id, name, name_key, created, last_used, partition, offset)` indexes it ([03](03-storage-caches-and-search.md) §4.16). Login names follow the username grammar of [19](19-site-ui.md) §2.3 and are unique on the instance, case-insensitively; they are private, may be changed, and leave no tombstone. The built-in issuer `login` has login IDs as its subjects and no IRI: a tenant account reaches its login through the binding `(login, n)` in its tenant's `accounts` partition, at most one per account and at most one account per tenant per login (§2.1). Subsidiaries have none (§5.1).

**The auth host.** An instance with more than one tenant names one with the deployment setting `server.auth_base` ([23](23-configuration-and-registry.md) §3.6), a host that is no tenant's base and not the farm base, which holds no wiki and is the only place a person authenticates. It serves the authentication modules of the Action API, the `/auth` routes, `Special:UserLogin`, `Special:CreateAccount`, `Special:Account` and `Special:UserLogout`, and the site's assets; every other path is 404 ([20](20-web-tier.md) §2.1). A second tenant cannot be created without it (`ts-auth-base-required`). On a single-tenant instance without one, the tenant's base is the auth base: the same code serves the tenant host's login pages, its session is both the central session and the tenant's, the handshake below completes in one request, and providers return to the tenant's base. Setting an auth base later moves the providers' callbacks, which `instance check` lists for the operator to register again.

**Logging in on a tenant** is [0088](../decisions/0088-external-identity-providers.md)'s flow with the issuer `login`, the tenant a client of the auth host. **Log in** on the tenant posts to its `/auth/login/start` with the session's login token; the flow, with its PKCE verifier, sends the browser to the auth host's `/auth/authorize` with the tenant's issuer code, `state`, the PKCE challenge and the purpose. If the auth host's own session holds a login authenticated by a method the tenant admits, it issues a **login code** at once and sends the browser back to the tenant's `/auth/login/callback`; otherwise it keeps the request for ten minutes and shows its `Special:UserLogin`, and issues the code once the person has authenticated. The callback's URL is computed from the tenant's registered base, never taken from the request. The tenant redeems the code in process, checking its tenant, expiry and verifier, and logs the session in. A login code is 32 random bytes, valid for 60 seconds and spent on first use, kept as `authc:{code hash}` in Valkey or a row of `private.auth_code`, holding the login, the method that authenticated it (with the subject and the provider's username for an external issuer), the tenant, the PKCE challenge, the central session and when it authenticated. **Nothing happens without a click**: no page view, frame or script on a tenant probes the auth host, and a reader who never presses **Log in** is never logged in. A client of the Action API that drives a browser has the same flow through `TriplespaceIssuerAuthenticationRequest:login`; one that does not uses `clientlogin` (below).

**What a tenant admits.** The auth host offers the methods the instance defaults of `login.password` and `login.issuers` allow (§2.7). A tenant's own values are what it admits: arriving from that tenant, the person is asked for one of those methods, and a code is issued only for a central session authenticated by one.

**A login is the instance's, and may log in on any tenant of it; whether that gives it an account there is the instance's policy** ([0089](../decisions/0089-the-auth-host-and-instance-logins.md) A6). The instance may leave the choice to each tenant or set a default that a tenant overrides, as settings resolve through its defaults and locks ([23](23-configuration-and-registry.md) §3.2); creating the login itself is gated only by the challenge and the sign-in methods the instance offers. **On the first visit**, a login with no account on the tenant is answered as §2.7 says: an account request, then vouching, then the session's pending login, for which the person chooses a public name on `Special:CreateAccount`. The login name is offered as a button, and so is the username of the external identity that authenticated the login, each with the warning that the same name makes accounts easy to connect. Under strict names (§2.10; [0102](../decisions/0102-strict-names-from-the-provider.md) §1) nothing is chosen: the account is created with the name derived from the login's identity.

**The auth host's pages.** `Special:UserLogin` takes the login name and password and offers each external issuer; reached from a tenant, it names the tenant, offers only the methods the tenant admits, accepts that tenant's account name in place of the login name, and widens its `form-action` to the tenant's origin for the redirect back. `Special:CreateAccount` creates a login, with a password under the `createaccount` challenge, or from an external identity bound to no login; under `login.external_required` from an identity only (§2.7; [0101](../decisions/0101-requiring-an-external-sign-in-method.md) §1). `Special:Account` is the login's own page: its name with **Rename…**, **Sign-in methods**, **Email addresses** (§2.9), the tenant **Accounts** bound to it, seen by the holder alone, and **Sessions** with **Log out everywhere** ([19](19-site-ui.md) §2.3). `Special:UserLogout` ends the central session. The Action API at the auth base offers `query` (`meta=tokens|authmanagerinfo|userinfo|siteinfo`), `clientlogin`, `createaccount`, `linkaccount`, `unlinkaccount`, `changeauthenticationdata`, `removeauthenticationdata` and `logout`, acting on the login ([18](18-api.md) §2.3).

**What stays on tenant hosts.** `action=clientlogin` takes the tenant account's name and the password of its login, under the tenant's `badlogin` challenge, and opens a tenant session only. Bot passwords and OAuth tokens are credentials of a tenant's subsidiaries (§5, §7) and stay there. `action=createaccount` on a tenant creates an account from a pending login or through the `login` request, never from a password; it and the credential-management modules answer `ts-auth-host`, carrying the auth base, otherwise.

**Logging out.** A tenant's `Special:UserLogout` and `action=logout` end that tenant's session and offer **Log out everywhere**, a link to the auth host; there, `action=logout&everywhere=1` ends every central session of the login and every tenant session they opened (§2.4).

**Farm identity** is identity, not authentication. A farm account binds to a login as a tenant account does, `(login, n)` in `accounts/{farm}`, and a login has at most one; tenant accounts under shared names bind to the farm subject, reached from the login through the farm account ([08](08-tenants-and-instances.md) §3.5). Farm signup is on the auth host.

**Deleting a login** ([0089](../decisions/0089-the-auth-host-and-instance-logins.md) A9) erases the login and everything private to it, and leaves its tenant accounts as they are. In one unit of work, through the erasure's entry point ([03](03-storage-caches-and-search.md) §9.10): every record keyed `login:{n}` is erased, the past names with the current one, and its row of `private.login` goes with them; each of its binding records is erased, its external identities' and each tenant account's binding to it, with their rows; and what is keyed by the login and is in no record is deleted, its password, its sessions, its email addresses and their pending codes. The security notice of §2.9 goes to its verified addresses first. The login's ID is never given to another.

- **Its accounts are unbound, not vanished.** Each keeps its name and its history and has no way to sign in. Nobody claims one by its name: only an operator binds one to another login. Vanishing an account is a separate, public act on its tenant (§3.2), and deleting a login neither waits on it nor does it.
- **Who.** The holder, on `Special:Account`, having authenticated again; and an operator, with `triplespace logins delete`.
- **Refused** where it would leave the instance with no owner who can sign in.
- **Renaming a login** erases the record that held the old name and writes a new one, as a changed link is erased and written again (§3.1), so that no past login name stays in the log.

As built: `triplespace logins delete <name>` deletes a login (`accounts::delete_login` of `triplespace-api-ingest`), and is not held to leaving an owner, as `rights remove` is not ([09](09-security-and-moderation.md) §3.6); the check it skips is made per tenant: a tenant where the login's account is in `owner` and no other member of `owner` is bound to a login. Not built: the holder's own deletion on `Special:Account` and its route; the security notice, whose addresses the deletion returns and the command only counts; and renaming a login.

**The migration.** `triplespace-cli logins migrate`, idempotent, turns every credential an instance holds against a tenant account into a login; `triplespace migrate` says when it needs running, and the operator runs it with the instance key, since the records it appends are instance acts ([0089](../decisions/0089-the-auth-host-and-instance-logins.md) A3). It opens the `logins` partition if there is none; moves each password still keyed by an account to the account's login, making the login if the account has none; and gives each external identity still keyed by an account to the account's login, tenant accounts sharing an identity forming one login. A login made for an account takes the account's name, as `{name} ({tenant slug})` where that is held; the account's `(login, n)` binding is appended, and its old password and external binding records are erased with reason class `privacy`, as instance acts. An account that already has a login of its own while its identity belongs to another is left as it is and reported (Q5). `instance create`, `createaccount` and `password set` make logins from then on: a login made with an account on a single-tenant instance takes the account's name (§2.8; [0089](../decisions/0089-the-auth-host-and-instance-logins.md) A3), so that one name serves both until a second tenant makes the distinction matter. `logins check` reports what the requirement of §2.7 waits on: the logins without an external identity, by name, and the credentials still keyed by accounts ([0101](../decisions/0101-requiring-an-external-sign-in-method.md) §2).

**Reporting and errors.** `siprop=triplespace` reports `auth` and `auth_origin`, the auth base and its origin. New errors are `ts-auth-base-required`, `ts-auth-host` and `ts-login-taken`; an unknown, expired, spent or misdirected login code is `ts-oauth-state`.

### 2.9 Email addresses

*Sources: [0100](../decisions/0100-email-addresses-and-verification-codes.md) §1, §2, §3, §4, §7, A5.*

**An email address belongs to the login** (§2.8), not to a tenant account. It is how the instance reaches the person away from the site: the email channel of notifications ([16](16-logs-feeds-and-notifications.md) §5.4) and the security notices below, and later the mail of other sign-in methods. A login holds up to `email.max_addresses` addresses, three by default, counting unverified ones ([23](23-configuration-and-registry.md) §3.3). They are rows of `private.email` ([03](03-storage-caches-and-search.md) §4.16), never records: an address is erased by deleting its row. Every tenant account bound to the login is reached through the login's primary address; no tenant sees an address, and nothing about one is public. An address's row names the login by its ID; on a single-tenant instance the tenant's base is the auth base (§2.8), so the routes and the page are served on the tenant's host, as the account page is ([0100](../decisions/0100-email-addresses-and-verification-codes.md) A3).

**A verified address is held by one login.** No two logins hold the same address verified, so that an address can name a login, as signing in by email address would need. Adding an address that another login holds verified is answered to the requester exactly as adding a fresh one, so they learn nothing: the address is listed unverified with a code's expiry, and each wrong entry counts down as for a real code, though none was issued and no entry can match (0100 A5); the message sent to the address says, in place of a code, that the address already belongs to a login on the instance and that no code was sent, which tells only whoever reads the mailbox. Two logins may hold the same address unverified: the first to enter its code takes it, and a correct code for an address another login has verified since answers `ts-email-taken`, which again only a reader of the mailbox can provoke.

**No name looks like an address.** Account names, login names, subsidiary and farm names follow the username grammar of [19](19-site-ui.md) §2.3, which forbids `@`, so no name can be taken for an email address, and a field that accepts either (a login form, a search for a user) can tell which it was given. The rule is kept for that reason as well as for MediaWiki's: relaxing it would undo this guarantee.

**An address is optional unless the instance requires one.** With `email.required` off, the default ([23](23-configuration-and-registry.md) §3.3), a login needs no address to exist or to hold accounts, however it was created. While a login has no verified address, the auth host's `Special:CreateAccount` and `Special:Account` warn that it cannot be recovered if the person loses its password or their access to its external sign-in method, and offer to add one ([19](19-site-ui.md) §2.4).

**With `email.required` on**, creating a login takes an address as well as the login name and a password or an external identity, and the login is created only once the code sent to that address is entered. Until then the creation is pending, held for the code's hour as the auth host holds its other requests (`private.auth_request`, or `authr:` in Valkey), and nothing is written to the `logins` partition. Through the API it is AuthManager's continuation: `action=createaccount` at the auth base with `email` answers `UI` asking for `emailcode`, and `createcontinue` with the code completes it. A login made this way can never be left without a verified address: its last one cannot be removed, whatever its sign-in methods (`ts-email-required`). Logins `triplespace-cli` creates are exempt, and turning the setting on leaves logins already without an address as they are, warned.

**An address is accepted** when it parses as an RFC 5322 `addr-spec`, with no display name or comment, is at most 254 octets long and has a domain with at least one dot (`ts-email-invalid` otherwise). It is stored and sent as written, with the domain in A-labels. Two addresses are the same, within a login and across the instance, when they are equal lowercased: the **address key**.

**Verifying an address.** Adding an address stores it unverified and sends it a message holding a **verification code**: six decimal digits drawn uniformly from the operating system's random source, leading zeros kept, written `123 456` in the message. The code is valid for one hour. It is entered on the auth host's `Special:Account`, or posted to `POST /auth/email/verify` ([18](18-api.md) §3.2), in a session of the same login; spaces and hyphens in what is typed are ignored. A code and not a link, because mail scanners and link previews fetch every URL in a message, so a link can be followed by a machine before the person reads it; a code does nothing without a session of the login, so a message read by someone else verifies nothing either. Five wrong entries spend the code, and the address cannot be verified until a new one is sent. Only an HMAC-SHA256 of the code is stored, under a key derived from the instance signing seed, taken over the login's ID, the address in its compared form and the code; the comparison is constant-time. Sending a new code replaces the address's previous one and resets its count of wrong entries. A correct code marks the address verified, clears the code, and makes the address primary if the login has none.

**Sending codes is limited**: once a minute per address, five times a day per login, and five times a day per address across the instance, so that no one can use the instance to fill someone else's inbox. Past a limit the answer is `ratelimited`, with the time to wait. The counters are `rl:email:{login}` and `rl:email-to:{address hash}` in Valkey, or rows of `private.rate_event` on an instance without a shared cache, as the `badlogin` counters are (§6.3). Adding an address the login already holds sends a new code if it is unverified, within the limits, and does nothing if it is verified.

**One verified address is the primary.** The first address a login verifies becomes its primary; **Make primary** moves the role to another verified address, and an unverified address cannot take it (`ts-email-unverified`). Every notification mail goes to the primary alone; the other verified addresses receive the security notices, and nothing else.

**Removing an address.** An unverified address, or a verified address that is not the primary, can be removed at any time. The primary cannot be removed while the login has another verified address (`ts-email-primary`): another must be made primary first. When the primary is the login's only verified address, removing it leaves the login with no email, which is allowed only when the login has a password (§2.2) and no external sign-in method (§2.7) (`ts-email-last`), and never under `email.required` (`ts-email-required`). A person who signs in through an external issuer without a password keeps an address the instance can reach them at; setting a password and removing the external sign-in methods lifts the restriction.

**Security notices.** When an address is verified, made primary or removed, a notice goes to every address of the login that was verified at that moment, the removed one included. It names the change, the address concerned and the time, and links to `Special:Account`: the auth host's once it serves its pages ([0089](../decisions/0089-the-auth-host-and-instance-logins.md) §7), and until then the page on the tenant the message was sent from, as every message about the login does ([0100](../decisions/0100-email-addresses-and-verification-codes.md) A4). Someone who has taken over a session and verified an address of their own therefore cannot make it primary, or remove the holder's, without the holder hearing of it at every address they verified. A security notice is not a notification: it has no reason, no inbox row and no preference, and it cannot be turned off.

**Messages are written in the interface language of the request that caused them**, and name the instance, never the login name, which a mistyped address would reveal to a stranger. A verification message holds the address, the code, when it expires, and a line saying that the code is useless without signing in, so a person who did not ask for it can ignore it. The subject carries no code.

**Undeliverable addresses** ([0100](../decisions/0100-email-addresses-and-verification-codes.md) A2). A hard bounce or a spam complaint reported by the transport's webhook ([16](16-logs-feeds-and-notifications.md) §5.7) marks the address *undeliverable*, with the reason and the time, on every login that holds it verified. The address keeps its verification and its primary role, but nothing more is sent to it, notifications and security notices alike, and the auth host's page says so beside it. The holder clears the mark by confirming the address again: **Send a new code** issues a code to it, within the sending limits, and the correct code clears the mark. After a complaint the provider itself refuses the address for good, so the page suggests removing it instead; a transient or soft bounce changes nothing.

**Without a mail transport** (`mail.transport = none`, [16](16-logs-feeds-and-notifications.md) §5.7), the instance sends no mail: the addresses a login holds are kept, adding an address or sending a code is answered `ts-email-disabled`, and the auth host's page says that the instance does not send email.

**Errors** are `ts-email-invalid`, `ts-email-limit` (the login holds `email.max_addresses` already), `ts-email-code` (wrong, expired or spent, with the entries left), `ts-email-unverified`, `ts-email-taken`, `ts-email-primary`, `ts-email-last`, `ts-email-required` and `ts-email-disabled`, with `ratelimited` for the sending limits.

### 2.10 Strict names: the provider's username

*Sources: [0102](../decisions/0102-strict-names-from-the-provider.md) §1, §2, §3, §4, §5, §6.*

**By default a name is chosen and an identity is private** (§2.8; [08](08-tenants-and-instances.md) §3.2). **Strict names** (`login.names = provider`, an instance setting whose default is `chosen`; [23](23-configuration-and-registry.md) §3.3; [0102](../decisions/0102-strict-names-from-the-provider.md) §1) couple them: on every tenant, an account's name is derived from the external identity of its login, `{label}-{username}`, the issuer's `label` from `issuers.toml`, a hyphen, and the username the provider's profile gave, so `Wikimedia-Alice` on every tenant of the instance. Nobody chooses a name: on the first visit `Special:CreateAccount` shows the derived name and a button to create the account, `action=createaccount&createpreservestate=1` takes the derived name or none, and another name is `ts-strict-name`; under `account.approval` the request carries the derived name. The instance's accounts are then publicly the accounts of one provider identity, which is the trade the mode makes: an instance that relies on another service for authentication relies on it for names too. Strict names need `login.external_required` (§2.7) and are refused without it.

**The prefix is always there** ([0102](../decisions/0102-strict-names-from-the-provider.md) §2), with one issuer as with three, so that offering a second issuer renames nobody. An issuer's label with its hyphen is at most 20 bytes, checked where the registry is parsed; a MediaWiki username is at most 235 bytes at creation, so a derived name is within the 255-byte limit of the grammar ([19](19-site-ui.md) §2.3). The prefix of every issuer that serves login through OAuth in `issuers.toml` is **reserved**, whether or not the instance offers the issuer or has strict names on, so that an issuer offered later finds its names free ([0102](../decisions/0102-strict-names-from-the-provider.md) A1): no hand-made name may begin with it, whether a subsidiary's (§4.2), one the CLI creates, or a chosen name on an instance that later turns strict names on (`ts-name-reserved`, as for a tombstoned name). So a subsidiary can never sit on a name a provider username would produce, and a bot's name is told from a person's by its lack of a prefix.

**Upstream is canonical** ([0102](../decisions/0102-strict-names-from-the-provider.md) §3): the provider decides what a username means, and an account is at bottom `{issuer}:{id}` wearing whatever name upstream gives it. When a login's profile comes back with another username, the account is renamed on every tenant as `renameuser` renames it ([19](19-site-ui.md) §2.3), as an instance act whose comment says the provider renamed it; between logins the name is as stale as the person's absence. An account whose derived name another account on its tenant holds keeps its name, and `logins check` lists it ([0102](../decisions/0102-strict-names-from-the-provider.md) A1). A name a provider reassigns, as Wikimedia does by usurpation, has a tombstone here; under strict names the tombstone yields to the same issuer attesting a different subject for it, since the provider has already made the choice the tombstone exists to prevent, and `[[User:Name]]` in old text then means what it means upstream. A tombstone of any other origin holds: the tombstone remembers the issuer that named it ([19](19-site-ui.md) §2.3), and a derived name whose tombstone names no issuer, or another, is refused like any other (`ts-name-reserved`); when the provider's rename lands on such a name, or on one an account holds, the account keeps its name and `logins check` lists it ([0102](../decisions/0102-strict-names-from-the-provider.md) A1, A2). **A rename by hand is refused under strict names** (`ts-strict-name`), since nobody chooses a name; with names chosen, `renameuser` may give an account the one prefixed name that is its own derived name, which is how a bureaucrat prepares the enactment of §5 ([0102](../decisions/0102-strict-names-from-the-provider.md) A2).

**One identity per login** ([0102](../decisions/0102-strict-names-from-the-provider.md) §4): a login under strict names holds exactly one external identity, the one its names derive from; `linkaccount` and the auth host's **Add** answer `ts-strict-identity` for a second. The requirement of §2.7 keeps it from holding none, and a password remains a fallback as `login.password` says.

**Enacting strict names** ([0102](../decisions/0102-strict-names-from-the-provider.md) §5) is a save refused with `ts-strict-names-unmet` until `login.external_required` is on, every login holds exactly one external identity, and every account's name equals its derived name; `logins check` lists the logins with two identities and the accounts whose names differ, which a bureaucrat renames first. The derived names are computed from the username kept on each identity's binding (§2.7), so no provider is asked; an account whose identity has not authenticated since that username was first kept has no known derived name, and blocks the save until its holder signs in once ([0102](../decisions/0102-strict-names-from-the-provider.md) A1). Turning the mode off changes no name: accounts keep the prefixed names they have, and new ones are chosen again. An adopted account reclaimed by vouching (§2.5) keeps the source's name until its holder's next login renames it.

**Errors** are `ts-strict-name`, `ts-strict-identity`, `ts-strict-names-unmet` and `ts-name-reserved`.

### 2.11 Random names

*Sources: [0122](../decisions/0122-credential-registries.md) §5, A3, A4.*

**Random names** (`login.names = random`, an instance setting; [0122](../decisions/0122-credential-registries.md) §5) give every new account a name the instance draws: `Account-` and eight characters of Crockford base32 from 40 random bits, drawn again when it collides with a name or a tombstone. Nobody chooses a name, and a name says nothing about the person or how they sign in: what identifies a holder publicly is the accounts they link (§3.1), and a credential shows the name a provider gives ([25](25-credential-registries.md) §3). Unlike strict names (§2.10), a login may hold several external identities, and a provider's rename changes nothing here. **The name is drawn when the account is made, not before** ([0122](../decisions/0122-credential-registries.md) A3): `Special:CreateAccount` shows no name field, says that the name will be drawn, and offers the button; the person reads the name once they are logged in. **A drawn name is a placeholder** ([0122](../decisions/0122-credential-registries.md) A4): it is shown where the site needs a username to work, as any account's is, in the personal tools, on history and log rows and in `User:` titles, and nothing goes out of its way to show it elsewhere. A name shown beforehand would have to be held for the visitor or accepted back from them, and accepting it back would let a person pick among drawn names. `action=createaccount` takes no `username` and answers with the drawn one; a name supplied to it, on a pending identity or with a password, is refused with `ts-random-name`, and so is `action=renameuser`. Where the tenant reviews new accounts (§2.6), the name is drawn when the request is filed and the request carries it. `GET /auth/pending` says `random: true`, and `meta=siteinfo` reports the mode as `account.names`. The mode names the accounts people register: a subsidiary's name is still chosen by its operator (§5.1), and the first administrator's by `instance create`. The prefix `Account-` is reserved as the provider prefixes are (§2.10), whether or not the mode is on: no chosen name, subsidiary or rename may begin with it. Turning the mode on renames no existing account, and turning it off leaves the drawn names as they are.

## 3. Linking accounts and the right to vanish

*Sources: [0007](../decisions/0007-actor-identity.md) §4, §7; [0024](../decisions/0024-subsidiary-accounts.md) §2; [0027](../decisions/0027-preferences-and-portability.md) §4.*

### 3.1 Linking is opt-in

*Sources: [0007](../decisions/0007-actor-identity.md) §7; [0122](../decisions/0122-credential-registries.md) §4, A5; [0024](../decisions/0024-subsidiary-accounts.md) A40; [0126](../decisions/0126-every-store-says-how-erasure-and-hiding-reach-it.md) A74.*

A user can **link** their local account to a foreign account they control, so that their attribution carries across sources. Nothing links accounts except the user's own request. The one link made without a separate request is a tenant account's link to the farm account it was created from, by the consent given once at farm signup ([0028](../decisions/0028-tenancy-policy.md) §2).

**Creating a link:**

1. The user asks to link an account through an identity provider they hold a binding with (§2.1). The instance makes them authenticate with that provider again during the request.
2. The instance resolves the account on the target issuer. For Wikidata, it takes the username from the identify response, queries `list=users&usprop=centralids` on Wikidata, and checks that the returned CentralAuth ID equals the binding's subject. The link target is the Wikidata `user_id` that query returns.
3. It appends a `link-account` record to the local `actors` graph, with the local actor's key as its header key.

**Rules:**

- Only the account holder can create a link. Administrators can remove a link, for example after an account is compromised, but cannot create one.
- A local user may link several foreign accounts, such as a main account and a bot account. Each one requires its own proof of control.
- A foreign account can be linked to at most one local user.
- A link is never inferred: not from a binding, not from a matching username, and not from any statement in the data.

**Removing a link erases it.** An `unlink` request appends an `erase` record ([0006](../decisions/0006-log-integrity-and-erasure.md) §7; [01](01-log-and-records.md)) with reason class `privacy`. That erases the `link-account` record. A strike would leave the link in history, and the history would disclose the same thing. After erasure, what remains is the trace 0006 allows: a record keyed to the local actor existed at time t.

**Projection.** Only a link that exists appears in RDF. Both accounts point at one holder node in the metadata graph:

```turtle
# graph <{base}/graph/metadata>
<{base}/user/42> a sioc:UserAccount ;
    sioc:name "Example" ;
    sioc:account_of <{base}/user/42#holder> .
<https://www.wikidata.org/wiki/Special:Redirect/user/12345> a sioc:UserAccount ;
    sioc:account_of <{base}/user/42#holder> .
<{base}/user/42#holder> a foaf:Agent .
```

The holder node exists only while a link does. An unlinked local account has no `sioc:account_of`.

**GitHub and LinkedIn accounts can be linked** ([0122](../decisions/0122-credential-registries.md) §4). Step 2 resolves the account by the target issuer's own means. A GitHub link targets the binding's numeric user ID, whose actor IRI is `https://api.github.com/user/{id}`, and shows `https://github.com/{login}` as the profile last named it. A LinkedIn link targets the binding's `sub`, for which LinkedIn publishes no page the instance can name: it has no IRI, is not projected, and appears only on the holder's profile, with its provider and display name. **The global Wikimedia account can be linked** too ([0122](../decisions/0122-credential-registries.md) §4). Its target is the `wikimedia-central` subject the binding holds, but since central IDs are never published (§1.1), the link record and its projection name the account by its global username, with the IRI `https://meta.wikimedia.org/wiki/Special:CentralAuth/{name}`, the global account's own page; the central ID stays on the private binding, and a global rename is carried to the link at the holder's next login. Wikimedia's login is one system across every wiki, so this link needs no account on Wikidata, as the Wikidata link of step 2 does. Every link carries the display name its profile gave (§2.7), refreshed when its holder signs in with it. On a credential registry ([25](25-credential-registries.md) §2.1) the instance offers linking as soon as an account is created, and the authentication that created it stands in for step 1 while it is under five minutes old. The offer is a page, and links nothing by itself: the site sends the new holder to `Special:Account` with a notice in place of the page they came from, and `action=createaccount` answers `tslinkprompt: true` for a client that draws its own; someone who creates an account for another is not sent. The authentication that stands in is the one sign-in method of that issuer the account's login gained under five minutes ago, so `POST /account/links` for that issuer writes the link at once and answers as the callback does, and for any other issuer, or later, it goes to the provider.

**The link record and its flow** ([0122](../decisions/0122-credential-registries.md) A5). A `link-account` record names its account one of two ways, and either carries the `username` and the display `name` the provider's profile last gave:

```json
{"foreign": "github:583231", "username": "octocat", "name": "The Octocat"}
{"foreign": "linkedin:782bbtaQ", "name": "Jane Doe"}
{"issuer": "wikimedia-central", "username": "Example", "name": "Jane Doe"}
```

The first form holds the foreign account's actor key. The second, with no `foreign`, is for an issuer whose login subjects are central IDs: the record holds the issuer and the username and never the ID. Which form an issuer takes follows from the registry, `subject = "central"` in its `oauth` table, and the account's own page from that table's `page`, a template with `{name}` (`https://github.com/{name}`, `https://meta.wikimedia.org/wiki/Special:CentralAuth/{name}`); LinkedIn has none.

- **Linking.** `POST /account/links`, with the issuer and the session's CSRF token, begins a flow of §2.7 whose purpose is the link and sends the browser to the provider; the provider returns to `GET /auth/{issuer}/callback`, which writes the record in the session that began the flow and answers `303` to `Special:Account`. A subsidiary and a temporary account link nothing.
- **A link is made through a binding.** An identity that signs in to another login is refused (`ts-oauth-bound-elsewhere`): the account is that person's to link. One that signs in to no login becomes a sign-in method of the holder's login in the same act, since the binding is what keeps the central ID and what a later login refreshes the link from; under strict names, where a login holds one identity (§2.10), it is refused (`ts-strict-identity`). Since a subject is bound to one login and a login has one account on a tenant, a foreign account is linked to at most one local account; a row that says otherwise is refused (`ts-link-taken`).
- **Anyone reads an account's links at `GET /actor/{key}`,** its public profile ([18](18-api.md) §3.2), in the shape `GET /account` gives the holder: the target, the issuer and its label, the username and display name, and the account's page. The profile carries nothing private. Where the account's name is hidden from the reader ([09](09-security-and-moderation.md) §6.3) it answers `actor-not-found`, as for an account that does not exist, since a link would name the person the hide was meant to cover; an operator or a bot whose name is hidden is left out of another account's profile.
- **One live record stands for a link.** When the profile gives another username or display name, at the holder's next login with that provider or the next time they link it, the link's record is erased and written again, never amended by a second record: unlinking then erases all there is, and no history keeps a name the holder has dropped. A link by name moves to the new username the same way.
- **Unlinking.** `DELETE /account/links/{target}`, where the target is the link's as `GET /account` lists it: the foreign actor key, or `{issuer}:{username}` for a link by name. It erases the record as above and leaves the sign-in method. The erasure reaches the link's own record and no answer of the wiki's, since none but the two that are kept nowhere shows a link ([03](03-storage-caches-and-search.md) §9.10), and it is counted in the `link` rate class as making a link is (§6.2): over the limit both answer `429` with `Retry-After`.

**Actor links are not identity clusters.** [0004](../decisions/0004-identity-clusters-and-equivalence.md) clusters content entities and rewrites them to a canonical ID ([04](04-entities-and-identifiers.md)). Actor links do neither:

- An attribution always keeps the IRI of the account the change was made under.
- No `owl:sameAs` is emitted between accounts. Two accounts held by one person are still two accounts.
- An actor is never linked to a content entity. That includes an `OAA` author and a Wikidata item about a person. Wikidata's P4174 ("Wikimedia username") and similar properties are ordinary data and are never used to link actors.
- When an account has opted in as a fediverse actor ([0022](../decisions/0022-federation.md) §6; [17](17-federation-and-publication.md)), its public account links are emitted as `rel="me"` links in both directions, so a Mastodon profile and a wiki account can verify each other.

The operator relation of a subsidiary (§4.1) is not an account link in this sense: an operator relation is asserted at creation, public, and about control.

### 3.2 The right to vanish

*Sources: [0007](../decisions/0007-actor-identity.md) §4; [0024](../decisions/0024-subsidiary-accounts.md) §2; [0027](../decisions/0027-preferences-and-portability.md) §4.*

**Right to vanish** is handled like this:

1. An `erase` record ([0006](../decisions/0006-log-integrity-and-erasure.md) §7) erases the local actor's records by key. That removes every past name and every link (§3.1).
2. A new actor record gives the placeholder name, with status `vanished`.
3. Revisions stay attributed to `{base}/user/{id}`, which never contained the name.

This matches Wikimedia's practice: a vanished user's edits stay attributed to the renamed account.

- A primary account with subsidiaries cannot vanish until each has been transferred or **deactivated** (§4.4); the placeholder record then replaces the operator's name wherever a retired subsidiary shows it, as it replaces the name in the vanished account's own history.
- Vanishing a farm account vanishes each tenant account linked to it first ([0028](../decisions/0028-tenancy-policy.md) §2).
- A consumer whose owner vanishes is disabled (§7.3).
- The account page suggests **Download my data** before a vanish (§8.4).

## 4. Subsidiary accounts

*Sources: [0024](../decisions/0024-subsidiary-accounts.md) §1, §2, §3, §6; [0025](../decisions/0025-oauth-server.md) §3, §4.*

### 4.1 A subsidiary is a local account with an operator

*Sources: [0024](../decisions/0024-subsidiary-accounts.md) §1.*

A **subsidiary account** is a local account of kind `bot` (§1.3) whose actor record carries one more attribute, the **operator**: the actor key of the local account that owns it. Everything else about it is an ordinary account: a sequential numeric ID (§2.1), an actor IRI `{base}/user/{id}`, a name that is an attribute, a user page it owns ([0008](../decisions/0008-namespaces-and-document-pages.md) §6; [10](10-pages-and-content-models.md)), contributions of its own ([0010](../decisions/0010-site-ui.md) §8), and memberships and blocks in the `actors` partition ([0016](../decisions/0016-permissions-and-access-control.md) §3; [09](09-security-and-moderation.md)).

| | Primary account | Subsidiary account |
|---|---|---|
| Kind | `registered` | `bot` |
| Authenticates by | An identity provider, through a binding (§2.1) | An API key (§5) or an OAuth token (§7), and nothing else |
| Bindings | One or more | None. A subsidiary cannot log in interactively |
| API keys | **None** | One or more |
| Operator | — | A primary account of the same tenant |
| May own subsidiaries | Yes | No. One level only |
| Created by | Its holder, at first login ([0010](../decisions/0010-site-ui.md) §10) | Its operator (§4.2), or an OAuth authorization on the operator's behalf (§7.4) |

**The operator is an attribute, not a link.** It is written in the subsidiary's actor record and projected to `view.actor.operator`; the `prov:actedOnBehalfOf` of §1.5 is emitted from it. It is not an account link in the sense of §3.1, which is opt-in and about one person's several accounts on several issuers: an operator relation is asserted at creation, public, and about control. Nor does it enter any identity cluster ([0004](../decisions/0004-identity-clusters-and-equivalence.md)); actors never do.

**The operator relation is public.** A subsidiary's user page identity line reads "Bot operated by Example" ([0010](../decisions/0010-site-ui.md) §2), its contributions header names the operator, and the operator's own contributions page lists their subsidiaries. This is what Wikimedia's bot policy asks operators to write on a user page by hand.

**Bot accounts are subsidiaries, and only subsidiaries.** A local account of kind `bot` always has an operator. The instance's own sync and ingest jobs run as subsidiaries of accounts on the tenant that is primary when the job is submitted ([0018](../decisions/0018-tenants.md) §4, [0046](../decisions/0046-primary-tenant.md) §5; [08](08-tenants-and-instances.md)), created by `triplespace-cli instance create` beside `local:1` and put in the `bot` group at creation, so that the instance's own syncs run flagged from the first ([0016](../decisions/0016-permissions-and-access-control.md) §3); `ts-runjob` is an instance right for such jobs ([0046](../decisions/0046-primary-tenant.md) §8). When the role is transferred, `triplespace-cli primary accept` creates sync subsidiaries on the new primary the same way, and jobs already running finish under theirs. Jobs run under subsidiaries only: `ts-runjob` defaults to `bot` everywhere, and an administrator runs a job through a subsidiary they operate, by creating or approving one.

A subsidiary belongs to the tenant its operator belongs to; there is no cross-tenant bot ([0024](../decisions/0024-subsidiary-accounts.md) §7; [08](08-tenants-and-instances.md)).

### 4.2 Creating a subsidiary

*Sources: [0024](../decisions/0024-subsidiary-accounts.md) §2; [0025](../decisions/0025-oauth-server.md) §3.*

A primary account holding `createaccount` (default `universe`; it governs self-registration and creating an account for another, as in MediaWiki, and a private tenant removes it from `universe`; [09](09-security-and-moderation.md)) creates a subsidiary from `Special:Account` ([19](19-site-ui.md)) or `POST /account/subsidiaries` ([18](18-api.md)). The request names the subsidiary; the instance appends its first actor record with kind `bot` and the creator as operator, mints its user ID, and projects `newusers/create2`, MediaWiki's existing action for an account created by another user, with the operator as performer and the subsidiary as target. The name follows the same rules as any account name ([0010](../decisions/0010-site-ui.md) §10); the form suggests `{Operator}Bot`, and an instance may require a pattern in `site` configuration (`subsidiaries.name_pattern`, default none) and cap the number per operator (`subsidiaries.max_per_account`, default 10), counting only those not retired ([0024](../decisions/0024-subsidiary-accounts.md) A23). Temporary accounts cannot create subsidiaries; nor can subsidiaries. A subsidiary created this way is never pending: it is a member of `user` from its first record, whoever its operator is and however new their account (§4.3).

A subsidiary may also be created on the OAuth consent page (§7.4), under the same name rules, settings and permission, with status `pending` (§4.3). `pending` is an OAuth-only status.

### 4.3 Approval, and the pending status

*Sources: [0024](../decisions/0024-subsidiary-accounts.md) §2; [0025](../decisions/0025-oauth-server.md) §3.*

**Approval for bot activity is membership in `bot`.** A new subsidiary created by hand is a member of `user` like any registered account and nothing more. It edits under the operator's supervision at a non-bot rate (§6), its edits are not flagged, and they are patrolled like anyone's ([0023](../decisions/0023-moderation.md) §6). When the community has reviewed it, a bureaucrat adds it to the `bot` group with `userrights`, which is already a `membership` record ([0016](../decisions/0016-permissions-and-access-control.md) §3) projected as `rights/rights`. That is the bot flag: the `bot` right, `ts-runjob`, `autopatrol`, and the bot rate limits. Nothing in the software decides what "reviewed" means; a `Project:Bot requests` page or a thread is the community's, as on Wikimedia projects. An instance that wants every subsidiary flagged at creation puts `bot` in the default groups of new subsidiaries in `site` configuration.

**`pending` is an actor status** (§1.3), and only an OAuth authorization ever sets it: a subsidiary created in one is `pending` until approved, and a hand-made subsidiary never is. A pending subsidiary exists, owns its user page, shows "Bot operated by Example (pending approval)" on it, and can read as `*` reads, but its **implicit membership in `user` is withheld**: its effective permissions are those of `*` and nothing more, whether the request comes with a token or with a key its operator issued. **Approval is `userrights`**: the first explicit `membership` record ends the pending status. The natural groups are `user`, meaning approved to act at a non-bot rate and patrolled like anyone, and `bot`, meaning approved and flagged, which is the approval above in one step. A subsidiary is **approved** when it holds an explicit membership in any group; `user` may be granted explicitly for this purpose, and only for this purpose. A subsidiary created by hand is a member of `user` implicitly and is not pending; it becomes eligible for the consent page's picker (§7.4) when a bureaucrat has approved it in the same way, so the approval requirement cannot be sidestepped by creating the account first and binding the tool to it second.

**While pending**, a write made with the subsidiary's token or key is refused with `oauth-pending` (Action API) or HTTP 403 with that code, and the response names `Special:PendingSubsidiaries`. Reads work. The consumer receives its tokens at authorization regardless, so a tool can complete its login and show the person that approval is awaited, rather than failing in the middle of the flow. `Special:PendingSubsidiaries` lists pending subsidiaries with operator, consumer and date for holders of `userrights`. A bureaucrat who declines **retires** the subsidiary (§4.4), which also revokes its tokens (§7.6); the operator may retire it too. Pending subsidiaries unapproved after `subsidiaries.pending_ttl` (default 90 days) are retired by `triplespace-accounts` on a schedule, with the retirement record's comment saying so.

**A tenant may relax this.** The `site` setting **`subsidiaries.oauth_requires_approval`** (default `true`) makes an OAuth-created subsidiary pending; with `false`, it is created as a hand-made one is, a member of `user`, active at once, and the picker offers every unretired subsidiary. Per consumer, a tenant may set `auto_approve` in its `consumer-policy` (§7.3), which has the same effect for that consumer only, so a tenant can wave through a reference-fixing gadget and still gate QuickStatements. Neither setting touches the bot flag: `bot` is a bureaucrat's decision in every case.

### 4.4 Transfer and retirement

*Sources: [0024](../decisions/0024-subsidiary-accounts.md) §2; [0025](../decisions/0025-oauth-server.md) §5; [0006](../decisions/0006-log-integrity-and-erasure.md) A52.*

**Transfer of ownership** is a new actor record for the subsidiary naming the new operator, written by a bureaucrat holding `ts-transferaccount` ([09](09-security-and-moderation.md)) with the reason in the comment part. It projects as a new log event, `bot/transfer`, whose parameters are the old and new operator keys. History is untouched: every past edit stays attributed to the subsidiary, and the metadata graph emits `prov:actedOnBehalfOf` for the operator as of each revision's time, since actor records are ordered. The new operator must be a primary account of the same tenant and must have accepted, so the request is made by the receiving account and confirmed by the bureaucrat, or the reverse; either order writes one record. A transfer revokes the subsidiary's OAuth tokens, since the new operator did not consent (§7.6). Transfer is not built yet: nothing writes the record or its `bot/transfer` event, and `view.activity` leaves `operator` unset ([0006](../decisions/0006-log-integrity-and-erasure.md) A52).

**Deactivation.** A subsidiary is **deactivated** by revoking every key and writing a new actor record with status `retired`. A retired subsidiary keeps its history and its operator, and can be reactivated by its operator, who then issues it a key; until then it takes no key and no new name ([0024](../decisions/0024-subsidiary-accounts.md) A23). Retirement also revokes its tokens (§7.6). A primary account with subsidiaries cannot vanish until each has been transferred or deactivated (§3.2).

### 4.5 What a subsidiary inherits

*Sources: [0024](../decisions/0024-subsidiary-accounts.md) §3.*

**Permissions: nothing.** A subsidiary's effective permissions are the union over *its own* groups, minus its own blocks ([0016](../decisions/0016-permissions-and-access-control.md) §3; [09](09-security-and-moderation.md)). An administrator's subsidiary is not an administrator; a bot that needs `delete` or `protect` is given those groups by a bureaucrat like any account, which is how Wikimedia handles adminbots.

**Blocks: the operator's, downward.** An actor's effective permissions also subtract what the **operator's** active blocks remove, so blocking a person blocks their bots. This is the one addition to 0016 §3's rule that "a block is the only negative rule", and it adds no second kind of rule: the block record is the same, and evaluation reads one more actor's blocks. A block on a subsidiary does not reach its operator. `hideuser` ([0023](../decisions/0023-moderation.md) §5) is likewise not inherited in either direction.

**Ownership rules** ([0016](../decisions/0016-permissions-and-access-control.md) §2) gain two: the operator may edit the subsidiary's user pages, including its `json` and `yaml` subpages, and may issue and revoke its keys, retire and reactivate it, and rename it. Nobody else may, short of `renameuser`, `userrights` and `ts-transferaccount`.

### 4.6 Jobs, attribution and notifications

*Sources: [0024](../decisions/0024-subsidiary-accounts.md) §6; [0025](../decisions/0025-oauth-server.md) §4; [0118](../decisions/0118-enforcement-below-the-handler.md) §6, A36.*

A job's **actor** is the subsidiary that submitted it; its **operator** is read from the actor record, and `requested_by` ([0012](../decisions/0012-api-requirements.md) §3, [0011](../decisions/0011-logs.md) §6.3) is kept only for the case where an administrator runs a job on someone else's behalf. The activity row's `operator` field ([0012](../decisions/0012-api-requirements.md) §3; [16](16-logs-feeds-and-notifications.md)) is filled for every row whose actor is a subsidiary, not only for jobs. In the metadata graph the subsidiary is a `prov:SoftwareAgent` with `prov:actedOnBehalfOf` its operator as of the revision's time (§1.5). Every record written with an OAuth token is attributed the same way, with the consumer tag beside it (§7.5).

[0021](../decisions/0021-notifications.md) §2's routing stands: a mention of a subsidiary and the `job` reason for its jobs reach the operator's inbox, and a subsidiary has no inbox of its own. A `rights` notification for a subsidiary, its approval or a block, also goes to the operator. A `talk` message on the subsidiary's user talk page reaches the operator, since that is who can answer it.

**A job has the authority it was submitted with.** The grants of the submitting credential are kept with the queued job and narrow what the runner may do in its name, and the runner evaluates the actor's groups and blocks as they are when the job runs ([09](09-security-and-moderation.md) §9.5; [0118](../decisions/0118-enforcement-below-the-handler.md) §6, A36). So a revert queued with a key that has `ts-jobs` alone deletes, edits and moves nothing, and an export queued with a key that lacks `viewdeleted` holds nothing hidden. Revoking a key does not cancel the jobs it queued.

## 5. API keys and signing keys

*Sources: [0024](../decisions/0024-subsidiary-accounts.md) §4; [0025](../decisions/0025-oauth-server.md) §3, §4; [0075](../decisions/0075-mcp-server.md) §5.*

### 5.1 A key is a credential of a subsidiary

*Sources: [0024](../decisions/0024-subsidiary-accounts.md) §4; [0007](../decisions/0007-actor-identity.md) §3.*

**A key is a credential of a subsidiary and of nothing else.** A primary account cannot hold one, so revoking a key never touches a person's login, and every automated edit is attributable to a named agent with a named operator. Pywikibot logs in as a subsidiary, which is the acceptance test of [0008](../decisions/0008-namespaces-and-document-pages.md) §12.

**Keys are private state** (§1.6; [03](03-storage-caches-and-search.md) §4.16). `private.api_key` holds, per key: the subsidiary's actor key; a **key ID**; a **label** chosen by the operator ("toolforge", "laptop"); the **hash** of the secret; its **grants** (§5.3); optional **IP ranges**; created, expires and last-used times; and revoked-at. The secret itself is shown once at issue and stored only as a hash. Nothing about a key is ever a log record: a key ID is not content, but it is not provenance either, and the attestation of a record carries the actor key alone ([0006](../decisions/0006-log-integrity-and-erasure.md) §3, [0015](../decisions/0015-record-format-and-partition-registry.md) §1; [01](01-log-and-records.md)).

### 5.2 Two ways to present a key

*Sources: [0024](../decisions/0024-subsidiary-accounts.md) §4.*

Both forms authenticate the same subsidiary with the same grants:

| Form | Where | Why |
|---|---|---|
| `Authorization: Bearer {key ID}.{secret}` | Every Action API and REST request | The native form. Stateless; no session |
| `action=login` with `lgname={subsidiary name}@{label}` and `lgpassword={secret}`, then the session cookie | Action API | MediaWiki's **bot password** shape ([mediawiki-compat.md](../api/mediawiki-compat.md) §5.1), so Pywikibot and every tool that speaks it work unchanged. The label selects the key; the secret is checked against its hash; the session records the key ID |

`action=clientlogin` and the OAuth redirect flow ([0012](../decisions/0012-api-requirements.md) §4) are not offered to subsidiaries, and `action=login` is not offered to primary accounts; each form of authentication belongs to one kind of account. Tokens issued by the instance's own OAuth server (§7) are, like keys, credentials of a subsidiary and never of a primary account.

### 5.3 Grants

*Sources: [0024](../decisions/0024-subsidiary-accounts.md) §4; [0025](../decisions/0025-oauth-server.md) §3; [0075](../decisions/0075-mcp-server.md) §5; [0126](../decisions/0126-every-store-says-how-erasure-and-hiding-reach-it.md) A72.*

**Grants** restrict what a key may do below what the subsidiary may do. The effective permissions of a request are the subsidiary's permissions (§4.5) **intersected with** the permissions its key's grants cover; the same rule applies to the grants of an OAuth token (§7.4). Grants use MediaWiki's names where MediaWiki has them, so a Pywikibot user recognises them:

| Grant | Covers |
|---|---|
| `basic` | `read`, and every read route. Always included. Nothing hidden: see below |
| `highvolume` | Bot rate limits (§6) and the `bot` flag, if the subsidiary holds `bot` |
| `editpage` | `edit` on document pages, threads and posts |
| `createeditmovepage` | `editpage` plus `createpage` and `move`; `property-create`, where Wikibase puts it |
| `editentity` *(Triplespace)* | `edit`, `item-term`, `property-term`, `item-redirect`, `item-merge` and `property-create` on entities; `ts-link` and `ts-linkproperty`. Not `createpage`: see below |
| `editprotected` | Edits admitted by protection ACLs the subsidiary's groups satisfy ([0023](../decisions/0023-moderation.md) §1) |
| `patrol` | `patrol` |
| `delete`, `protect`, `blockusers` | The administrative permissions of those names |
| `viewdeleted` | `deletedhistory`, `deletedtext` and `browsearchive`, and with them the reading of what is hidden or deleted |
| `uploadfile` | `upload` and `reupload-own`: new files, and new versions of files the subsidiary uploaded |
| `uploadeditmovefile` | `uploadfile` plus `reupload`, `reupload-shared`, `upload_by_url` and `movefile` |
| `ts-jobs` *(Triplespace)* | `ts-runjob`, `ts-revertjob`, `ts-viewrejects`, `ts-retain`, `ts-convert` |

**A key uploads only with one of the two upload grants** ([0024](../decisions/0024-subsidiary-accounts.md) A37), which are MediaWiki's, with what MediaWiki's cover less `suppressredirect`, which `createeditmovepage` has. Before them no grant covered `upload`, so no key and no token could store a file. A credential registry's issuer takes `uploadeditmovefile`, since a status list is a file another issuer may have uploaded ([25](25-credential-registries.md) §4.2).

**A key that creates entities takes `createeditmovepage` as well as `editentity`** ([0024](../decisions/0024-subsidiary-accounts.md) A29). Creating an item or a property asks `createpage` with `edit` ([0016](../decisions/0016-permissions-and-access-control.md) A54), and `createpage` is one permission for entities and document pages, which `createeditmovepage` covers and `editentity` does not. A key with `editentity` alone edits entities that exist and creates none, and a key made to create entities can create document pages too, as its counterpart on a stock Wikibase can.

**A key reads what is hidden with the grant `viewdeleted` and not without it** (0126 A72). The group a hiding names decides who reads what it hides, and a grant adds no group and takes none away; but a key, a token or a bot password whose grants do not cover `deletedhistory` and `deletedtext` is given nothing hidden, whatever groups its account is in ([09](09-security-and-moderation.md) §5.2). No grant covers `viewsuppressed`, so no credential reads a suppressed part, a suppression's event or a hidden name: that takes a session. What a confidential restriction leaves to a group is read with `basic`, since `read` is all it asks beside the group.

A grant covers a permission only if the subsidiary holds it; a grant is never a way to gain one. The set is registry data (`docs/registry/grants.toml`, [0015](../decisions/0015-record-format-and-partition-registry.md) §5; [23](23-configuration-and-registry.md)), so an instance may add a grant for a permission it adds.

The MCP server of a tenant that is not public requires a bearer credential, a subsidiary's API key or an OAuth token, with the `basic` grant, which every key and token carries; every tool reads as that principal ([0075](../decisions/0075-mcp-server.md) §5; [18](18-api.md)).

### 5.4 Signing keys

*Sources: [0024](../decisions/0024-subsidiary-accounts.md) §4, A33, A34, A35, A36, A38, A39; [0122](../decisions/0122-credential-registries.md) §9, A17; [0125](../decisions/0125-hybrid-signatures.md) §7; [0129](../decisions/0129-one-owner-per-table-and-one-type-per-normal-form.md) A5.*

Beside its API keys, a subsidiary may hold one or more **signing keys**: Ed25519 keypairs the operator generates, whose public half is registered as a `scatter:v0/key` record in the `actors` partition ([0015](../decisions/0015-record-format-and-partition-registry.md) §1; [01](01-log-and-records.md)) and whose private half the instance never sees. The operator registers, rotates and revokes them from the subsidiary's keys section and `POST /account/subsidiaries/{name}/signing-keys`; registration and revocation project as `key/register` and `key/revoke` log events ([0011](../decisions/0011-logs.md) §6.1; [16](16-logs-feeds-and-notifications.md)), public like the operator relation. A write submitted with a `signature` (as a field of the change set or page operation, or an `X-Triplespace-Signature` header on a REST write) is verified against the actor's current key before the append, and the record's attestation part carries it. A signature never grants anything and is never required by default; `site` configuration may require one (`signing.require_for_bot`), which is what an instance that wants third-party-verifiable bot attribution turns on. History rows and "About this edit" ([0010](../decisions/0010-site-ui.md) §5–6) show a *signed* mark with the key ID, and the record and proof routes ([0012](../decisions/0012-api-requirements.md) §5) return the signature so a third party can check it against the export bundle, which carries the `scatter:v0/key` records of every actor whose signatures appear in it ([01](01-log-and-records.md)). `triplespace-cli` and the reference SDK produce the canonical CBOR of the content and comment parts and sign it; Pywikibot does not, and works unsigned. Primary accounts hold no signing key, for the reason they hold no API key: a person's edits are attributed by session, a program's by credential. A credential registry's **issuers** are subsidiaries of this kind in the `credential-issuer` group, several at once if the operator wants redundancy, each with its own key; they sign every award and refusal, and run off the instance host so that the instance key and theirs are never in one process ([25](25-credential-registries.md) §4.2; [0122](../decisions/0122-credential-registries.md) §9).

**How keys and signatures work as built** ([0024](../decisions/0024-subsidiary-accounts.md) A31). The routes are `GET`, `POST` and `DELETE /account/subsidiaries/{name}/signing-keys`, the operator's alone, shaped as the API-key routes are ([18](18-api.md) §3.2): `POST` takes `public_key`, the 32 bytes in base64, and optionally `expires_days`, and the key is valid from that moment; `DELETE` takes `?key_id=`. Each appends a `scatter:v0/key` record keyed by the subsidiary and attested by the operator. A key is registered to one account on a tenant (0024 A32): a public key another account has registered, revoked or not, is refused with `ts-signing-key-taken`, and a signature verifies only for the account that registered its key first, since the preimage does not name the actor and a copy of the key would let another account replay a signed write as its own. The table states the rule ([0129](../decisions/0129-one-owner-per-table-and-one-type-per-normal-form.md) A5; [22](22-crates-and-stack.md) §1.2 rule 13): `view.signing_key` has a unique index on the tenant and key ID, so a key has one row, its owner's. Where a log from before 0024 A32 holds one key under two accounts, the projection keeps the row of the one whose record came first and writes nothing for the other's records, whose copy signs for nobody; a signature by a key the account holds no row for is refused as signing for another account where another owns it. A subsidiary may hold up to eight keys that are not revoked, and any of them signs: **rotating is registering the new key and then revoking the old one**, so a signer changes keys without a moment in which neither works. Registering a key the subsidiary already holds changes its expiry and keeps the start of its validity; a revoked key is never registered again. The log event is `key/revoke` for a revocation, `key/rotate` for a record written while the subsidiary holds another current key or that changes one's validity, and `key/register` otherwise, each with the key ID. The projection is `view.signing_key` ([03](03-storage-caches-and-search.md) §4.5): one row per key ID, with the actor that owns it, with the public key, the validity and when it was revoked. A revoked key keeps its row, so its ID still resolves to the public key and the window it was valid in.

**A key's records say what was true of it at any time** ([0024](../decisions/0024-subsidiary-accounts.md) A38). A signed write holds the key it is checked against until it commits, and a registration or revocation of that key waits for it and is dated after it. That lock orders a change to a key; what keeps a key to one account is the table's unique index (0129 A5). Where an instance's servers agree on the time, no record in the log is therefore dated later than the revocation of the key that signed it, and `triplespace verify` reports one that is as a failure ([01](01-log-and-records.md) §8.3): it was not written by the service.

**A signature covers one record, and the server fills nothing into what it covers.** On the Wikibase write modules the signature comes as `ts-signature`, the JSON `{"key", "alg": "ed25519", "sig"}` with the signature in base64, the shape the record route returns; `ed25519` is the one algorithm an actor's key may have, and a key or signature that names another is refused ([01](01-log-and-records.md) §2.4, §3.4; [0125](../decisions/0125-hybrid-signatures.md) §7); a write that appends several records, as a changed statement's `remove` and `add` are, carries an array with one signature for each, in the order they are appended. The append rebuilds the preimage from the content and comment it is about to write, reads the actor's keys in the same unit of work, and refuses with `ts-bad-signature` a signature by a key that is not the actor's, is revoked or is outside its validity at the record's time, or that does not verify; nothing is appended. The refusal carries the canonical bytes of the two parts under `expected`, in base64, so that a client can compare what the server would have written with what it signed. The client therefore states the whole operation: statements with their IDs, snaks with their datatypes, the entity with its ID. A value the server would otherwise fill in, a statement ID or a new entity's minted ID, makes the content differ from what was signed and the write is refused; **an entity whose ID the server mints is created by a signed write under an ID the client reserved** ([0024](../decisions/0024-subsidiary-accounts.md) A33): the client asks the server for an ID, which the server mints from the tenant's ordinary sequence and records against the account, then signs and sends a create that names it. A create under a stated ID is accepted only from the account the ID was reserved for, and once; a reservation never used lapses and leaves a gap that is never filled. **The reservation** ([0024](../decisions/0024-subsidiary-accounts.md) A34, A35) is made with `POST /entities/reserve`, `{type, count}` for up to 50 items or properties in one call, which asks what creating an entity of the type asks and answers the IDs and when they lapse. Each is a row of `ops.entity_reservation`, held for `signing.reservation_ttl`, 48 hours by default ([23](23-configuration-and-registry.md) §3.2); an account holds at most 500 unused ones in a tenant. The create is `action=wbeditentity` with `new=` and `id=` together, signed or not. The write gives the reservation up in its own unit of work, once it holds the lock it writes under ([05](05-providers-and-ingest.md) §7.4), and there it also checks that the ID has no record, so a create that fails, a signature that does not verify among them, keeps its reservation and no two creates use one. A create under an ID the caller holds no unlapsed reservation of is refused with `ts-id-not-reserved`, which does not say why. The content a create's signature covers is the whole entity as the server writes it, empty members included, which a refusal names under `expected`. Lapsed reservations are deleted by the next one made in the tenant, and the table is left out of a backup. `create-or-add` over HTTP is not built. The records a write appends beside its own, a keyed entity's surrogate mapping among them, carry no signature. A write of a block of records refuses a signature.

**`signing.require_for_bot` applies to subsidiaries, on the writes that can be signed.** With it set, a subsidiary's entity write without `ts-signature` is refused with `ts-signature-required`; a person's write is never asked for one. It reads the account's kind, not the `bot` group, so that an issuer needs no bot flag to be held to it. A subsidiary's other writes (page edits, thread posts, moves, uploads) take no signature yet and are not refused under the setting. **A page edit is not signed yet**: the page's text is the record's fourth part, outside the content and comment the preimage covers, so a signature in the form [01](01-log-and-records.md) §2.4 gives would not cover the text ([0024](../decisions/0024-subsidiary-accounts.md) Q10). No REST write takes `X-Triplespace-Signature` yet; no REST route writes an entity. The *signed* mark in history rows and "About this edit", and signing in `triplespace-cli`, are not built; `triplespace-client` signs (`Signer`) and carries the signatures on `wbeditentity`.

**A credential request reserves for a registry's issuers** ([0024](../decisions/0024-subsidiary-accounts.md) A36; [0122](../decisions/0122-credential-registries.md) A17). Filing a request to award mints the award's ID and writes it into the request ([25](25-credential-registries.md) §4.1). While that request is pending, a signed create under that ID is accepted from any member of `credential-issuer` and from no one else, with no reservation of the caller's own: the request is the reservation, held for the group rather than for one account, and it is used up when the award is written or the request refused: nothing is stored for it, the create's own check that the ID has no record yet and the request's refusal being what end it.

### 5.5 Revocation, expiry and IP ranges

*Sources: [0024](../decisions/0024-subsidiary-accounts.md) §4.*

**Revocation is immediate.** Revoking a key marks it revoked and invalidates every session opened with it, which is why sessions record the key ID (§2.4). **Expiry** is optional; the account page warns before it. **IP ranges**, when set, are checked on every request, as bot-password restrictions are. **Last used** is written to `private` at most once a minute per key, as [0012](../decisions/0012-api-requirements.md) §5 already treats binding use.

## 6. Rate limits

*Sources: [0024](../decisions/0024-subsidiary-accounts.md) §5; [0025](../decisions/0025-oauth-server.md) §6; [0039](../decisions/0039-files-and-media.md) §15; [0042](../decisions/0042-template-expansion-and-parsoid.md) §16; [0053](../decisions/0053-mirrored-pages.md) §11; [0054](../decisions/0054-forking-a-mirrored-page.md) §8; [0067](../decisions/0067-proposals.md) §8; [0075](../decisions/0075-mcp-server.md) §5; [0087](../decisions/0087-account-registration-and-challenges.md) §4.*

### 6.1 Site policy, by action class and group

*Sources: [0024](../decisions/0024-subsidiary-accounts.md) §5; [0025](../decisions/0025-oauth-server.md) §6.*

**Rate limits are site policy, by action class and group.** They are `site` configuration ([0015](../decisions/0015-record-format-and-partition-registry.md) §3; [23](23-configuration-and-registry.md)) in the shape of MediaWiki's `$wgRateLimits`: for each **action class**, for each group, a count per window. The defaults are starting values, as [0014](../decisions/0014-caches-and-search.md)'s TTLs are. `universe` and `temp` get limits below `user`'s; the `newbie` distinction MediaWiki draws is the `autoconfirmed` group here, which may carry its own row. **The most permissive limit among an actor's groups applies**, as in MediaWiki, and the `noratelimit` right ([09](09-security-and-moderation.md)) exempts an actor from every class but `job`. **Which limit a bot gets is exactly what the `bot` group's row says**, so "how fast bots may edit versus non-bots" is one table an instance edits with `ts-config`, and an unapproved subsidiary edits at `user`'s rate.

A request made with an OAuth token is limited as the **subsidiary** is limited: its groups pick the row of the table, so an approved-but-unflagged tool account edits at `user`'s rate and a community that has flagged one as `bot` gets bot rates for it. There is no per-consumer limit: a consumer is code, and what is limited is the account it acts as.

### 6.2 The class catalogue

*Sources: [0024](../decisions/0024-subsidiary-accounts.md) §5, A40, A41; [0025](../decisions/0025-oauth-server.md) §6; [0027](../decisions/0027-preferences-and-portability.md) §3; [0039](../decisions/0039-files-and-media.md) §15; [0042](../decisions/0042-template-expansion-and-parsoid.md) §16; [0053](../decisions/0053-mirrored-pages.md) §11; [0054](../decisions/0054-forking-a-mirrored-page.md) §8; [0075](../decisions/0075-mcp-server.md) §5; [0083](../decisions/0083-write-path-in-three-tiers.md) §1; [0087](../decisions/0087-account-registration-and-challenges.md) §4; [0100](../decisions/0100-email-addresses-and-verification-codes.md) §2.*

| Class | Counts | Default (`user` / `bot`) |
|---|---|---|
| `edit` | Local change sets and page and thread records | 90 / 3,000 per minute |
| `create` | New entities, pages and threads | 30 / 1,000 per minute |
| `move` | Page and thread renames and moves | 8 / 100 per minute |
| `link` | `same-as`, `different-from`, `equivalent-property`; an account's public links, each begun and each removed (§3.1; [0024](../decisions/0024-subsidiary-accounts.md) A40) | 30 / 1,000 per minute |
| `job` | Bulk-job submissions ([0002](../decisions/0002-source-graphs-and-mass-ingest.md) §8.1); an administrator starts a Nuke or a job revert through a subsidiary they operate (§4.1) | 0 / 10 per hour |
| `read` | API requests of any kind, by key or session; token refreshes, against the subsidiary ([0025](../decisions/0025-oauth-server.md) §6); every MCP tool call ([0075](../decisions/0075-mcp-server.md) §5). Counted for authenticated principals in the shared counter only once a per-process count passes a fraction of the limit; a response served from a cache counts as any other (§6.3) | 5,000 / 50,000 per minute |
| `stream`, `atom` | Open streams and Atom fetches ([0020](../decisions/0020-change-feeds.md) §4) | 5 / 20 concurrent; 60 / 600 per hour |
| `upstream` | Live upstream fetches ([0012](../decisions/0012-api-requirements.md) §6); live history fetches of a mirrored page ([0053](../decisions/0053-mirrored-pages.md) §11) | 30 / 30 per minute |
| `notify` | Outbound notification requests initiated by the actor: fediverse handle registrations and their confirmation messages ([0021](../decisions/0021-notifications.md) §5). Email verification codes have limits of their own, per login and per address (§2.9; [0100](../decisions/0100-email-addresses-and-verification-codes.md) §2) | 5 / 5 per hour |
| `account` | Creating subsidiaries, issuing keys, login attempts; OAuth authorization attempts, consent and device-code entry, against the primary account ([0025](../decisions/0025-oauth-server.md) §6); the user data export ([0027](../decisions/0027-preferences-and-portability.md) §3) | 10 / — per hour |
| `createaccount` | Accounts created and account requests filed (§2.6), counted by the caller's address key whoever the caller is, as MediaWiki's `$wgAccountCreationThrottle` counts; over the limit, `action=createaccount` answers `FAIL` with `acct_creation_throttle_hit` ([0087](../decisions/0087-account-registration-and-challenges.md) §4, A4) | `account.creation_limit` per day, for every group: 6 by default |
| `upload`, `renderfile`, `renderfile-nonstandard` | MediaWiki's three classes for files: uploads, per actor and per IP; thumbnails rendered on a miss, per IP; renders whose transform is not in `files.thumb_widths` (a `page=` or time offset) ([0039](../decisions/0039-files-and-media.md) §15). Serving bytes already stored is not rate-limited | per 0039 §15 |
| `parse` | Expansions a client asks for directly: `action=parse` with `text`, `action=expandtemplates`, server preview, and the Lua console if it is ever added ([0042](../decisions/0042-template-expansion-and-parsoid.md) §16); a reader who forces a foreign-page fetch with `action=purge` ([0053](../decisions/0053-mirrored-pages.md) §11). Page views are not counted; they are cached renders | 60 / 600 per minute |
| `export` | Exports ([0047](../decisions/0047-special-pages.md) §8) | 30 / 300 per hour |
| `fork` | Forks started, each of which is a job that may write thousands of records and fetch thousands of revisions ([0054](../decisions/0054-forking-a-mirrored-page.md) §8); the seeding itself runs under the repository's fetch budget ([0053](../decisions/0053-mirrored-pages.md) §1), not the user's | 5 / 100 per hour |
| `query` | SPARQL queries started at `/sparql` or `Special:Query`, and on-demand refreshes of query-backed scopes ([0059](../decisions/0059-query-service.md) §6); the MCP tools `find`, `facets`, `run_query` and `sparql`, beside `read` ([0075](../decisions/0075-mcp-server.md) §5) | 30 / 300 per minute |

Fetches of a mirrored page are server-initiated and are bounded per repository ([0053](../decisions/0053-mirrored-pages.md) §1; [13](13-mirrored-pages.md)), not per reader. The permission half of [0053](../decisions/0053-mirrored-pages.md) §11, [0054](../decisions/0054-forking-a-mirrored-page.md) §8 and [0067](../decisions/0067-proposals.md) §8 is in [09](09-security-and-moderation.md).

### 6.3 Counters and refusals

*Sources: [0024](../decisions/0024-subsidiary-accounts.md) §5, A41; [0083](../decisions/0083-write-path-in-three-tiers.md) §1; [0084](../decisions/0084-wikibase-writes-against-the-resolved-view.md) §5; [0087](../decisions/0087-account-registration-and-challenges.md) §4.*

**Counters** are the `rl:{class}:{key}` keys of [0014](../decisions/0014-caches-and-search.md) §4 in Valkey ([03](03-storage-caches-and-search.md) §12.3), the key being the actor key or, for anonymous requests, the **address key**: the IPv4 address, or the /64 prefix of an IPv6 address, since a host commonly holds a whole /64 and can rotate through it at no cost ([0087](../decisions/0087-account-registration-and-challenges.md) §4, correcting [0024](../decisions/0024-subsidiary-accounts.md) §5); the window is the TTL. An instance without a shared cache counts in process, approximately, which is what the small profile of [0013](../decisions/0013-postgres-storage.md) §11 accepts, except the `createaccount` counter and the two `badlogin` counters (§2.6), whose windows are a day and ten minutes long: those it keeps in Postgres, one row per counted act in `private.rate_event` `(tenant, class, key, at)`, counted within the window and swept as sessions are, so that a script cannot start again by spreading its attempts over the replicas of a pool or by waiting for a restart ([0087](../decisions/0087-account-registration-and-challenges.md) §4). A request over its limit is refused before anything is appended: HTTP 429 with `Retry-After`, and the Action API's `ratelimited` error. The `read` class is counted by a layer of the API's router, before any handler runs, on every route but the health check, and a page of the embedded site is counted once in its place ([20](20-web-tier.md) §2.2); its key carries the tenant, so one address reading two wikis has a count on each; an anonymous request with no connection behind it, one made in process, has no address and is not counted; a page over its limit is answered 429 in plain text, since a page in the site's frame would cost the API calls the limit refuses (0024 A26). **`read` is counted lazily.** A read by an authenticated principal touches the shared counter only once a per-process count of its reads has passed a fraction of the limit; an anonymous read is counted there each time, by address key. **A response served from L0 or L1 counts as any other**: a read is counted before its handler runs, and the handler looks in the cache only once it has resolved who asks, what they may read and which version is current, so a cached value spares the API the rest of the work and not that (0024 A41). A page that `triplespace-web` or a proxy answers from its own cache asks the API for nothing, and is not counted. `maxlag` ([mediawiki-compat.md](../api/mediawiki-compat.md) §2.8) is orthogonal: it answers for lag, the larger of replica lag and the tenant's local-partition composition lag ([0084](../decisions/0084-wikibase-writes-against-the-resolved-view.md) §5; [18](18-api.md)), not for the actor's rate.

**Bulk jobs are limited at submission, not per record.** A job's throughput is the ingester's ([0002](../decisions/0002-source-graphs-and-mass-ingest.md) §8.6; [05](05-providers-and-ingest.md)); what a subsidiary is limited in is how many jobs it may start, so a runaway script cannot queue a thousand.

### 6.4 Limits that are not rates

*Sources: [0042](../decisions/0042-template-expansion-and-parsoid.md) §16; [0067](../decisions/0067-proposals.md) §8; [0075](../decisions/0075-mcp-server.md) §5.*

Expansion **limits** are deployment configuration with MediaWiki's names and MediaWiki's defaults, read from the reference install's `limitreport` output: maximum article size, post-expand include size, template argument size, expansion depth, node count, and expensive function count (shared with Lua, [0043](../decisions/0043-lua-modules.md) §4; [11](11-rendering-templates-and-modules.md)). A tenant may lower them and not raise them. `proposals.max_items` (default 500) bounds a proposal payload; a larger selection is split into several proposals by the form. MCP results are capped at `mcp.max_results` (default 200) per call, with a cursor, and queries run under `query.timeout` ([0059](../decisions/0059-query-service.md) §6).

## 7. The OAuth server

*Sources: [0025](../decisions/0025-oauth-server.md) §1, §2, §3, §4, §5, §6; [0057](../decisions/0057-web-tier.md) §13; [0067](../decisions/0067-proposals.md) §8.*

### 7.1 An OAuth 2.0 authorization server

*Sources: [0025](../decisions/0025-oauth-server.md) §1.*

The instance is an **OAuth 2.0 authorization server** ([RFC 6749](https://www.rfc-editor.org/rfc/rfc6749)) offering:

| Flow | For | Notes |
|---|---|---|
| Authorization code with PKCE ([RFC 7636](https://www.rfc-editor.org/rfc/rfc7636)) | Web tools with a redirect URI | The only flow for public clients; confidential clients may also present a client secret |
| Device authorization ([RFC 8628](https://www.rfc-editor.org/rfc/rfc8628)) | Command-line and desktop tools | The person enters a short code on `Special:OAuth/device` |
| Refresh token | Both | Refresh tokens rotate on use; a reused refresh token revokes the whole authorization |
| Token revocation ([RFC 7009](https://www.rfc-editor.org/rfc/rfc7009)) | Both | Also from the account page (§7.6) |

The client-credentials flow is **not offered**: a tool acting for nobody is a bot with an API key (§5), and MediaWiki's owner-only consumers have no counterpart here. Implicit grant and resource-owner-password are not offered either.

**Tokens** are opaque bearer strings ([RFC 6750](https://www.rfc-editor.org/rfc/rfc6750)) in the shape of API keys, `{token ID}.{secret}`, presented as `Authorization: Bearer` on any Action API or REST request. Token IDs carry a prefix that distinguishes them from key IDs so the authentication layer knows which table to check; from there a token and a key are the same thing, a credential of a subsidiary with grants (§7.4). Access tokens live four hours, refresh tokens until revoked or unused for a year; both are `site` settings (`oauth.access_ttl`, `oauth.refresh_ttl`). Tokens are not JWTs: an opaque token is revocable at once, and nothing about a subsidiary needs to be readable from the token without asking the instance. The tables that hold tokens and consumer secrets are in [03](03-storage-caches-and-search.md) §4.16.

**Not yet.** **OAuth 1.0a is not offered.** Pywikibot and several older tools speak only 1.0a; Pywikibot also speaks bot passwords, which are API keys (§5.2). Whether a 1.0a shim is worth its signing code is left open. OpenID Connect is also left open (§2.2).

### 7.2 Endpoints and `/oauth/identify`

*Sources: [0025](../decisions/0025-oauth-server.md) §1; [0057](../decisions/0057-web-tier.md) §13.*

**Endpoints.** Native paths, and the paths of MediaWiki's OAuth extension so that tools written for it work by changing only the host:

| Native | MediaWiki-compatible | Purpose |
|---|---|---|
| `/.well-known/oauth-authorization-server` | — | Metadata ([RFC 8414](https://www.rfc-editor.org/rfc/rfc8414)): endpoints, PKCE methods, the grant names as `scopes_supported` |
| `/oauth/authorize` | `/w/rest.php/oauth2/authorize` | Validates the request and hands it, under a request handle, to the consent page (§7.4); requires an interactive session of a **primary** account |
| `/oauth/token` | `/w/rest.php/oauth2/access_token` | Code, device and refresh exchanges |
| `/oauth/device` | — | Device authorization request |
| `/oauth/revoke` | — | Revocation by the client |
| `/oauth/identify` | `/w/rest.php/oauth2/resource/profile` | Who the token acts as (below) |

The remaining routes, for consumers, authorizations, pending subsidiaries and request handles, are in [18](18-api.md).

**`/oauth/identify`** returns the **subsidiary** the token acts as, and its operator: `sub` (the subsidiary's user ID, §2.1), `username` (its name), `groups`, `rights` (its effective permissions), `grants` (the token's), `blocked`, `registered`, and an `operator` object with the primary account's `sub` and `username`. The MediaWiki-compatible `profile` route returns the same fields in the extension's shape, so a tool that greets the person by `username` greets the subsidiary; a tool that wants the person's own name reads `operator.username`. There is no `email` or `realname` field: the instance holds neither (§2.1, [0021](../decisions/0021-notifications.md) §3), and a tool that needs to reach the person notifies the subsidiary, which routes to the operator (§4.6).

### 7.3 Consumers are instance configuration

*Sources: [0025](../decisions/0025-oauth-server.md) §2.*

A **consumer** is a registered tool. Its record is a `config` record of kind **`consumer`** in the **instance** `config` partition ([0015](../decisions/0015-record-format-and-partition-registry.md) §3, [0028](../decisions/0028-tenancy-policy.md) §1; [23](23-configuration-and-registry.md)), keyed `consumer:{slug}`, holding: the slug; a display name and description; the developer's actor key (its **owner**); one or more redirect URIs, or `device` for a device-flow-only tool; whether the client is public or confidential; the **grants** it requests, from `docs/registry/grants.toml` (§5.3); a callback-is-prefix flag in the manner of MediaWiki's; and a **status**: `proposed`, `approved`, `disabled` or `rejected`. Config records are append-only, so a consumer's history is its record history and a change of redirect URI or grants is a new record.

**Registered once per instance, because a consumer is one thing.** Its redirect URI, its secret and its developer do not vary by tenant, and a developer should not register QuickStatements forty times on a forty-tenant farm. **Approval is also instance-level**: a holder of `mwoauthmanageconsumer` ([09](09-security-and-moderation.md)) moves a consumer from `proposed` to `approved`, `rejected` or `disabled`, and only an approved consumer may be authorized by anyone. Confidential clients' secrets are hashed into `private.oauth_consumer` and shown once at registration; the owner may rotate them. Who approves under each tenancy preset is in [08](08-tenants-and-instances.md).

**Enablement is per tenant.** A tenant `config` record of kind **`consumer-policy`**, in the shape of [0026](../decisions/0026-sitelinks.md) §3's lists, holds `allow` and `deny` lists of consumer slugs and, per slug, an optional `auto_approve` flag (§4.3). With no record, every approved consumer is available and none is auto-approved. A farm may write a `consumer-policy` template or lock it ([0028](../decisions/0028-tenancy-policy.md) §8), which is how an enterprise limits its tenants to the tools it has vetted.

A consumer whose owner vanishes (§3.2) is disabled; a disabled consumer's tokens stop working at once (§7.6). `Special:OAuthConsumers` lists consumers, their status and their requested grants, and is where registration and approval happen (§7.6).

### 7.4 Authorization and the consent page

*Sources: [0025](../decisions/0025-oauth-server.md) §3; [0057](../decisions/0057-web-tier.md) §13.*

The authorization server keeps its endpoints and their checks; its pages are pages of the site, as MediaWiki's `Special:OAuth/authorize` is a special page: the consent page, `Special:OAuth/device`, `Special:OAuthConsumers` and `Special:PendingSubsidiaries` are rendered by `triplespace-ui` over the OAuth routes ([18](18-api.md), [20](20-web-tier.md)).

1. **`/oauth/authorize`** (at both paths) validates the request: the client, the redirect URI, the PKCE challenge, the requested grants, the consumer's status and the tenant's `consumer-policy`. It stores the validated request under a **request handle** with a ten-minute lifetime, where authorization codes are kept, and answers `303` to `Special:OAuth/authorize?request={handle}`. A request that fails validation is answered by the API and never redirected to an unverified URI.
2. **The consent page** reads `GET /oauth/requests/{handle}`: the consumer, the grants on offer and the subsidiaries the person may choose. Only the primary account in whose session the handle was created may read it; anyone else gets `404`.
3. **The decision** is a form post to `POST /oauth/requests/{handle}/approve`, with the CSRF token, the chosen or new subsidiary and any narrowed grants, or to `POST /oauth/requests/{handle}/deny`. The API checks everything again, issues the code, and returns the consumer's redirect URL, which the web tier answers with `303`.

- **The device flow** joins at step 2: `Special:OAuth/device` posts the user's code to `POST /oauth/requests`, which returns the handle of the pending device authorization.
- **The consent and device pages cannot be framed:** they are sent with `frame-ancestors 'none'`.
- **Request handles, authorization codes and device codes survive a change of replica.** Without a shared cache they are kept in `private` through `triplespace-accounts`, as sessions are (§2.4), not in process, so that any replica of an API pool can finish a flow another began.

The consent page, `Special:OAuth/authorize`, is shown to a **primary account** with an interactive session; a subsidiary cannot reach it, since it cannot log in (§4.1), and a temporary account is refused. It shows the consumer's name and description, the grants requested, intersected with what the consumer was approved for, and **which subsidiary the tool will act as**:

- **An existing subsidiary** of the person, offered if it is **approved** (§4.3) and not retired. The tool then acts as an account the community has already reviewed, at whatever rate its groups allow.
- **A new subsidiary**, created here. The form suggests `{Operator}-{slug}` (`Example-quickstatements`), subject to the same name rules and `subsidiaries.name_pattern` and `subsidiaries.max_per_account` as §4.2, and creation requires `createaccount` as there. The instance appends the actor record with kind `bot`, the person as operator, and status **`pending`** (§4.3), and projects `newusers/create2` as for any subsidiary.

The person may also narrow the grants below what the consumer asked for, as MediaWiki's consent page allows. What results is an **authorization**: a refresh token and its first access token, both **credentials of the chosen subsidiary**, with **grants** = requested ∩ approved ∩ consented, stored in `private.oauth_token` beside the subsidiary's keys. A request made with a token has the effective permissions §5.3 gives a key's.

**One authorization per (subsidiary, consumer).** Authorizing the same consumer again for the same subsidiary replaces the earlier tokens. A subsidiary may be bound to several consumers, each with its own tokens and grants; the tag of §7.5 keeps their edits apart. A token acts in one tenant; the tenant side is in [08](08-tenants-and-instances.md).

### 7.5 Attribution and the consumer tag

*Sources: [0025](../decisions/0025-oauth-server.md) §4.*

Every record written with a token is attributed to the **subsidiary**, with `prov:actedOnBehalfOf` its operator as for any subsidiary (§4.6). The attestation part of the record ([0015](../decisions/0015-record-format-and-partition-registry.md) §1, as [0030](../decisions/0030-edit-filters.md) §5 widened it; [01](01-log-and-records.md)) carries the change tag **`oauth:{slug}`**, so a contributions page can show and filter which tool made an edit and the metadata graph can emit it. This is the tag 0030 §5 reserves for the OAuth server, and it corresponds to MediaWiki's `OAuth CID: n` with the slug in place of the number.

**API keys carry no tag.** A label is private state chosen by the operator for their own bookkeeping, and a tag is public and enters records. A consumer's slug is different in kind, since the consumer is registered, approved and listed publicly. An operator who wants to tell deployments apart uses one subsidiary per deployment, which is what subsidiaries are for.

The tag is written by the request path, not by the client: a client cannot omit it, add it to a request made with a key, or supply another consumer's slug. Edit filters ([0030](../decisions/0030-edit-filters.md) §2; [09](09-security-and-moderation.md)) see the tag in `tags` and `user_kind = bot`, so a filter can throttle or warn on a particular tool. `Special:Contributions` gains a tag filter row for `oauth:*`, and `Special:RecentChanges` already filters by tag ([0010](../decisions/0010-site-ui.md) §7; [19](19-site-ui.md)).

### 7.6 Management, revocation and log events

*Sources: [0025](../decisions/0025-oauth-server.md) §5, §2.*

**Connected applications**, a section of `Special:Account` ([0010](../decisions/0010-site-ui.md) §11; [19](19-site-ui.md)), Private, lists each authorization the person's subsidiaries hold: consumer, subsidiary, grants, authorized and last-used dates, and **Revoke**. A subsidiary's own user page gains no such list; authorizations are private state of the operator. `Special:OAuthConsumers` is the consumer registry: a developer registers and updates their own; a holder of `mwoauthmanageconsumer` approves, rejects and disables; everyone reads it. These pages are listed in [21](21-special-pages.md).

**Revocation is immediate**, as for keys: revoking an authorization marks its tokens revoked and drops every session opened with them, which is why sessions record the token ID (§2.4). Tokens are also revoked when the subsidiary is retired or transferred (§4.4, since the new operator did not consent), when the operator is blocked in a way that removes `edit` (they simply fail, since blocks reach subsidiaries, §4.5), when the consumer is disabled, and when the operator vanishes, which requires the subsidiary to have been retired or transferred first anyway.

**Log events.** The consumer lifecycle is public and is logged: `oauth/propose`, `oauth/update`, `oauth/approve`, `oauth/reject`, `oauth/disable`, with the consumer slug as target and the reason in the comment part, written to the **instance `log`** ([0046](../decisions/0046-primary-tenant.md) §4; [16](16-logs-feeds-and-notifications.md)): consumers are instance configuration, and their record must not move when the primary role does. **Authorizations and revocations are not logged**: an authorization is private state, like the issue of a key (§5.1), and nothing about a token is ever a log record. What is public is what the subsidiary then does, and its creation and approval, which `newusers/create2` and `rights/rights` already cover.

### 7.7 The instance as an OAuth client

*Sources: [0025](../decisions/0025-oauth-server.md) §1; [0067](../decisions/0067-proposals.md) §8; [0088](../decisions/0088-external-identity-providers.md) §2.*

**The instance is also an OAuth client of other wikis, for two purposes.** The first is login: a consumer registered for identity only, whose tokens are discarded once the person is known (§2.7; [0088](../decisions/0088-external-identity-providers.md) §2). The second: [0067](../decisions/0067-proposals.md) §6 ([14](14-discussions.md), [17](17-federation-and-publication.md)) has it obtain, as a separate authorization from login, an edit-scoped grant on the wiki a proposal is destined for, stored in `private.upstream_grant` and used only to push that person's proposals as that person; pushing needs a grant of one's own. The server role here and the client role there never share a credential, and the rule that a tool's edits are a subsidiary's holds on this side: a subsidiary may hold a grant of its own under its operator.

## 8. Preferences, private state and portability

*Sources: [0027](../decisions/0027-preferences-and-portability.md) §1, §2, §3, §4, §5; [0007](../decisions/0007-actor-identity.md) §8.*

### 8.1 One preference store, one key registry

*Sources: [0027](../decisions/0027-preferences-and-portability.md) §1; [0085](../decisions/0085-settings-and-preferences.md) §1, §2.2; [0086](../decisions/0086-theming.md) §4; [0094](../decisions/0094-accessibility-alternates.md) §5; [0122](../decisions/0122-credential-registries.md) §7.*

**A preference is a key–value pair owned by an account**, stored in `private.preference (actor_key, key, value jsonb, updated)`. The keys are registered in `docs/registry/preferences.toml` ([0015](../decisions/0015-record-format-and-partition-registry.md) §5; [23](23-configuration-and-registry.md)), each with a type, a default, a group and a description; an instance may add keys for features it adds. **A preference resolves, first match wins** ([0085](../decisions/0085-settings-and-preferences.md) §2.2): the account's own value; `preferences.defaults`, the tenant's map merged key by key over the instance's default for it ([23](23-configuration-and-registry.md) §3.1); the registry default. A key marked `follows = farm` belongs to the farm account under farm identity ([08](08-tenants-and-instances.md) §3.5), so every linked tenant account reads one value; a reader's own choice of interface language, label languages, time zone and date format does. A key marked `follows = choice`, as `ui.palette` and `ui.typeset` are, is the tenant account's unless the reader marks it **Use on every wiki**, which keeps it on the farm account; the tenant account's own value is read first ([0086](../decisions/0086-theming.md) §4). **The interface language and the label languages are marked `negotiated`**: without the reader's own choice, they come from the request, `uselang` first and then `Accept-Language` matched against the languages the interface has messages for, for readers who are not logged in too; only a request that names nothing usable falls to the tenant's default (for `language`, `site.language` unless `preferences.defaults` names another) and then the farm's ([0085](../decisions/0085-settings-and-preferences.md) §2.2). A key marked `browser` may be held in the browser of a reader who is not logged in ([19](19-site-ui.md) §2.7). The `group` of a key is its tab of `Special:Preferences` ([19](19-site-ui.md) §2.6). A value that is not registered, or does not fit its type, is refused. This is MediaWiki's `user_properties` table with `$wgDefaultUserOptions`, under a schema.

The keys the earlier ADRs scattered are gathered here:

| Key | Type | From |
|---|---|---|
| `language`, `label-languages` | language code; list of codes | [0010](../decisions/0010-site-ui.md) §11 |
| `ts-upstream-fold`, `ts-rc-syncs` | boolean | [0010](../decisions/0010-site-ui.md) §11, [0012](../decisions/0012-api-requirements.md) §4 |
| `autowatch.edit`, `autowatch.create`, `autowatch.post`, `autowatch.thread` | boolean | [0020](../decisions/0020-change-feeds.md) §3 |
| `autowatch.notify` | boolean: auto-watches carry `notify` | [0021](../decisions/0021-notifications.md) §2 |
| `feeds.period`, `feeds.syncs` | duration; boolean | [0020](../decisions/0020-change-feeds.md) §1–2 |
| `threads.visibility` | the rule of [0019](../decisions/0019-discussions.md) §6, as a map from status category and age to visible, collapsed or hidden | 0019 §6 |
| `notifications.{reason}.{channel}` | boolean, one key per cell of the matrix | [0021](../decisions/0021-notifications.md) §3 |
| `shapes.pins` | a map from property ID to shape (§8.2) | [0003](../decisions/0003-statement-ui.md) §3 |
| `credentials.name` | one line: the name a holder gives for their credentials, offered only on a credential registry ([25](25-credential-registries.md) §3) | [0122](../decisions/0122-credential-registries.md) §7 |
| `ui.mode`, `ui.contrast`, `ui.text-size`, `ui.vision`; `ui.palette`, `ui.typeset` | colour mode, contrast, text size and the colour-vision alternate, which follow the farm account; a palette and a type set, per wiki unless marked for every wiki | [0086](../decisions/0086-theming.md) §4; [0094](../decisions/0094-accessibility-alternates.md) §5 |
| `timezone`, `date-format`, `editor.font`, `rc.limit`, and the other MediaWiki options Triplespace honours | as in MediaWiki | [mediawiki-compat.md](../api/mediawiki-compat.md) |

**The notification matrix lives here**: `private.notification_pref` is retired, and the addressing projection ([16](16-logs-feeds-and-notifications.md)) reads `notifications.*` keys instead. The four auto-watch flags of [0020](../decisions/0020-change-feeds.md) §3 likewise; `private.watch` is unchanged.

Preferences belong to primary accounts. A subsidiary (§4) has none of its own; where a preference would matter for it, such as the interface language of a notification about it, the operator's applies. Temporary accounts have preferences for the life of the account, as MediaWiki's do.

### 8.2 Shape pins

*Sources: [0027](../decisions/0027-preferences-and-portability.md) §5.*

[0003](../decisions/0003-statement-ui.md) §3 lets an editor pin a shape for a property "for the whole instance or for one entity" ([19](19-site-ui.md)). The pin lives in two places by scope:

- **A viewer's own pin** is the preference `shapes.pins` (§8.1): a map from property ID, or `{entity}:{property}`, to a shape. It affects only that viewer.
- **A tenant-wide pin** is a `config` record of kind `view-pin`, keyed `view-pin:{property}` or `view-pin:{entity}:{property}` ([0015](../decisions/0015-record-format-and-partition-registry.md) §3; [23](23-configuration-and-registry.md)), written with `ts-config`. It is logged, ordered and rebuildable like every registry entry, and the UI's view switch shows it as the default with the viewer's pin, if any, on top.

Neither is a statement, which is what 0003 required.

### 8.3 What private state is, and which of it is portable

*Sources: [0027](../decisions/0027-preferences-and-portability.md) §2; [0007](../decisions/0007-actor-identity.md) §8, §3; [0100](../decisions/0100-email-addresses-and-verification-codes.md) §9.*

Everything in `private` ([03](03-storage-caches-and-search.md) §1.2, §4.16) belongs to one account, classified by whether it may leave the instance with that account:

| Class | State | Why |
|---|---|---|
| **Portable** | Preferences (§8.1); the watch set with `seen` and expiries ([0020](../decisions/0020-change-feeds.md) §3); contact details: the fediverse handle, with its verification state ([0021](../decisions/0021-notifications.md) §5, §8); subsidiary **metadata**: names, operator, key labels, grants, IP ranges and expiries, never secrets (§5.1); the inbox within its retention, with read state ([0021](../decisions/0021-notifications.md) §3) | Chosen by the person, about the person, useful on any instance |
| **Re-established, not carried** | Bindings (§2.1): the person logs in again and the identity provider proves who they are; API-key secrets and OAuth tokens (§5, §7): reissued; the password hash of the built-in issuer, `private.password` (§2.2): set again; the Atom watch token ([0020](../decisions/0020-change-feeds.md) §4): reissued; sessions; upstream OAuth grants (§7.7): reissued | Secrets are minted by an instance for itself, and a proof of identity is not transferable |
| **Never leaves** | IP addresses held for abuse handling and IP blocks (§2.3, [0016](../decisions/0016-permissions-and-access-control.md) §3); the notifier's private key ([0021](../decisions/0021-notifications.md) §5) | Not the person's, or bound to one instance |

**A login's email addresses** (§2.9) are in none of these classes: they belong to the login, which no tenant owns, and leave with no account ([0100](../decisions/0100-email-addresses-and-verification-codes.md) §9).

The classification is data: each `private` table is tagged in `triplespace-db`'s schema definition with its class, as a table comment `portability: {class}` that the crate checks against the live schema, and the export of §8.4 is generated from the tags, so a table added later cannot be forgotten. A table whose columns fall in two classes, as `api_key` does (portable metadata, a re-established secret), takes the stricter class, and the export reads only its portable columns. The privacy test of [0012](../decisions/0012-api-requirements.md) §8 ([09](09-security-and-moderation.md)) checks that nothing in the second or third class appears in a bundle.

### 8.4 The user data bundle

*Sources: [0027](../decisions/0027-preferences-and-portability.md) §3; [0100](../decisions/0100-email-addresses-and-verification-codes.md) §9.*

**Any account holder may download all of their portable state** as one document, and import one. The bundle is JSON with the payload type `scatter:v0/user-export`, versioned like every payload type ([01](01-log-and-records.md)), and documented in `docs/api/user-export.md`. It holds:

- the account's public identity: name, actor key, the instance's base URI and tenant slug, and the time of export;
- `preferences`: every set key;
- `watchlist`: target kind, target ID (with the entity's current canonical ID and, for pages and threads, the current title, so that a human can read it), `seen`, expiry, `notify`;
- `contacts`: the fediverse handle, with `verified`; email addresses belong to the login and are not in the bundle (§2.9);
- `subsidiaries`: for each, its name and actor key, and for each key its label, grants, IP ranges and expiry;
- `inbox`, optionally: the rows within retention, each as the activity row it points at plus reason and read state;
- a signature by the instance key ([0006](../decisions/0006-log-integrity-and-erasure.md) §6; [01](01-log-and-records.md)) over the bundle, so a receiving instance can tell an export from a forgery, and the holder can prove where it came from.

**Export** is `GET /account/export` and **Download my data** on `Special:Account` ([18](18-api.md), [19](19-site-ui.md)), rate-limited in the `account` class (§6.2). A bundle that would be large because of the inbox is produced by a job in `ops` and fetched when ready. **Import** is `POST /account/import`, holder only: preferences overwrite, the watch set is a union (an entity ID that does not resolve here is kept and reported), contacts are stored **unverified** and a verification message is sent ([0021](../decisions/0021-notifications.md) §4–5), subsidiaries are recreated as the importing account's with no keys, and inbox rows are stored read-only as history. An import is idempotent: importing the same bundle twice changes nothing.

**MediaWiki's forms stay.** `list=watchlistraw` and `action=watch` ([0020](../decisions/0020-change-feeds.md) §5) and `action=options` keep working; the bundle is the form that covers everything at once.

### 8.5 The private extract in a tenant move

*Sources: [0027](../decisions/0027-preferences-and-portability.md) §4; [0103](../decisions/0103-export-transfer-and-backup.md) §3, §7; [0124](../decisions/0124-hybrid-sealing.md) §3.*

A **cooperative** move ([0018](../decisions/0018-tenants.md) §10; [08](08-tenants-and-instances.md)) carries three things beside the bundle: the retention extract, the binding digest, and a **private extract**: for every account of the tenant, its user data bundle of §8.4 (inbox included), encrypted so that only the receiving instance can read it. The receiving instance supplies, with the public key it already supplies for the key-chain rotation, an **encryption key** for the move: a hybrid sealing key ([01](01-log-and-records.md) §8.6) made for this move and used for no other, never the instance's signing key. A classical key is refused, since no move predates the hybrid kind ([0124](../decisions/0124-hybrid-sealing.md) §3). The extract is sealed to it; the old instance keeps no copy once the move completes. The extract is sealed with the rest of the transfer ([08](08-tenants-and-instances.md) §6.2), and the binding digest's secret travels operator to operator; neither is ever in an export ([0103](../decisions/0103-export-transfer-and-backup.md) §3).

**Applied on reclaim.** A bundle is applied to an account when, and only when, that account is reclaimed by one of the three routes 0018 §10 gives, so nobody's settings appear under an account its holder has not yet proved is theirs. Contacts arrive **verified**, since the old instance had verified them and the move is cooperative; the fediverse handle's *follow* of the notifier has to be renewed, because the notifier is a new actor ([0021](../decisions/0021-notifications.md) §5), and the account page says so. Keys are not in the extract; the operator reissues them, after reclaiming their own account ([0024](../decisions/0024-subsidiary-accounts.md) §7).

**Unreclaimed accounts.** Bundles for accounts never reclaimed are deleted when the reclaim grace period ends, and the receiving instance logs the deletion count. An account can still be reclaimed afterwards; it simply arrives with defaults, and the person may import a bundle they downloaded themselves.

**Non-cooperative moves** have no private extract: `private` is not in backups the new operator can be handed responsibly, and what else such a move carries depends on its continuation: the visible form only when it is `unauthorized`, the tenant's restricted content too when its recovery keys sign it ([08](08-tenants-and-instances.md) §6.3; [0103](../decisions/0103-export-transfer-and-backup.md) §7). Self-service export and import (§8.4) are what a person has then, which is why **Download my data** exists at all and why the account page suggests it before a vanish (§3.2).

**Rehosting an instance whole** carries `private` with it ([0018](../decisions/0018-tenants.md) §10) and needs none of this.
