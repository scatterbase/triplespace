# 03. Storage, caches and search

This chapter describes where Triplespace's bytes live and how they are served: Postgres as the store of the log and of every projection the API and UI read, the four schemas and the roles that may read them, the `log` schema and its packed stored form, the `view` schema with one catalogue of every table later ADRs added to it, projections and their synchrony with the write path, the shared views and overlays that tenancy adds, the blob store, the cache layers and their keys, HTTP and response caching, and search on OpenSearch with its Postgres fallback. It assumes the log, records, partitions, erasure and integrity of [01](01-log-and-records.md), the graphs and RDF output of [02](02-graphs-rdf-and-query.md), the tenants of [08](08-tenants-and-instances.md) and the security model of [09](09-security-and-moderation.md); the crate map and the deployment profiles are in [22](22-crates-and-stack.md), bootstrap and bulk loading in [05](05-providers-and-ingest.md), and the web tier that sits in front of the API in [20](20-web-tier.md).

## 1. Postgres as the store

*Sources: [0013](../decisions/0013-postgres-storage.md) §1, §4; [0005](../decisions/0005-crate-organization.md) §4.4; [0033](../decisions/0033-backend-stack.md) §4.*

### 1.1 Postgres holds the log

*Sources: [0013](../decisions/0013-postgres-storage.md) §1.*

The log records of [0006](../decisions/0006-log-integrity-and-erasure.md) are rows in Postgres. The alternative, segment files on disk with Postgres holding only `(partition, offset)` pointers, is MediaWiki's external-storage split; it is not used, because every interactive write would then span two systems:

- appending the record;
- allocating its global revision ID ([0012](../decisions/0012-api-requirements.md) §2.1);
- checking the base offset ([0006](../decisions/0006-log-integrity-and-erasure.md) §8);
- writing the graph state the next composition reads, the activity row and the projections the write path itself reads (§6).

In one database, these are one transaction. Erasure becomes an `UPDATE`, compaction a `DELETE`, and backup, replication and point-in-time recovery are the database's.

**The segment file format stays.** `scatter-log` keeps a file format for two purposes:

- **export bundles** ([0006](../decisions/0006-log-integrity-and-erasure.md) §9), which `verify` reads without a database;
- **Scatterbase**, which may store its claim log in files.

`scatter-log` therefore defines a `LogStore` trait with two backends ([0005](../decisions/0005-crate-organization.md) §2). The record and header formats, the hash tags, the Merkle tree and the checkpoint format of 0006 are unchanged. What changes is where the bytes live.

**Segments are offset ranges.** A segment is the range `[n·2^k, (n+1)·2^k)` of a partition. It is sealed when every offset in the range has been appended and its manifest written. Nothing physical corresponds to it in Postgres. The file backend writes one file per segment, as before.

### 1.2 Four schemas and the roles that read them

*Sources: [0013](../decisions/0013-postgres-storage.md) §4, A121; [0111](../decisions/0111-creating-a-tenant-by-request.md) §3; [0118](../decisions/0118-enforcement-below-the-handler.md) §7.*

| Schema | Holds | Lifetime | Role that may read it |
|---|---|---|---|
| `log` | §2: partitions, records, Merkle nodes, checkpoints, manifests | Permanent. The source of truth. | The server, the ingester, `verify` |
| `view` | §4: every projection the API and UI read | Rebuildable from `log` at any time | The server |
| `private` | State that belongs to one account and has no public history: the accounts graph's binding index, password hashes for the built-in `password` issuer ([0007](../decisions/0007-actor-identity.md) A3), sessions' secrets, IP addresses held for abuse handling and IP blocks, when each binding was last used ([0007](../decisions/0007-actor-identity.md) §3, [0012](../decisions/0012-api-requirements.md) §5, [0016](../decisions/0016-permissions-and-access-control.md) §3); the watch set and its Atom token ([0020](../decisions/0020-change-feeds.md) §3); inboxes and read state ([0021](../decisions/0021-notifications.md) §3); email addresses, fediverse handles, and the ActivityPub keys and followers of the notifier and of every opted-in actor ([0021](../decisions/0021-notifications.md) §5, §8, [0022](../decisions/0022-federation.md) §6); subsidiaries' API keys, OAuth tokens and confidential consumers' secrets ([0024](../decisions/0024-subsidiary-accounts.md) §4, [0025](../decisions/0025-oauth-server.md) §8); every preference, including the notification matrix and the auto-watch flags ([0027](../decisions/0027-preferences-and-portability.md) §1); the IP row behind each edit-filter hit ([0030](../decisions/0030-edit-filters.md) §11). §5 lists the tables | Permanent; never exported. The portable part travels with an account as a user data bundle, and with a cooperative tenant move as a sealed private extract applied on reclaim ([0027](../decisions/0027-preferences-and-portability.md) §2–4); nothing else leaves ([0018](../decisions/0018-tenants.md) §10) | `triplespace-accounts`, `triplespace-notify` and, for `ap_key` and `ap_follower` only, `triplespace-federation` |
| `ops` | Projection positions and queued work (§6), the stream and cache epochs (§4.11, §9.4), job runtime state, the bootstrap coordinator's block table ([0013](../decisions/0013-postgres-storage.md) §9), the email and fediverse delivery queue ([0021](../decisions/0021-notifications.md) §8, [0022](../decisions/0022-federation.md) §7), and the asynchronous jobs that are not log jobs: large user-data exports ([0027](../decisions/0027-preferences-and-portability.md) §3), filter tests ([0030](../decisions/0030-edit-filters.md) §6) and property-wide constraint re-checks ([0031](../decisions/0031-property-constraints.md) §2) | Operational | The server, the ingester, the notifier |

**Privacy is enforced by grants.** The database role the public API connects with has no privilege on `private`. Only the accounts service ([0007](../decisions/0007-actor-identity.md) §10), the notifier ([0021](../decisions/0021-notifications.md) §10) and the federation service ([0022](../decisions/0022-federation.md) §13), for actor keys and followers, connect with a role that does; all three are holder-only services, and none serves a route that returns another account's rows. The OAuth server ([0025](../decisions/0025-oauth-server.md) §8) reaches `private` only through the accounts service. The privacy test of [0012](../decisions/0012-api-requirements.md) §8, which checks that no route returns private data, is backed by a check that no query outside those three crates can. Where a private set has to meet public data, as the watch set meets `view.activity`, the private side resolves to a list of identifiers and hands it to a query under the public role ([0020](../decisions/0020-change-feeds.md) §3); there is no cross-schema join. `pg_dump` for exports and verification bundles excludes `private` and `ops`.

**The roles are named** `ts_server` (the server and the ingester), `ts_accounts`, `ts_notify`, `ts_federation`, `ts_verify` (read-only on `log`) and `ts_provision` (the provisioner: `ts_server`'s grants on `log`, `view` and `ops`, as a member of `ts_server`, and the right to execute four functions that act as the database owner: `log.create_record_table` and `log.create_sequence`, which create a registered partition's record table and a tenant's sequence, `log.set_frozen`, which puts or removes the trigger that refuses inserts into a frozen partition, and `log.drop_tenant_storage`, which drops an erased tenant's record tables, sequences and checkpoints; [0111](../decisions/0111-creating-a-tenant-by-request.md) A1, A3; [08](08-tenants-and-instances.md) §1.4, [0111](../decisions/0111-creating-a-tenant-by-request.md) §3), created by `triplespace-db`'s migrations as `NOLOGIN` group roles that a deployment grants to its login roles; `ts_server` holds no privilege on `private`. `ts_server` also holds `MAINTAIN` on the tables of `log` and `view`, the accounts partition's record table included, so that the erasure worker can vacuum them ([01](01-log-and-records.md) §5.2; [0013](../decisions/0013-postgres-storage.md) A121): the privilege vacuums a table and shows none of its rows.

**Reads on a principal's behalf have a role of their own**, `ts_reader` ([0118](../decisions/0118-enforcement-below-the-handler.md) §7; [09](09-security-and-moderation.md) §9.6): `SELECT` on `view` and `log` and nothing else, so a read cannot write, and the one role to which the row-level security of §4.14 applies. The server takes its login as `TRIPLESPACE_READER_DATABASE_URL` (`--reader-database`); the API's handlers and the site's reads use it, and the write path, the projections and the job runners stay on `ts_server`. Without that URL reads connect as `ts_server`, as every part without a URL does, and nothing filters them at the database.

**Each part of the server connects as its own login** ([0013](../decisions/0013-postgres-storage.md) A99–A102). The deployment creates a login for each part and grants it the part's role. The server takes a URL for each:

| Part | Role | URL |
|---|---|---|
| The public API, the site's reads, the write path, settings saves, the projections' workers, the job runners but the followers' | `ts_server` | `TRIPLESPACE_DATABASE_URL` (`--database`) |
| The accounts service: sign-in, sign-out and sign-up, external logins and their OAuth clients, account requests, renames and name tombstones, preferences, the watch set, the inbox as its holder reads it, challenges and rate limits, the logins a settings save that changes how people log in is checked against, and the job runner that runs the followers, each of which reads its upstream password ([0013](../decisions/0013-postgres-storage.md) A103) | `ts_accounts` | `TRIPLESPACE_ACCOUNTS_DATABASE_URL` (`--accounts-database`) |
| The notifier: addressing, which writes inboxes, and email delivery | `ts_notify` | `TRIPLESPACE_NOTIFY_DATABASE_URL` (`--notify-database`) |

**A request's caller is found without the accounts service.** Every request turns its session cookie or bearer key into an account, through two functions in `ops` that read `private` as their owner and return the account and nothing else: `ops.caller_session`, which also notes the session's use and ends one whose bot password was revoked, and `ops.caller_key`, which compares the secret's hash in the database, so that no stored hash leaves it. The public API's role may call them and still may not read `private.session` or `private.api_key` (A101).

A part without a URL of its own connects with the public API's. A single URL naming the owner, as a local install has, therefore still works, but the database then holds no part to its role, and the server says so when it starts. **A request holds one connection to each pool it uses** ([0013](../decisions/0013-postgres-storage.md) A118): every time it asks a part's pool for a connection, it is given the same one, until the request ends. A unit of work it opens (a write, a settings save, a projection's first build) runs on that connection, and so do the reads made while the unit is open, inside its transaction; a unit opened while another is open on the connection takes a connection of its own. A request therefore never waits on a pool for a second connection while holding the first, which would deadlock once as many requests held one as the pool has. An Action API action of the accounts service runs on its connection throughout, so that its records and its `private` rows are one transaction; a public action that needs the accounts service for one step (a token's anonymous session, `meta=userinfo`'s preferences, the watch flag on a page) uses the request's connection to the accounts service for it. A job run holds its connections the same way. The notifier's catch-up after a write is the exception: it reads on a connection of its own, one catch-up at a time. A connection is waited for at most 30 seconds; a request that waits longer fails rather than hangs. A settings save is the public API's; when it changes how people log in, its checks read the logins and OAuth clients they weigh through a connection of the accounts service, and the settings in the save's own unit of work. The job runners run import and revert jobs, which write public partitions only; an adoption, which appends to accounts partitions, is run by the command line until it joins the queue. Forwarder keys are in `ops`, not `private`: they belong to no account, and the public API checks one on every forwarded request (`0037_forwarder_key_ops`). `triplespace`, the command line, connects as the owner, which migrates, creates tenants and rebuilds.

The roles hold what those parts need beyond 0004's grants: `ts_accounts` the sequences in `private` (instance logins are numbered by one), and `ts_notify` `SELECT` on `private.preference`, since the notification matrix and the auto-watch flags are preferences (`0035_service_grants`). A bulk append copies into the partition's own table, not `log.record`, since Postgres refuses `COPY FROM` into a table under row-level security for a role it applies to; the child table's grants decide who may write it.

**The roles and grants converge on every migration run** ([0013](../decisions/0013-postgres-storage.md) A97). Roles belong to the Postgres server, not the database, so `pg_dump` does not carry them, and a database restored onto another server keeps its `ops.migration` rows while lacking the roles those migrations made. `triplespace migrate`, and every other run of the migration runner, therefore creates any of the five roles the server lacks before it applies a migration, and ends by giving again every grant the migrations give, then each log partition's own (the accounts partition's exclusion included), in one transaction. Each partition's grant is also given when the partition is created. The grants are the binary's, not the dump's: a restore is `pg_restore --no-owner --no-privileges` followed by `triplespace migrate`, run as the role that will own the objects and with `CREATEROLE` the first time on a new server ([08](08-tenants-and-instances.md) §6.7).

**The accounts partition is in `log`.** Bindings are log records ([0007](../decisions/0007-actor-identity.md) §8), and they keep their `logged` integrity. Their child table is in the `log` schema, granted to the accounts role alone, and since Postgres checks privileges only on the table a query names, the parent `log.record` hides its rows by row-level security ([0013](../decisions/0013-postgres-storage.md) A98): `ts_accounts` reads and writes every row, and `ts_server`, `ts_notify`, `ts_federation` and `ts_verify` every row outside a partition named `accounts`, by an uncorrelated `NOT IN` over `log.partition` that Postgres hashes once a query, so that its cost does not grow with the number of tenants and partition pruning is unchanged. The owner, which every service connects as today, bypasses it. `triplespace migrate` re-creates either policy where a restore left it out ([08](08-tenants-and-instances.md) §6.7).

### 1.3 Storage contracts

*Sources: [0005](../decisions/0005-crate-organization.md) §4.4.*

`scatter-quadstore` is the storage contract from Scatterbase's plan: `lookup(s, p, o, g)` with wildcards, and since [0032](../decisions/0032-sparql-update-stream.md) §9 `apply(deleted, inserted)`. Scatterbase's drivers implement it, and it is Scatterbase's serving store. In Triplespace it is a consumer of `view.rdf_delta` ([0013](../decisions/0013-postgres-storage.md) §8): an instance that wants a local SPARQL endpoint applies the same deltas the SPARQL Update stream serializes, and nothing reads from it but the query service of [0059](../decisions/0059-query-service.md) §1.

Triplespace's serving store is the `view` schema (§4). It is not a shared seam. Scatterbase has no need of it, and its tables are Wikibase-shaped by design.

`LogStore` in `scatter-log` is the third contract, and the one both products share fully ([0005](../decisions/0005-crate-organization.md) §4.2).

Extra access paths, such as claim retrieval or chain traversal, are separate traits in the crates that need them. They are not added to `scatter-quadstore` or `LogStore`.

### 1.4 Version, driver, queries, migrations and queues

*Sources: [0033](../decisions/0033-backend-stack.md) §4.*

- **Version:** 17 is the minimum; 18 is the target. The schema uses features from 15 and later (`UNIQUE NULLS NOT DISTINCT`), 14 (lz4 TOAST) and none from extensions. **No Postgres extension is required**, so the small profile runs on any managed Postgres.
- **Driver:** `tokio-postgres` with `deadpool-postgres` for pooling. It gives binary `COPY` for bootstrap ([0013](../decisions/0013-postgres-storage.md) §9), pipelining, and exact control of the append transaction and its row lock (§2.1). A URL with `sslmode=require` connects over TLS, rustls with the platform's roots, so a managed Postgres that refuses plaintext is reached directly; `disable` and the default `prefer` connect in plaintext ([0033](../decisions/0033-backend-stack.md) A25). `LogStore` is itself asynchronous, because the append shares the write path's transaction (§6), and a blocking caller drives it with an executor instead.
- **Queries:** hand-written SQL in each owning crate. No ORM. Query shapes are checked by integration tests against a real database ([0033](../decisions/0033-backend-stack.md) §15), not by compile-time macros, because several crates share one schema and migrations run in a fixed cross-crate order.
- **Migrations:** each owning crate embeds its SQL files ([0005](../decisions/0005-crate-organization.md) rule 9). A small runner in `triplespace-db` applies them in 0005's build order, each in its own transaction, and records each with a checksum in `ops.migration`; a recorded migration whose SQL has changed is refused, since a schema change is a new migration, never an edit. `instance create` runs it on a new database and `triplespace migrate` on an existing one; `triplespace status` lists pending migrations, and `triplespace-server` refuses to start on a database behind the migrations it carries, naming them, rather than answer reads with internal errors ([0033](../decisions/0033-backend-stack.md) A20). A database that records a migration the binary lacks was migrated by a newer binary: the server refuses to start on it and the runner to migrate it, since neither knows its schema ([0033](../decisions/0033-backend-stack.md) A31). `refinery` is an acceptable substitute if the in-house runner stops being small.
- **Queues and background work:** `ops` tables claimed with `FOR UPDATE SKIP LOCKED`, woken with `LISTEN/NOTIFY`. This covers the ActivityPub delivery queue ([0021](../decisions/0021-notifications.md)), exports ([0027](../decisions/0027-preferences-and-portability.md)), filter tests ([0030](../decisions/0030-edit-filters.md)), constraint re-checks ([0031](../decisions/0031-property-constraints.md)) and jobs ([0012](../decisions/0012-api-requirements.md)). No broker.

## 2. The `log` schema

*Sources: [0013](../decisions/0013-postgres-storage.md) §2, §6.*

### 2.1 Partitions and records

*Sources: [0013](../decisions/0013-postgres-storage.md) §2; [0058](../decisions/0058-packed-record-storage.md) §2; [0083](../decisions/0083-write-path-in-three-tiers.md) §1, §5.*

```sql
CREATE TABLE log.partition (
  partition     bigint PRIMARY KEY,            -- 64 random bits, fixed at creation (0018 §2); 0 is the instance config
  tenant        text,                          -- tenant slug, or NULL for an instance partition (0018 §2)
  name          text NOT NULL,                 -- "local", "mirror/wikidata", "pages", …
  graph_iri     text NOT NULL,                 -- {base}/graph/{name} (0015 §5)
  history       text NOT NULL,                 -- full | latest            (0002 §2)
  integrity     text NOT NULL,                 -- logged | hashed          (0006 §4)
  export        text NOT NULL,                 -- public | internal | private (0005 §4.1, 0007 §8)
  segment_k     smallint NOT NULL,             -- segments hold 2^k records (0006 §5)
  hash          text NOT NULL,                 -- named in the partition's graph: record in config (0006 §2, 0015 §3)
  next_offset   bigint NOT NULL DEFAULT 0,
  origin        text,                          -- the origin line its checkpoints are signed under, fixed at creation (0006 A33)
  UNIQUE (tenant, name)                        -- the registry key of 0018 §2
);

CREATE TABLE log.record (
  partition     bigint   NOT NULL REFERENCES log.partition,
  "offset"      bigint   NOT NULL,
  appended_at   bigint   NOT NULL,             -- µs since the epoch, UTC   (header 3)
  payload_type  text     NOT NULL,             --                          (header 4)
  key           text,                          -- identifier, never content (header 5)
  commitment    bytea    NOT NULL,             -- root over the part leaves, 32 bytes (header 6, 0015 §1)
  revid         bigint,                        -- global or provider-ranged revision ID (header 7, 0015 §2)
  logid         bigint,                        -- global log ID (header 8, 0015 §2)
  page_id       bigint,                        -- page ID of the key, carried forward (header 9, 0015 §2)
  header        bytea    NOT NULL,             -- the canonical CBOR header, the Merkle preimage
  leaf          bytea    NOT NULL,             -- H(0x00 ‖ header)
  body          bytea    NOT NULL,             -- canonical CBOR; an erased part is [null, leaf] (0015 §1)
  erased        smallint NOT NULL DEFAULT 0,   -- bitmask of erased parts (0015 §7)
  erased_by     bigint,                        -- offset of the latest erase record touching this row
  PRIMARY KEY (partition, "offset")
) PARTITION BY LIST (partition);
```

Packed storage (§3) adds `storage` to `log.partition` and `codec` and `dict` to `log.record`; the `ALTER TABLE` statements are in §3.2.

- **One child table per log partition**, which since [0018](../decisions/0018-tenants.md) §2 means one per tenant partition as well as one per shared partition. Compaction, vacuum, bootstrap loading and index choice are then per partition. A mirror partition under `latest` carries an index on `(key, "offset" DESC)` for compaction and the version cursor. The local partition carries the same index for base-offset checks. Every partition is autovacuumed after 1% of its rows are dead or newly inserted, not Postgres's default fifth, as are `log.merkle_node` and the views that grow with a mirror ([0013](../decisions/0013-postgres-storage.md) A104). Whether small tenants should share physical tables is open in 0018.
- **The header columns are denormalized from `header`.** The CBOR bytes are the preimage that `leaf` and every proof are computed over. The columns exist so that the header can be queried without decoding. A test checks that re-encoding the columns reproduces the bytes. `revid`, `logid` and `page_id` are header fields 7–9 ([0015](../decisions/0015-record-format-and-partition-registry.md) §2), so they are inside the Merkle tree.
- **Bodies use TOAST with `lz4` compression in a `plain` partition.** Canonical CBOR compresses well, and `lz4` decompresses fast enough for the read path. Bodies are never queried inside the database; they are decoded by the server. A `packed` partition (§3) stores each body instead as zstd, against a dictionary trained per dedup domain, over a packed form in which repeated subtrees (references, qualifier sets and, under `full` history, whole statements) are fragment references into `log.fragment`; `log.partition` gains `storage`, `log.record` gains `codec` and `dict`, and `log.fragment_domain`, `log.fragment` and `log.dict` hold the domains, fragments and dictionaries. The packed form is physical: the body is rebuilt byte for byte, and every rebuilt body, plain or packed, is checked against `commitment` before it is used.
- **A body is never `NULL`.** Under [0015](../decisions/0015-record-format-and-partition-registry.md) §1 erasure is per part, and an erased part is rewritten as `[null, leaf]` so the commitment still verifies. `erased` records which parts are gone; a fully erased record has every bit set. Which `erase` record removed which part is recoverable from the `erase` records themselves, which name their targets and parts; `erased_by` is a convenience for the gap row of [0010](../decisions/0010-site-ui.md) §5.2 and holds the latest one.

**Offsets are allocated in the appending transaction.** The transaction locks the partition's row in `log.partition`, takes `next_offset`, inserts, and advances it. A rollback releases the offsets, so the sequence stays gapless as [0006](../decisions/0006-log-integrity-and-erasure.md) §3 requires. Appends to one partition are serialized by that lock. **The lock covers the append and nothing more**: what tier 1 of §6.2 does (normalize, evaluate filters, check the base against the local graph, allocate IDs, append, write the written graph's state, write the activity row) is a function of the written record alone, and nothing composes while the lock is held, so the interactive ceiling of a partition is its append rate, not its projection rate. That is the right behaviour for the local partition, where edits must be ordered. A bulk job writing into a live partition takes the lock **once per block**, and a bootstrap into an empty partition takes it once per block as well ([05](05-providers-and-ingest.md); [0013](../decisions/0013-postgres-storage.md) §9); the three write modes are set out in §6.2.

**No partition but `config` has a genesis record.** A partition's name, hash function, `k` and policies are its `graph:` record in `config`, which an export bundle carries; the `hash` column above is denormalized from it.

### 2.2 Merkle nodes, checkpoints and manifests

*Sources: [0013](../decisions/0013-postgres-storage.md) §2, A123; [0123](../decisions/0123-anchors-and-beacons.md) §7.*

**Merkle nodes are persisted.**

```sql
CREATE TABLE log.merkle_node (
  partition bigint   NOT NULL,
  level     smallint NOT NULL,                 -- 0 is the leaf level
  index     bigint   NOT NULL,
  hash      bytea    NOT NULL,
  PRIMARY KEY (partition, level, index)
);
```

An inclusion proof for a record in a partition of 10^8 records needs 27 sibling hashes. Recomputing them from leaves would read millions of rows; reading them from this table reads 27. In a `hashed` partition, each segment's tree is stored the same way and stands alone.

**Several processes append.** The tree's right edge is not cached across appends: the appending transaction reads it from this table under the append lock of §2.1, and only complete subtrees are persisted, so the interior nodes on the right edge are rewritten by each append (O(log n) row updates per edit) and no process relies on an in-memory copy.

**Checkpoints and manifests** are rows, not files. [0006](../decisions/0006-log-integrity-and-erasure.md) §6 says checkpoints are "stored beside their partition"; a table is beside the partition.

```sql
CREATE TABLE log.checkpoint (                   -- logged partitions only
  partition   bigint   NOT NULL,
  tree_size   bigint   NOT NULL,
  root        bytea    NOT NULL,
  key_id      text     NOT NULL,               -- the signed-note key hash of the signing key, 8 hex digits (0006 §6)
  signed_note text     NOT NULL,               -- the C2SP note, verbatim
  written_at  timestamptz NOT NULL,
  PRIMARY KEY (partition, tree_size)
);

CREATE TABLE log.segment_manifest (
  partition   bigint   NOT NULL,
  segment     bigint   NOT NULL,
  root        bytea    NOT NULL,
  signed_note text     NOT NULL,
  sealed_at   timestamptz NOT NULL,
  PRIMARY KEY (partition, segment)
);
```

A manifest is signed once and is never re-signed, and no manifest lists a manifest it replaces. **A `hashed` partition has segment manifests only.** Its "checkpoint" at the end of a job is the manifest of the last sealed segment together with an unsigned head offset; records in the open segment are uncommitted until the segment seals; `log.checkpoint` rows exist for `logged` partitions only. **Checkpoints are signed by the projection worker**, under an advisory lock per partition, and that worker is the only process that holds the instance key; the API processes append and never sign.

`GET /record/{partition}/{offset}/checkpoint` ([0012](../decisions/0012-api-requirements.md) §5) is `SELECT min(tree_size) WHERE tree_size > offset` on a `logged` partition, and the last sealed segment's manifest on a `hashed` one.

**Anchor proofs and beacons** ([01](01-log-and-records.md) §4.4, §4.5; [0123](../decisions/0123-anchors-and-beacons.md) §7; [0013](../decisions/0013-postgres-storage.md) A123) are rows beside the checkpoints. A proof is kept for each checkpoint or manifest submitted to each anchor, and is rewritten as it completes; a beacon is kept for each value fetched, and each partition's row notes the height of the last beacon one of its records carried.

```sql
CREATE TABLE log.anchor (
  partition    bigint NOT NULL,
  tree_size    bigint,                          -- the checkpoint anchored, or
  segment      bigint,                          -- the segment whose manifest is
  anchor       text   NOT NULL,                 -- its name in integrity.anchors
  kind         text   NOT NULL,
  digest       bytea  NOT NULL,                 -- SHA-256 of the signed note
  proof        bytea  NOT NULL,                 -- in the kind's own format
  state        text   NOT NULL,                 -- pending, complete, failed
  height       bigint,                          -- the block a complete proof ends in
  proven_at    timestamptz,                     -- that block's time
  submitted_at timestamptz NOT NULL,
  CHECK ((tree_size IS NULL) <> (segment IS NULL)),
  UNIQUE NULLS NOT DISTINCT (partition, tree_size, segment, anchor)
);

CREATE TABLE log.beacon (
  kind    text   NOT NULL,
  height  bigint NOT NULL,
  hash    bytea  NOT NULL,
  seen_at timestamptz NOT NULL,
  PRIMARY KEY (kind, height)
);
```

Neither table is built.

### 2.3 Global revision, log and page IDs

*Sources: [0013](../decisions/0013-postgres-storage.md) §6, A109, A119; [0015](../decisions/0015-record-format-and-partition-registry.md) A70.*

[0012](../decisions/0012-api-requirements.md) §2.1 asks for one sequence for revisions and one for log events, assigned at append and stored in the record. Postgres sequences do this, one set per tenant ([0018](../decisions/0018-tenants.md) §2), since MediaWiki clients expect one sequence per wiki. Each is named for its tenant, `log."{tenant}.revision_id"`, and the instance's are under `instance` (`log."instance.page_id"`); below, `log.revision_id` and the like are short for the tenant's own ([0013](../decisions/0013-postgres-storage.md) A119):

- `log.revision_id` is taken for every record appended to a partition whose records are this tenant's revisions: `local` and `pages`, except an adopted revision, which carries the source wiki's own (below). It is written to header field 7 and to `log.record.revid` in the appending transaction.
- `log.log_id` is taken for **every** record in the tenant's `local`, `pages`, `log` and `actors` partitions, whether or not the catalogue of [16](16-logs-feeds-and-notifications.md) projects it as a log event ([0011](../decisions/0011-logs.md) §6.1), written to header field 8 and `log.record.logid` at append.
- `log.page_id` is taken the first time a key is written in one of the tenant's own partitions, and every later record for that key repeats it in header field 9 ([0015](../decisions/0015-record-format-and-partition-registry.md) §2). It is never derived from replay order, and it stays below 2^40. Talk pages take theirs from the same sequence through the thread record that first attaches to them ([0019](../decisions/0019-discussions.md) §2).
- Mirror records take a **provider-ranged** revision ID, `provider_number << 40 | n` ([0015](../decisions/0015-record-format-and-partition-registry.md) §2), computed by the writer with no allocation. **A mirrored entity's page ID is provider-ranged the same way**: `provider_number << 40 | upstream page ID` where the provider publishes one, as Wikidata does, and `provider_number << 40 | mirror offset` otherwise, computed by the writer from the record in hand, with no allocation and no read of `view` to mint a hashed header field. A page served by a page repository takes `provider_number << 40 | upstream page ID` in the same way ([0052](../decisions/0052-page-repositories-and-title-inheritance.md) §6). The sub-2^40 range of the page ID space is therefore the tenant's own sequence, and one `pageid` space covers local pages, local entities and mirrored entities on a tenant without collision (§4.5). Provider numbers and entity-source numbers are small enough that every ranged ID stays below 2^53 ([01](01-log-and-records.md) §2.5).
- Local entity IDs come from one more set of per-tenant sequences, one per minted entity type (`log.item_id`, `log.property_id`, …), taken in the appending transaction as Wikibase's `wb_id_counters` are; the ID blocks of [0002](../decisions/0002-source-graphs-and-mass-ingest.md) §8.5 reserve ranges from them. An adoption sets every sequence here, entity, page, revision, log and user IDs, past what the source wiki consumed, records the floors in its job record, and supplies `page_id` for adopted records, and `revid` for adopted revisions, rather than taking them ([0035](../decisions/0035-adopting-a-wikibase.md) §4).

**The instance's own sequences** live under the reserved tenant name `instance`, which no tenant may take as its slug: `log."instance.job_id"` for job IDs ([0011](../decisions/0011-logs.md) §6.3), `log."instance.log_id"` and `log."instance.page_id"` for records in the instance partitions, and one `log."instance.{type}_surrogate"` per keyed type ([0009](../decisions/0009-keyed-entity-types-and-domain.md) §7). A page ID taken from `log."instance.page_id"` is ranged like a mirrored entity's, `8191 << 40 | n`, in a range no provider is assigned, so it never collides with a tenant's page IDs below 2^40 ([0015](../decisions/0015-record-format-and-partition-registry.md) A70). Per-tenant sequences also include `log."{tenant}.user_id"` ([0007](../decisions/0007-actor-identity.md) §3) and `log."{tenant}.actor_surrogate"`, from which the tenant mints the surrogates `actor:{n}` ([0007](../decisions/0007-actor-identity.md) §5; [07](07-actors-and-accounts.md) §1.4).

**Surrogates** are allocated in the appending transaction under an advisory lock on `(keyed_type, key)`, and the mapping record that binds the surrogate to its key is appended in the same transaction as the first record that uses it, so two writers racing on one key cannot mint two surrogates and no record is ever keyed to a surrogate the log does not map. Bulk jobs reserve surrogate blocks from the sequence as they reserve entity ID blocks. A mapping is erased only when no live record in any partition is keyed to the surrogate.

The IDs are inside the hashed header, so an inclusion proof covers them, an export bundle needs no sidecar, and an erased record keeps them.

## 3. Packed record storage

*Sources: [0058](../decisions/0058-packed-record-storage.md) §1, §2, §3, §3.1, §4, §5, §6, §9, §10, A4.*

**What is built.** Only the `plain` stored form: every row of `log.record` holds its body as canonical CBOR, which Postgres compresses with `lz4`, and every read checks it against its commitment (§3.1). The rest of this section is the design, none of it built yet: the `storage`, `codec` and `dict` columns and the fragment and dictionary tables (§3.2), fragments and dictionaries (§3.3–§3.5), packed reads (§3.6), candidates and sweeps (§3.7), and `storage pack`, `storage measure` and `repack` (§3.8). Every partition is `plain`, as §3.8 already makes the default until 0058's Q1 is measured ([0058](../decisions/0058-packed-record-storage.md) A4).

**A key's page ID is looked up in its tenant's partitions only.** A write that needs the page ID a key already carries reads `log.record` once for each of the tenant's partitions and the shared ones, the partition as the read's parameter, so that only their record tables are opened; a join to `log.partition` opened every tenant's ([0013](../decisions/0013-postgres-storage.md) A109).

### 3.1 Stored form and logical form

*Sources: [0058](../decisions/0058-packed-record-storage.md) §1, A4 (shared with [01](01-log-and-records.md)).*

A record's **logical form** is what [0015](../decisions/0015-record-format-and-partition-registry.md) §1 and payloads.md define: the header and the body of salted parts, in canonical CBOR. Everything that hashes, signs, proves, exports or crosses a wire uses the logical form: leaves, commitments, content hashes, checkpoints, inclusion proofs, bundles, the `segments` backend, `LogStore::read` and `scan`, and every API. The logical form itself is the subject of [01](01-log-and-records.md).

A record's **stored form** is how `scatter-log-postgres` keeps the body in `log.record`. It is physical: the body is rebuilt from it byte for byte, and nothing outside the store can tell which form a row uses. Changing the stored form is never a format version. A partition may hold rows in several stored forms at once, and `repack` (§3.8) converts rows between them.

**Every read checks the commitment.** When a stored body is rebuilt, the store recomputes each present part's leaf and the commitment, and compares the result with the commitment in the row's header (field 6, which the `commitment` column copies). This costs one SHA-256 pass over a few kilobytes, a few microseconds. A mismatch is refused as a record error and never served. A packing bug, a damaged dictionary or a wrongly deleted fragment would therefore fail loudly on the first read, never silently. A `plain` row is checked the same way, and that check is what is built ([0058](../decisions/0058-packed-record-storage.md) A4).

### 3.2 Schema additions

*Sources: [0058](../decisions/0058-packed-record-storage.md) §2.*

```sql
ALTER TABLE log.partition
  ADD COLUMN storage text NOT NULL DEFAULT 'plain';   -- plain | packed (§9)

ALTER TABLE log.record
  ADD COLUMN codec smallint NOT NULL DEFAULT 0,       -- 0 plain: body is the logical body
                                                      -- 1 packed: body is zstd(packed body), §3–4
  ADD COLUMN dict  integer;                           -- the log.dict a packed body was compressed with, or NULL

CREATE TABLE log.fragment_domain (                    -- §8: one per dedup scope
  domain    integer PRIMARY KEY,
  scope     text    NOT NULL UNIQUE,                  -- '' for the instance's shared partitions, else a tenant slug
  key       bytea   NOT NULL,                         -- 32 random bytes that key fragment references (§3)
  body_dict integer,                                  -- current dictionary for bodies, or NULL
  frag_dict integer,                                  -- current dictionary for fragments, or NULL
  epoch     integer NOT NULL DEFAULT 0,               -- bumped when a sweep starts (§6)
  sweeping  boolean NOT NULL DEFAULT false
);

CREATE TABLE log.fragment (                           -- §3
  domain    integer NOT NULL,
  ref       bytea   NOT NULL,                         -- 16 bytes
  bytes     bytea   NOT NULL,                         -- zstd of the subtree's packed CBOR
  dict      integer,                                  -- the log.dict it was compressed with, or NULL
  shared    boolean NOT NULL DEFAULT false,           -- more than one append has used it (§6)
  epoch     integer NOT NULL,                         -- the domain epoch when it was last written or pinned
  PRIMARY KEY (domain, ref)
) PARTITION BY LIST (domain);

CREATE TABLE log.dict (                               -- §4; immutable
  dict       integer PRIMARY KEY,
  domain     integer NOT NULL,
  purpose    text    NOT NULL,                        -- body | fragment
  bytes      bytea   NOT NULL,
  sha256     bytea   NOT NULL,
  trained_at timestamptz NOT NULL,
  samples    integer NOT NULL
);

CREATE TABLE ops.fragment_candidate (                 -- §6: possibly unreferenced fragments
  domain integer NOT NULL,
  ref    bytea   NOT NULL,
  PRIMARY KEY (domain, ref)
);
```

The section references in the comments are to [0058](../decisions/0058-packed-record-storage.md); its §8, domains and tenants, is in [08](08-tenants-and-instances.md).

- **The child table of a packed partition sets `body` to `STORAGE EXTERNAL`,** so TOAST never tries to recompress zstd output. `log.fragment`'s children do the same for `bytes`. A plain partition keeps `lz4` as before.
- **Fragments, dictionaries and domains belong in the `log` schema.** Bodies cannot be rebuilt without them, so they share the log's backup and recovery point and the read grants of `ts_server` and `ts_verify` (§1.2). They are never exported: bundles carry logical bytes.
- **Fragments have one child table per domain,** so a tenant's fragments are dropped, vacuumed and sized on their own.

### 3.3 Fragments

*Sources: [0058](../decisions/0058-packed-record-storage.md) §3.*

A **packed body** is the logical body with zero or more subtrees inside present parts replaced by **fragment references**. Erased parts (`[null, leaf]`) are left as they are.

- **A reference** is CBOR tag `0x54530001` wrapping a 16-byte string. Canonical CBOR has no tags (payloads.md §1), so a tag in stored form is unambiguous. The tag is never registered, and it never appears outside `log.record` and `log.fragment`.
- **`ref`** is the first 16 bytes of HMAC-SHA-256 under the domain's `key`, computed over the subtree's **logical** bytes (with nested references expanded). A ref therefore does not depend on how the subtree's own children were packed. Being keyed, refs cannot be computed or probed without the key, and colliding inputs cannot be crafted. At 128 bits, accidental collisions are negligible: about 10⁻¹⁵ expected at 10¹² distinct fragments. Any collision, accidental or not, is still caught by §3.1's commitment check.
- **A fragment's `bytes`** are the subtree's canonical CBOR, packed in turn: a statement fragment can refer to its reference fragments. Rebuilding splices bytes recursively. Because canonical CBOR is compositional (a map's encoding is its header followed by its encoded pairs), splicing reproduces the logical bytes exactly, with no re-encoding. The depth limit is 4.
- **The packer is generic.** `scatter-log` walks CBOR by path pattern and knows nothing about Wikibase. The Wikibase knowledge lives in the registry file, so that file can change at any time, and `repack` (§3.8) applies the change to old rows.

**Which subtrees become fragments** is registry data. `docs/registry/fragments.toml` is authoritative and gives path patterns per payload type, a `history` condition and `min_bytes`. It lists:

| Payload type | Path | History | What |
|---|---|---|---|
| `scatter:v0/changeset` | `/**/claims/*/*/references/*` | any | One reference: `snaks`, `snaks-order`, `hash` where kept |
| `scatter:v0/changeset` | `/references/*/*` | any | One reference added by an `add` op |
| `scatter:v0/changeset` | `/**/claims/*/*/qualifiers` | any | A statement's qualifier map |
| `scatter:v0/changeset` | `/**/claims/*/*` | `full` | A whole statement, GUID included, which repeats across one entity's revisions |

A subtree is packed only if it encodes to at least `min_bytes` (64 initially). A reference costs 22 bytes (a 5-byte tag head, a 1-byte string head and 16 bytes of ref), so anything smaller is cheaper inline. Repeats inside one record are packed once. Statement fragments are limited to `full` partitions: in a `latest` partition every statement GUID is unique to its entity and every edit replaces the statement, so a fragment for it would save nothing and become garbage on the next compaction.

### 3.4 Writing a packed record

*Sources: [0058](../decisions/0058-packed-record-storage.md) §3.1.*

Inside the appending transaction (§6), after the logical record is sealed (header, leaf and commitment unchanged), a packed partition:

1. reads its domain's row (`epoch`, `sweeping`, `body_dict`, `frag_dict`), one cached heap page;
2. packs the body bottom-up, computing each ref locally;
3. writes the fragments:
   - **No sweep running:** a ref the process holds in its *known-shared* cache (§9.5) for the current epoch is skipped. Every other ref goes through `INSERT … ON CONFLICT (domain, ref) DO NOTHING RETURNING ref`. Refs that conflicted are marked with `UPDATE log.fragment SET shared = true WHERE domain = $d AND ref = ANY($conflicted) AND NOT shared`, which locks only rows that are not yet shared. That is at most once in each fragment's life, so a popular reference is never a hot row.
   - **A sweep running:** every ref, cached or not, goes through `INSERT … ON CONFLICT (domain, ref) DO UPDATE SET epoch = $epoch, shared = true`. This pins it against the sweep (§3.7). Pinning costs row locks for the sweep's duration, which is why bulk loads and sweeps exclude each other ([0058](../decisions/0058-packed-record-storage.md) §7).
4. compresses the packed body with the domain's body dictionary and inserts the row with `codec = 1`.

### 3.5 Dictionaries

*Sources: [0058](../decisions/0058-packed-record-storage.md) §4.*

Small bodies and fragments compress badly alone, and well against a dictionary trained on their siblings. The keys, data-type names, common property IDs and common item IDs that every Wikidata entity repeats are exactly what a dictionary captures.

- **Dictionaries are per domain and purpose** (`body`, `fragment`), trained with zstd's trainer (`ZDICT_trainFromBuffer`, through the `zstd` crate) on a sample of that domain's packed bodies or fragments, about 110 kB each.
- **A domain starts without a dictionary** and compresses with plain zstd. `triplespace-cli storage retrain` trains one once a domain holds enough samples (10,000 bodies by default). New writes use the new dictionary, and old rows keep the one they name.
- **Dictionaries are immutable and never deleted while a row names them,** checked by `retrain --prune`. They are small enough to keep forever, and every process holds the dictionaries of the domains it serves.
- **Level:** zstd 3 for interactive appends and 19 for `repack` and bulk loads. Decompression speed is about the same at either level.

### 3.6 Reading

*Sources: [0058](../decisions/0058-packed-record-storage.md) §5.*

`LogStore::read` and `scan` return logical records. For a packed row the store decompresses the body, collects its refs, fetches the missing ones with one `SELECT … WHERE domain = $d AND ref = ANY($refs)` per batch (a page of records in a `scan`), splices them, recurses for nested refs, and checks the commitment (§3.1). Fragments are immutable, so the fragment cache (§9.5) holds them without invalidation except on erasure.

The serving read of a `source` entity (§4.2) is therefore one row, at most one fragment query on a cold cache, and a decompression. Above the store, the L1 entity JSON cache (§9.4) hides even that for hot entities.

### 3.7 Garbage: candidates, sweeps and erasure

*Sources: [0058](../decisions/0058-packed-record-storage.md) §6 (shared with [01](01-log-and-records.md)).*

There are no reference counts. A fragment becomes garbage only when the rows that used it are compacted away or erased, and two mechanisms reclaim it.

**Candidates.** Compaction and erasure write the refs of what they remove (the deleted rows' bodies, the erased parts) into `ops.fragment_candidate`, in their own transaction. A **candidate sweep** deletes every candidate that is **not `shared`**. `shared = false` means exactly one append ever used the fragment, and that append's row is the one just removed. Deleting a fragment makes its nested refs candidates in turn. A shared candidate is left for a full sweep, and the domain's count of such leftovers decides when one is worth running.

**Full sweeps.** A **full sweep** marks every ref reachable from the domain's live rows (bodies, then nested fragments) into a temporary table, then deletes every fragment that is not marked and whose `epoch` is older than the sweep's.

**The fence.** Both kinds of sweep start the same way:

1. set `sweeping = true` and increment `epoch` on the domain's row;
2. wait until every transaction that began before that commit has ended, as `CREATE INDEX CONCURRENTLY` does.

After the fence, every append into the domain sees `sweeping` and pins each ref it uses (§3.4 step 3). An append that began before the fence has committed by the time marking starts, so the mark sees its row. If a deletion and a pin race on the same fragment, Postgres's row lock decides. If the pin commits first, the deletion's recheck finds the new `epoch` and skips the row. If the deletion commits first, the pin's `INSERT` finds no row and writes the fragment again, from the bytes the writer is holding. When the sweep ends, `sweeping` is cleared and a `NOTIFY ts_fragment` names the domain and epoch.

**Erasure.** The erase transaction rewrites the target's body as [0013](../decisions/0013-postgres-storage.md) §3 says (in [01](01-log-and-records.md)). In a packed row the remaining parts stay packed, and the erased parts' refs become candidates. The erasure worker then runs a candidate sweep before the `VACUUM` it already runs, so bytes used only by the erased record are gone within the same job. A fragment the erased record **shared** with other rows is still held by them, legitimately, unless they too are gone. For reason class `legal`, the worker therefore runs a full sweep of the domain as well, and vacuums the domain's fragment table afterwards. The vacuum policy covers the fragment tables as it covers `log.record`.

### 3.8 Which partitions are packed; measurement and repacking

*Sources: [0058](../decisions/0058-packed-record-storage.md) §9, §10.*

`log.partition.storage` is an operator setting, not a log record: `[storage] packed = ["mirror/*", "local"]` in the server's configuration, applied when a partition is created and changed later with `storage pack` and `repack`. The default is `plain` for every partition until the measurements of 0058's Q1 are recorded there. Then `mirror/*` is expected to become `packed`, since mirror partitions hold nearly all of the volume.

Interactive appends to a packed `local` partition pay for one HMAC per fragment-sized subtree, one `INSERT` per new fragment and a zstd pass, inside the tier-1 transaction of §6.2, which already writes the graph state and the activity row. That is small next to composition, which runs after commit. Packing `local` pays mainly for full-history tenants that adopt or backfill ([0035](../decisions/0035-adopting-a-wikibase.md) §7).

`triplespace-cli storage measure --partition {name} [--sample N]` packs a sample of a partition's rows without writing anything, and reports bytes per record under each candidate: plain canonical CBOR, `lz4` alone (what TOAST would do), zstd, zstd with a dictionary, and packed with a dictionary. It also reports the number of distinct fragments, the distribution of how many times each is used, and fragment bytes per body byte. Run over a sample of the Wikidata JSON dump through `scatter-adapter-wikidata`, and over Librarybase's adoption, it answers 0058's Q1 and [0013](../decisions/0013-postgres-storage.md) Q1.

`triplespace-cli storage repack --partition {name} [--dict new]` rewrites rows in batches to the partition's current storage setting, dictionary and `fragments.toml`. It checks every row's commitment before and after, and runs as a writer under §3.4, so it is safe beside sweeps. `storage sweep --domain {scope} [--full]` runs §3.7 on demand. `storage pack` changes `log.partition.storage`.

## 4. The `view` schema

*Sources: [0013](../decisions/0013-postgres-storage.md) §5, §5.1, §5.2, §5.3, §5.4, §5.5.*

### 4.1 The serving rule and the tenant column

*Sources: [0013](../decisions/0013-postgres-storage.md) §5; [0018](../decisions/0018-tenants.md) §6; [0082](../decisions/0082-source-form-and-the-shared-view.md) §1, §5, §5.1.*

The rule for the serving model is: **the blob serves the page; tables serve queries.** A table exists only where a route needs a lookup or an order that the entity's own JSON cannot give. Nothing is normalized for its own sake.

**The stored graph is in source form.** Every `view` table keeps the entity IDs its source wrote: `WDQ5` where Wikidata wrote `Q5`, `Q9` where a local editor wrote `Q9`, in statement subjects, in values, in `entity_ref`, in `identifier` and in the search documents. The canonical ID of a cluster is an attribute of `view.cluster`, never applied to the data, so nothing in this schema is rewritten because a cluster formed, changed or dissolved; the form a consumer sees is decided on the way out ([04](04-entities-and-identifiers.md); [18](18-api.md)), after the cache (§9.3).

**Tenants.** Under [0018](../decisions/0018-tenants.md) §6, `view.entity` and the tables that hang off it (`entity_source`, `graph_state`, `term`, `sitelink`, `identifier`, `entity_ref`, `statement_assertion`, `correction`, `constraint_violation`, `value_key`, and the cluster tables `cluster`, `cluster_member`, `link` and `different_from`) carry a `tenant text NOT NULL DEFAULT ''` column that leads every primary key: the **empty string is the instance**, and the row with `tenant = ''` is the shared row computed from the shared source graphs under the instance's policy record (§7); a tenant that has local assertions, a cluster link, a correction or a derivation touching the entity has its own `(tenant, id)` row; a tenant with none reads the shared one. A read by primary key is therefore one lookup with the viewer's tenant, falling back to one with `''`; a read over shared rows by any other key excludes the shared rows of entities the viewer's tenant has overlaid, the rule §7 states once. Every other table in this section is per tenant outright and carries `tenant` in its key, except a third class, **instance-scope** tables with no `tenant` column: `view.foreign_title`, `view.foreign_page` and `view.foreign_thread` (§4.8, §4.12); and `view.rdf_delta`'s shared rows carry `tenant = ''` (§4.11). The sentinel is chosen over a `NULL` tenant because a primary key cannot hold `NULL` and a plain unique constraint would not reject a duplicate shared row; no slug can be empty ([0018](../decisions/0018-tenants.md) §1), so nothing collides. Where an earlier ADR says "a `NULL` tenant", read `''`. The partition registry is the one place that keeps `NULL`: `log.partition.tenant` is `NULL` for an instance partition ([0018](../decisions/0018-tenants.md) §2), because `scatter-log-postgres` knows nothing of this schema. A join between a `view` table and its partitions therefore goes through **`view.partition`**, a read-only view of `log.partition` (`partition`, `tenant`, `name`) that gives the instance as `''`, so that it is a plain `p.tenant = v.tenant`; joined to `log.partition` directly, the same condition finds nothing for instance rows and reports no error. The SQL below is written for one tenant; the column is implied throughout except where a key or an index names it. `partition` columns are `bigint`, as in §2.

### 4.2 Entities

*Sources: [0013](../decisions/0013-postgres-storage.md) §5.1, A124, A125; [0022](../decisions/0022-federation.md) §10; [0065](../decisions/0065-mediainfo-captions-and-commons.md) §4; [0066](../decisions/0066-lexemes.md) §5; [0082](../decisions/0082-source-form-and-the-shared-view.md) §1, §5, §5.1; [0083](../decisions/0083-write-path-in-three-tiers.md) §2, §4; [0084](../decisions/0084-wikibase-writes-against-the-resolved-view.md) §5.*

```sql
CREATE TABLE view.entity (
  tenant            text NOT NULL DEFAULT '',  -- §4.1: '' is the shared row
  id                text NOT NULL,             -- local, foreign or keyed ID in the form of 0017 §1, as the source wrote it
  type              text NOT NULL,             -- item, property, domain, …
  page_id           bigint NOT NULL,           -- §2.3: the tenant's sequence, or provider-ranged for a mirrored entity
  surrogate         bigint,                    -- keyed types only (0009 §7)
  cluster_id        bigint,                    -- NULL when the entity is in no cluster
  canonical_id      text NOT NULL,             -- the cluster's canonical member, itself when in no cluster (0004 §4)
  policy            text NOT NULL DEFAULT 'default',  -- the policy record the row was composed under (§7)
  retention         text,                      -- cascade | orphan | retain (0002 §5)
  first_seen        timestamptz NOT NULL,
  local_offset      bigint,                    -- latest local-graph record for this key
  local_revid       bigint,                    -- lastrevid: the newest local revision, else the newest mirror record's ranged ID
  resolved_version  bigint NOT NULL,           -- from view.resolved_version_seq; new on every composition (0014 §3)
  composed_from     bytea NOT NULL,            -- the inputs of the composition: graph-state offsets, policy offset, cluster map version
  generation        integer NOT NULL DEFAULT 0,-- bumped on erasure and hiding (0014 §5)
  resolved_kind     text NOT NULL,             -- source | materialized
  resolved          bytea,                     -- canonical JSON, compressed; NULL when source
  resolved_size     integer NOT NULL,
  revision_counts   jsonb,                     -- revisions by origin (imported, bot, local); a counter, updated in batches
  deleted           boolean NOT NULL DEFAULT false,  -- derived from a read ACL on the entity (0023 §4, §10)
  PRIMARY KEY (tenant, id),
  UNIQUE (tenant, page_id)
);
CREATE INDEX entity_cluster ON view.entity (cluster_id, tenant) WHERE cluster_id IS NOT NULL;  -- a cluster's members (§11.6)

CREATE TABLE view.entity_source (               -- the version cursor of 0002 §8.4, per graph
  tenant            text NOT NULL DEFAULT '',  -- '' for a registry provider's graph; the tenant for local and source/{name}
  entity_id         text NOT NULL,
  graph             text NOT NULL,             -- local, mirror/wikidata, source/{name}, …
  "offset"          bigint NOT NULL,           -- the graph's current record for the entity
  upstream_version  text,                      -- lastrevid, updated_date, …
  prev_upstream     text,                      -- 0012 §2.2
  content_hash      bytea NOT NULL,            -- H(0x03 ‖ payload)
  size              integer NOT NULL,          -- 0012 §2.4
  synced_at         timestamptz NOT NULL,
  job_id            bigint,
  seen_job          bigint,                    -- written by the ingester as cursor state (0002 §8.4)
  provider_revid    text,                      -- 0022 §2: the provider's own revision ID, for a verified Triplespace provider
  verified_at_size  bigint,                    -- 0022 §2: the provider checkpoint tree size this record was verified against; written by the sync job as cursor state, with synced_at and job_id
  PRIMARY KEY (tenant, entity_id, graph)
);

CREATE TABLE view.mirror_hold (                 -- the keys of a mirror that no sync writes (0013 A124)
  partition         bigint NOT NULL,           -- the mirror partition
  entity_id         text NOT NULL,
  "offset"          bigint NOT NULL,           -- the `hold` record
  held_at           timestamptz NOT NULL,
  released          boolean NOT NULL DEFAULT false,  -- no longer a hold; kept for the dumps (0013 A125)
  PRIMARY KEY (partition, entity_id)
);

CREATE TABLE view.graph_state (                 -- the current state of every graph whose records are deltas
  tenant            text NOT NULL DEFAULT '',
  entity_id         text NOT NULL,
  graph             text NOT NULL,             -- local, derived/{source}, source/{name}
  state             bytea NOT NULL,            -- the graph's assertions for the key, canonical JSON, compressed
  "offset"          bigint NOT NULL,           -- the record that produced it
  version           bigint NOT NULL,
  PRIMARY KEY (tenant, entity_id, graph)
);

CREATE TABLE view.entity_revision (             -- the local-graph state after every local revision
  tenant            text NOT NULL,
  revid             bigint NOT NULL,            -- a revision of the local or pages partition
  entity_id         text NOT NULL,
  partition         bigint NOT NULL, "offset" bigint NOT NULL,   -- the record, UNIQUE
  state             bytea NOT NULL,
  PRIMARY KEY (tenant, revid)
);
CREATE INDEX ON view.entity_revision (tenant, entity_id, "offset");

CREATE TABLE view.entity_history (              -- the one backing of a mirrored entity's history
  tenant            text NOT NULL DEFAULT '',
  canonical_id      text NOT NULL,
  time              timestamptz NOT NULL,
  partition         bigint NOT NULL, "offset" bigint NOT NULL,
  kind              text NOT NULL,              -- put | tombstone | upstream event kinds (delete/*, protect/*, create/create)
  member            text NOT NULL,              -- the cluster member the row belongs to
  PRIMARY KEY (tenant, canonical_id, time, partition, "offset")
);
```

**`view.mirror_hold` is the held keys of each mirror** ([0013](../decisions/0013-postgres-storage.md) A124; [01](01-log-and-records.md) §5.4). A `hold` operation in a mirror partition sets its entity's row and one with `release` marks it `released`: a released row is no hold, and stays to say when the takedown was, which withdraws the dumps taken before it ([09](09-security-and-moderation.md) §9.7; 0013 A125). The projection that keeps `view.entity_source` writes both, and a rebuild of the partition derives the rows again. A mirror is the instance's, so the table has no `tenant` column and is keyed by the partition. A sync reads the rows that are not released once for each unit of items it takes, by the unit's keys, and a batch or a single write into a mirror reads them for the keys it names.

**`view.entity` is a cache of composition over the graph states, which are the truth.** An entity's fused body, the resolved view of [0002](../decisions/0002-source-graphs-and-mass-ingest.md) §3, is a deterministic function of the current state of each contributing graph (`view.graph_state` for the graphs whose records are deltas, `view.entity_source` for mirror graphs, whose state is the latest `put`), of the policy record it is computed under (§7) and of the cluster map; `composed_from` records exactly those inputs, so staleness is a comparison and the same function, run anywhere, produces the same bytes. Composition is tier 2 of §6, and it runs after commit, never inside the appending transaction. A composed row is replaced only when its inputs are newer than `composed_from`, so two composers meeting on one key cannot overwrite a newer result with an older one, and `resolved_version` is drawn from one instance-wide sequence, so a rolled-back version is never reused.

**`graph_state`** is written in tier 1 by the appending transaction, one row per written key, for every graph whose records are deltas (`local`, `derived/*`, `source/*`); it is the old state that composition reads, that the diff of a Wikibase write reads ([18](18-api.md)), and that the delta consumer of §4.11 reads. **`entity_revision`** is written beside it for every revision of the `local` and `pages` partitions, so that `oldid=`, `action=compare`, `GET /entity/{id}/compare`, `?as_of=`, `Special:PermanentLink` and export read one row: MediaWiki's `text` table at local scale, since local edits are the small part of a mirror-dominated instance and the rows pack well (§3). The row names its record and subject, so a diff resolves a `{partition, offset}` without a join and finds the state before a revision at the previous offset the stored state lists ([0083](../decisions/0083-write-path-in-three-tiers.md) A2). The `revision_state` projection (migration `0010_revision_state`) writes both for the `local` partition today; `pages`, `derived/*` and `source/*` join with their writers. Where a row is missing — a database migrated but not rebuilt — the readers fold the subject's local records instead, and a key with no `graph_state` row is seeded from its earlier records on its next write ([0083](../decisions/0083-write-path-in-three-tiers.md) A1, A2). Mirror states are not reconstructable under `latest`; only the current `put` exists.

**`entity_history`** is written by composition, which has the record in hand, with one row per mirror record and per relevant upstream log event of every member of the cluster, so that a mirrored entity's history page is one keyset query over one index, bounded by the entity's own record count. Upstream log events are rows here and never of `view.activity` (§4.6); the default mirrored provider log is `delete/*` and `protect/*`, the backfill covers held entities only, and `create/create` is derived from the first upstream revision ([16](16-logs-feeds-and-notifications.md)).

**The resolved view is materialized only where it differs from its source.** Reconciliation across graphs ([0002](../decisions/0002-source-graphs-and-mass-ingest.md) §3) and statement fusion ([0004](../decisions/0004-identity-clusters-and-equivalence.md) §8) are too costly to do per request, so composition stores the fused canonical JSON. But for most entities in a full mirror exactly one graph contributes, and the resolved JSON *is* the mirror record's payload, which the adapter already wrote in prefixed-ID form ([0002](../decisions/0002-source-graphs-and-mass-ingest.md) §8.4). Storing it twice would double the largest table in the database. So **`materialized` means two or more contributing graphs, or local deltas, and nothing else**:

- Where one whole-state record (a `put`, a `create`, or an `adopt` that is the key's only local record) is the only contributor, `resolved_kind = 'source'` and `resolved` is `NULL`; a reader takes the body at `entity_source.offset`.
- Where two or more graphs contribute, or the only graph is a delta graph (a local entity edited with `add` or `remove`), `resolved_kind = 'materialized'` and `resolved` holds the fused JSON. `resolved` is compressed by the column's TOAST method (`lz4`, as §2.1 compresses bodies); the composer writes the plain canonical JSON.
- A mirrored entity that merely *references* a clustered entity is `source`, since nothing in it is rewritten (§4.1). The set of materialized rows is bounded by what tenants have asserted about an entity, never by what references it, and a cluster change recomposes the cluster's members and nothing else.

Either way, a reader gets the entity with one or two primary-key lookups, and `resolved_version` is what the cache and `ETag` key on (§9.3).

**Every member of a cluster keeps its row.** `cluster_id` and `canonical_id` name the cluster and its canonical member; the fused body is composed once per cluster from the members' graph states and stored on the canonical member's row, and a read of a non-canonical member serves that body under the requested ID ([18](18-api.md)). Each member keeps its own `entity_source`, `graph_state` and `page_id`, and its terms in the per-graph views.

**`lastrevid`** is `local_revid`: the revision ID of the key's newest local record when it has one, and otherwise the provider-ranged ID of its newest mirror record. The base check of a write is per source graph, against the local partition's newest record for the key ([18](18-api.md)); a mirror advancing is never a conflict.

**The counters.** The reference count and `revision_counts` are counters, maintained in batches, never by one `UPDATE` per referrer row, and computed by one aggregate at the end of a bootstrap; the About panel renders a count above a threshold as "10,000+" and has its own response and `max-age` (§10.3). They are not part of the entity's version: a referrer's edit changes a counter and no `resolved_version`. `revision_counts` is a column, maintained by the activity projection. The reference count is not a column of `view.entity`: it is `view.entity_ref_count` (§4.3), a row per tenant and target, because a tenant's own entities refer to shared ones, whose row no tenant owns, and to entities that no graph holds yet, which have no row.

**Verified providers.** The mirror record content for a `verified` provider carries the provider header and checkpoint size ([0022](../decisions/0022-federation.md) §2); `view.entity_source` holds them in `provider_revid` and `verified_at_size`, and nowhere else. `verified_at_size` is cursor state written by the sync job, as `synced_at`, `job_id` and `seen_job` are, and not a projection of any record: a rebuild of the entity projection from the log leaves it as the job last wrote it.

**Other entity types.** `view.entity` gains rows for `WDM` as for any foreign entity ([0065](../decisions/0065-mediainfo-captions-and-commons.md) §4; the API and RDF halves of that section are in [18](18-api.md) and [02](02-graphs-rdf-and-query.md)), and rows for `L` with the resolved JSON including parts ([0066](../decisions/0066-lexemes.md) §5).

### 4.3 Terms, sitelinks, identifiers and references

*Sources: [0013](../decisions/0013-postgres-storage.md) §5.2; [0026](../decisions/0026-sitelinks.md) §6; [0065](../decisions/0065-mediainfo-captions-and-commons.md) §4; [0066](../decisions/0066-lexemes.md) §5; [0082](../decisions/0082-source-form-and-the-shared-view.md) §5.1, §6.*

```sql
CREATE TABLE view.term (                        -- the resolved fingerprint (wikibase-compat §2)
  entity_id text NOT NULL, kind smallint NOT NULL,   -- 1 label, 2 description, 3 alias
  lang text NOT NULL, ordinal smallint NOT NULL DEFAULT 0,
  text text NOT NULL,
  PRIMARY KEY (tenant, entity_id, kind, lang, ordinal)
);
-- Prefix search without OpenSearch (0014 §8). Partial over tenant rows (local entities and overlays),
-- so it is small on every profile; read by the small profile's Postgres fallback, never by the large one.
CREATE INDEX term_prefix ON view.term (lang, kind, lower(text) text_pattern_ops) WHERE tenant <> '';

CREATE TABLE view.sitelink (                    -- sitelinks are URLs; the host is the site (0026 §1–2, §6)
  url_key text NOT NULL,                        -- the normalized URL; one item per URL
  entity_id text NOT NULL, host text NOT NULL,  -- host is a Domain key
  site_id text, title text,                     -- alias site ID (enwiki) where one applies; display title
  badges text[] NOT NULL DEFAULT '{}',
  PRIMARY KEY (tenant, url_key),
  UNIQUE (tenant, entity_id, host)              -- one link per host per item
);
CREATE INDEX sitelink_host ON view.sitelink (host);
CREATE INDEX sitelink_entity ON view.sitelink (entity_id);

CREATE TABLE view.identifier (                  -- normalized external-id values (0004 §7), in source form
  property text NOT NULL, value_key text NOT NULL,
  entity_id text NOT NULL, graph text NOT NULL, statement_id text NOT NULL,
  PRIMARY KEY (tenant, property, value_key, entity_id, graph)
);

CREATE TABLE view.match_key (                   -- uniqueness for designated properties (0002 §8.5)
  property text NOT NULL, value_key text NOT NULL, entity_id text NOT NULL,
  PRIMARY KEY (tenant, property, value_key)
);

CREATE TABLE view.entity_ref (                  -- the reverse index: "Links here" and the backlink count
  target_id text NOT NULL, source_id text NOT NULL,
  roles smallint NOT NULL,                      -- bitmask: 1 main snak, 2 qualifier, 4 reference
  PRIMARY KEY (tenant, target_id, source_id)
);

CREATE TABLE view.entity_ref_count (            -- the reference counter of §4.2
  target_id text NOT NULL, refs bigint NOT NULL,
  PRIMARY KEY (tenant, target_id)
);

CREATE TABLE view.entity_ref_delta (            -- changes to the counter not yet folded into it
  target_id text NOT NULL, d bigint NOT NULL
);
```

- **`term` serves label lookups**, which every entity page does in bulk for the entities it links to. It is the equivalent of Wikibase's term store. **Which rows it holds** is the budget that makes it affordable beside a full mirror: rows for local entities, for entities in any tenant overlay, and for mirrored entities in the **instance's** term languages only (`entities.term_languages` is instance configuration for the shared rows; a tenant's setting of the same name narrows only its own display). Every other label lookup reads the record body at `entity_source.offset` through the L1 label cache (§12.1), as [05](05-providers-and-ingest.md) §5.6 describes for unmirrored entities; a value shown under one member of a cluster may take its label from another member's rows, with precedence from the policy order of §7. The table is therefore sized at mirrored entities × |instance languages| × term kinds, and the Wikidata-scale profile ([22](22-crates-and-stack.md)) lists it beside `entity_ref`. Prefix search on it is a fallback for the small profile; the search index (§11) is the primary path, and at Wikidata scale the only one, since `term_prefix` is partial over local entities and **no prefix index over mirrored terms is ever created**. `term` gains three term kinds for lexemes: **4 lemma**, **5 representation**, **6 gloss**, with `entity_id` the lexeme's ID for lemmas and the part's ID for representations and glosses, and `lang` the language code or variant; the term projection writes them with the other terms, so label lookups, prefix search without OpenSearch and the term-based APIs see them with no new table ([0066](../decisions/0066-lexemes.md) §5). Captions are `term` rows with `entity_id` of the form `M{page ID}` and `WDM{page ID}`; the page projection writes the local ones from `add`, `remove` and `override` of terms on the subject `M{page ID}`, the mirror projection the foreign ones ([0065](../decisions/0065-mediainfo-captions-and-commons.md) §4). `M{page ID}` is the one key form for a page subject across `view` (§4.4).
- **`sitelink`** is the form of [0026](../decisions/0026-sitelinks.md) §6, whose SQL the block above is, with the tenant column of §4.1. `view.registry` holds the policy records and aliases like every config kind. The denied-host filter is applied by composition, so `view.sitelink` holds only permitted links; a policy change re-runs it for the affected hosts, which the `host` index finds.
- **`identifier` holds every normalized external-id value in the resolved view**, keyed so that "which entity has DOI *x*" is one lookup; `entity_id` is the ID as its source wrote it. It serves match keys, tier-3 inferred links and identifier resolution in the title resolver. `match_key` is the subset under a uniqueness constraint; which properties populate it is registry configuration, and an existing violation is reported when the constraint is turned on, not silently dropped.
- **`entity_ref` is keyed on the two IDs.** The row is `(target_id, source_id, roles)` with `roles` a bitmask of main snak, qualifier and reference, and no statement ID: the resolved JSON answers "which statement" when a panel asks. The target is an ID and not a page ID because a referenced entity that no graph holds yet has no page, and its references must be there when it arrives; the source is an ID because a row's page ID can change when a later record carries a higher one. Composition writes a row for each entity the resolved state refers to: the property of every snak, an entity value, and the entity a quantity's unit, a coordinate's globe or a time's calendar model names ([04](04-entities-and-identifiers.md)); an entity's reference to itself is no row. Its one job is "Links here" and the backlink counter of §4.2; it is not needed for correctness, since a cluster change recomposes the cluster's members and never its referrers (§4.2).
- **The reference counter is folded, never updated in place by a write.** The statement that replaces a source's `entity_ref` rows appends, for each target it added or removed a row of, the change to `view.entity_ref_delta`, and queues one item for the worker's `ref_count` consumer (§6.1), which folds a tenant's deltas into `view.entity_ref_count` in one statement. Composition therefore never locks a count, and two writers that refer to the same target (every item refers to the same few properties) do not wait on one another; a bootstrap's counts are the one aggregate the worker makes when it next runs. A count lags the write by the worker, as a report does. `refs` counts the tenant's own rows; a reader adds the shared rows' count (`tenant = ''`) and, for a cluster, the counts of its members. A source that a tenant overlays is counted in both, which the count accepts: it ranks, and the About panel rounds it. It is still the largest table after `record` at Wikidata scale, on the order of 10^9 rows, and the Wikidata-scale profile may serve "Links here" and the count from the query service and omit the table. Both IDs are in source form; a lookup by any member of a cluster is a lookup over the member set ([04](04-entities-and-identifiers.md)). Statements on lexeme parts produce `entity_ref` rows as any statement does ([0066](../decisions/0066-lexemes.md) §5).
- **Lookups by value exclude overlaid entities.** `identifier` by `(property, value_key)`, `sitelink` by `url_key`, `entity_ref` by target and `term` by prefix are the reads over shared rows by a key other than the entity; each carries an index that makes the anti-join of §7 one probe.

### 4.4 Statements, clusters, corrections and constraints

*Sources: [0013](../decisions/0013-postgres-storage.md) §5.3; [0031](../decisions/0031-property-constraints.md) §5; [0038](../decisions/0038-page-metadata-and-categories.md) §10; [0066](../decisions/0066-lexemes.md) §5; [0004](../decisions/0004-identity-clusters-and-equivalence.md) A24, A27, A28, A29; [0082](../decisions/0082-source-form-and-the-shared-view.md) §5.1; [0083](../decisions/0083-write-path-in-three-tiers.md) §3; [0116](../decisions/0116-inverse-properties.md) §6.*

There is no row per statement. A statement's provenance ([0003](../decisions/0003-statement-ui.md) §6) is derivable for the common case: absent a row, the statement is asserted only by the mirror graph of the entity's provider. Rows exist for the exceptions:

```sql
CREATE TABLE view.statement_assertion (         -- local statements, and statements asserted by 2+ graphs
  statement_id text NOT NULL, graph text NOT NULL, entity_id text NOT NULL, property text NOT NULL,
  member_statement_id text NOT NULL,            -- the member's own ID when fused (0004 §8)
  rank smallint, "offset" bigint NOT NULL,
  PRIMARY KEY (statement_id, graph, member_statement_id)
);

CREATE TABLE view.correction (                  -- local overrides on mirrored assertions (0002 §7)
  statement_id text NOT NULL, entity_id text NOT NULL, kind text NOT NULL,   -- rank | suppress | term
  "offset" bigint NOT NULL, upstream_graph text NOT NULL,
  state text NOT NULL,                          -- active | redundant | dangling (0003 §4)
  PRIMARY KEY (statement_id, kind)
);

CREATE TABLE view.record_statement (            -- "History of this value" (0010 §5.7); local records only
  statement_id text NOT NULL, partition bigint NOT NULL, "offset" bigint NOT NULL,
  PRIMARY KEY (statement_id, partition, "offset")
);

CREATE TABLE view.cluster (                     -- the canonical ID is an attribute of the cluster, never applied to data
  tenant text NOT NULL DEFAULT '', cluster_id bigint NOT NULL, canonical_id text NOT NULL,
  version bigint NOT NULL,                      -- the cluster map version composition records in composed_from
  inferred boolean NOT NULL DEFAULT false,      -- an inferred link (tier 3) joins its members (0004 A29)
  PRIMARY KEY (tenant, cluster_id)
);
CREATE TABLE view.cluster_member (              -- the map; L0 caches hot entries, nothing assumes it fits in a process
  tenant text NOT NULL DEFAULT '', cluster_id bigint NOT NULL, namespace text NOT NULL, entity_id text NOT NULL,
  PRIMARY KEY (tenant, cluster_id, namespace),  -- one member per namespace (0004 §2)
  UNIQUE (tenant, entity_id)
);
CREATE TABLE view.link (                        -- every link, applied or held (0004 §3, §10)
  tenant text NOT NULL DEFAULT '',
  a text NOT NULL, b text NOT NULL, tier smallint NOT NULL,   -- a is the lesser ID in text order
  source text NOT NULL,                         -- statement ID, the local record's offset, or {property}={value key} (tier 3)
  status text NOT NULL,                         -- applied | held | inactive (a member that has left, 0004 A27) | declined (0004 A29)
  conflict_id bigint,
  partition bigint, "offset" bigint,            -- the record that wrote a local link (0004 A24)
  subject text,                                 -- a mirror-derived link's statement's entity (0004 A28)
  PRIMARY KEY (tenant, a, b, tier, source)
);
CREATE TABLE view.different_from (tenant text NOT NULL DEFAULT '', a text NOT NULL, b text NOT NULL,
  partition bigint NOT NULL, "offset" bigint NOT NULL, PRIMARY KEY (tenant, a, b));
CREATE TABLE view.retired (                     -- an alias of its target, or with none, deleted upstream (0004 A29)
  tenant text NOT NULL DEFAULT '', entity_id text NOT NULL, target text,
  partition bigint NOT NULL, "offset" bigint NOT NULL, PRIMARY KEY (tenant, entity_id));
CREATE TABLE view.property_link (a text NOT NULL, b text NOT NULL, "offset" bigint NOT NULL, PRIMARY KEY (a, b));
```

`cluster_member`'s primary key is the one-to-one rule of [0004](../decisions/0004-identity-clusters-and-equivalence.md) §2 as a constraint. A link that would violate it is held, with `status = 'held'`, and the conflict list ([0004](../decisions/0004-identity-clusters-and-equivalence.md) §10) is a query on `link`. **The cluster tables carry `tenant`** with the `''`-then-tenant lookup of §4.1: the shared rows hold the clusters the shared graphs' tier-2 and tier-3 links form under the instance policy, and a tenant's tier-1 link on `WDQ42`, or its `different-from`, sits beside the shared cluster in the tenant's own rows, so `(tenant, entity_id)` is the unique key of membership. The member-set expansion that every entry point performs ([04](04-entities-and-identifiers.md)) is one indexed lookup here per constant.

**Retired IDs, declined links and inferred clusters.** `view.retired` holds an ID a redirect retired with its target, and an entity upstream tombstoned with none; a mirror's rows are shared, a local redirect's the tenant's. A tenant's `declined` row of `view.link`, with a shared link's key, leaves that link out of the tenant's clusters. `cluster.inferred` marks a cluster an inferred link joins, whose members are not all exact matches ([0004](../decisions/0004-identity-clusters-and-equivalence.md) A29).

**Cluster and conflict numbers are stable.** A cluster's `cluster_id` is a 63-bit hash of its canonical ID, and a conflict's of the smallest ID its links name, so a rebuild gives the same numbers. A link and a `different-from` name the record that wrote them, so a reset or an erasure removes them, and the clusters around them are recomputed from what remains ([0004](../decisions/0004-identity-clusters-and-equivalence.md) A24).

**Subjects that are not entities.** `view.statement_assertion.entity_id`, `view.constraint_violation.entity_id` and `view.term.entity_id` hold a page subject in one form across `view`: a File page's subject is its MediaInfo entity, `M{page ID}`, under which its captions and local annotations are stored ([12](12-files-and-media.md)); any other page's subject is its page ID in decimal ([0038](../decisions/0038-page-metadata-and-categories.md) §1). `view.entity_ref` keys both by page ID as it keys every subject (§4.3). In `statement_assertion`, `graph` is `pages` for an asserted statement and `derived` for a projected one. So "Links here" on the item for *cleanup* lists the pages whose statements use it, and constraint reports include pages. Page statements are **not** written to `view.identifier`, `view.match_key` or `view.value_key`, so a resolver ([0029](../decisions/0029-resolver-namespaces.md)) or a match key never lands on a page. `view.statement_assertion` also takes lexeme part IDs as subjects, so a `statement` scope over `P5137` (item for this sense) selects senses; [0060](../decisions/0060-scopes.md) §4 gains `form` and `sense` as subject types alongside `entity` ([0066](../decisions/0066-lexemes.md) §5).

**Constraints.**

```sql
CREATE TABLE view.constraint_violation (
  entity_id text NOT NULL, statement_id text NOT NULL,
  property text NOT NULL, constraint_type text NOT NULL, constraint_statement text NOT NULL,   -- the P2302 statement's GUID
  constraint_source text NOT NULL,             -- the graph the constraint came from
  severity text NOT NULL,                      -- mandatory | normal | suggestion
  snak_role smallint NOT NULL,                 -- 1 main, 2 qualifier, 3 reference
  detail jsonb,                                -- the failing parameter and value, for the popover
  checked_at timestamptz NOT NULL,
  PRIMARY KEY (statement_id, snak_role, constraint_statement)
);
CREATE INDEX cv_entity   ON view.constraint_violation (entity_id);
CREATE INDEX cv_property ON view.constraint_violation (property, constraint_type, severity);
CREATE TABLE view.constraint_count (property text NOT NULL, constraint_type text NOT NULL, severity text NOT NULL, violations bigint NOT NULL, PRIMARY KEY (property, constraint_type, severity));

CREATE TABLE view.projected_statement (        -- statements projected between entities (0116 §6; 06 §7)
  tenant text NOT NULL, target_id text NOT NULL,           -- the entity the statement is projected onto, in source form
  statement_id text NOT NULL,                  -- the projected statement's ID: name-based, stable (06 §7.3)
  kind text NOT NULL,                          -- inverse | subproperty | transitive: the last rule applied (06 §7.9)
  source_id text NOT NULL, source_statement_id text NOT NULL, source_property text NOT NULL,
  property text NOT NULL,                      -- the projected statement's own property
  statement jsonb NOT NULL,                    -- the projected statement whole, as composition adds it
  source_version bigint NOT NULL,              -- the offset of the source's local record when the row was written
  PRIMARY KEY (tenant, target_id, statement_id)
);
CREATE INDEX projected_statement_source ON view.projected_statement (tenant, source_id);

CREATE TABLE view.projection_rule (            -- the rules last applied, so that a change is a difference (06 §7.5)
  tenant text NOT NULL, kind text NOT NULL,    -- inverse | subproperty | transitive
  property text NOT NULL,                      -- the asserted statement's property
  other text NOT NULL,                         -- the projected statement's property
  PRIMARY KEY (tenant, kind, property, other)
);

CREATE TABLE view.projection_link (            -- the direct statements of transitive properties, by both ends (06 §7.8)
  tenant text NOT NULL, property text NOT NULL, from_id text NOT NULL, to_id text NOT NULL,
  statement_id text NOT NULL,                  -- the direct statement: asserted, or projected in pass 1
  source_id text NOT NULL,                     -- the entity whose composition wrote the row
  PRIMARY KEY (tenant, property, from_id, to_id, statement_id)
);
CREATE INDEX projection_link_to     ON view.projection_link (tenant, property, to_id);
CREATE INDEX projection_link_source ON view.projection_link (tenant, source_id);
```

The tenant column rule of §4.1 applies. **The constraint checker is a tier-3 consumer** (§6.1): it consumes composition events, runs in no one's transaction, and is off during bootstrap and bulk modes. Its scope is the `site` setting `constraints.scope`: `local` by default (local-graph statements and entities in the tenant's overlay), `overlay`, or `all`, and `all` is a batch job with progress, never a step; a change to a constraint statement on a mirrored property enqueues a batch rather than a scan. Shared-row violations are computed under the instance's role bindings (§7). Parsed constraints per property are cached in L0 and invalidated by the property's `resolved_version` (§9.3); `type` and `value type` are checked with the L0 class cache, and a `P279` change does not invalidate stored results until the subject's next composition. *Distinct values* on non-identifier data types needs a value index; `view.identifier` already serves `external-id`, and the projection maintains a small `view.value_key (property, value_key, entity_id, statement_id, normalizer_version)` for the other data types a *distinct values* constraint names, populated only for those properties. `value_key` is also populated for the media data types (`commonsMedia`, `localMedia`) when a file repository is configured, so that a file's usage by statement is served from it ([12](12-files-and-media.md)); where no repository is configured, no rows are written for them.

**`view.projected_statement` holds the statements projected between entities** ([0116](../decisions/0116-inverse-properties.md) §6; [06](06-statements-and-properties.md) §7): through inverse properties, subproperties and transitive properties, `source_id` being the entity the asserted statement is on, whichever entity the row is about. It has no shared rows: every row is a tenant's, written from that tenant's own graphs. It is one of the composer's tables (§6.1, step 4): composing an entity replaces the rows it is the source of, found through the source index, in the statement that composition's other writes go down with, as `entity_ref`'s are (§4.3), and queues the composition of each target whose rows changed (§6.2). Composing an entity reads the rows it is the target of by primary-key prefix and adds their statements to the resolved view, and `composed_from` (§4.2) records the newest `source_version` read, so a target is recomposed when a row naming it is newer than its body. **A row is an overlay trigger** (§7): a tenant whose only statement about `WDQ42` is a projected one has an overlay row for it. The rows of a deleted or hidden source are removed when its ACL change is applied, and its targets recomposed, with the re-projection of §4.14. A rebuild fills the table from the tenant's own entities as it composes them, and the targets composed before their sources are composed again as the rows land. **`view.projection_rule`** holds the rules the tenant's statements were last projected under, a pair of inverses as two rows: the composer replaces it from the declarations when a property is composed or the role's binding changes, and queues the composition of the entities that use a property whose rows changed. Nothing reads it to project. The queued composition of a target is coalesced by the worker: claiming an item of `ops.projection_work` claims every other waiting item for the same key, found through the index `projection_work_key (projection, tenant, key)`, and the key is applied once. **`view.projection_link`** is written with it, by the same source: the links of transitive properties, which composition walks forward from the entity it composes, and backward from an entity whose links changed to find the entities to recompose, each to `entities.closure_depth` steps.

### 4.5 Keyed types, pages, actors and permissions

*Sources: [0013](../decisions/0013-postgres-storage.md) §5.4; [0023](../decisions/0023-moderation.md) §10; [0024](../decisions/0024-subsidiary-accounts.md) §10; [0025](../decisions/0025-oauth-server.md) §8; [0022](../decisions/0022-federation.md) §10; [0028](../decisions/0028-tenancy-policy.md) §12; [0047](../decisions/0047-special-pages.md) §13; [0051](../decisions/0051-page-redirects.md) §5; [0056](../decisions/0056-security-model.md) §14; [0083](../decisions/0083-write-path-in-three-tiers.md) §6; [0122](../decisions/0122-credential-registries.md) §4.*

```sql
CREATE TABLE view.keyed_surrogate (             -- 0009 §7; key is NULLed on erasure
  keyed_type text NOT NULL, surrogate bigint NOT NULL, key text,
  PRIMARY KEY (keyed_type, surrogate), UNIQUE (keyed_type, key)
);
CREATE TABLE view.keyed_map (                   -- 0009 §9: upstream item ↔ key
  provider text NOT NULL, upstream_id text NOT NULL, keyed_type text NOT NULL, key text NOT NULL,
  alias boolean NOT NULL DEFAULT false,         -- an item upstream merged into the owner (0009 A13)
  PRIMARY KEY (provider, upstream_id)
);
CREATE UNIQUE INDEX ON view.keyed_map (keyed_type, key, provider) WHERE NOT alias;  -- one owner per key

CREATE TABLE view.page (                        -- 0008 §4; rows for threads and talk pages too (0019 §11)
  page_id bigint PRIMARY KEY, ns integer NOT NULL, title text NOT NULL,
  content_model text NOT NULL, owner_actor text, -- a content model registry ID (0041 §3, §10)
  latest_offset bigint, latest_revid bigint,    -- NULL while the page ID is only reserved (0023 §2)
  reserved boolean NOT NULL DEFAULT false,      -- create-protection holds the ID (0023 §2, §10)
  deleted boolean NOT NULL DEFAULT false,       -- derived from a read ACL on the page (0023 §4)
  is_redirect boolean NOT NULL DEFAULT false,   -- the latest text begins with a redirect line (0051 §5)
  generation integer NOT NULL DEFAULT 0
);
CREATE UNIQUE INDEX page_title ON view.page (ns, title) WHERE NOT deleted;   -- the title index; reserved rows included
CREATE TABLE view.page_link (                   -- 0008 §10, both directions served by two indexes
  from_page bigint NOT NULL, target_kind smallint NOT NULL, target_id text NOT NULL,   -- 1 entity: its ID; 6 title: '{ns}:{title}', existing or not (0008 A42)
  from_render boolean NOT NULL DEFAULT false,   -- one writer per row class (§6.1): the page projection or the refresh job
  PRIMARY KEY (from_page, target_kind, target_id, from_render)
);
CREATE INDEX page_link_target ON view.page_link (target_kind, target_id);

CREATE TABLE view.actor (                       -- 0007 §4; name and raw are NULLed on erasure
  actor_key text PRIMARY KEY, issuer text NOT NULL, subject text NOT NULL,
  kind text NOT NULL,                           -- registered | temporary | bot | anonymous | imported | provider | federated (0022 §8)
  name text,
  status text NOT NULL,                         -- active | renamed | vanished | hidden | retired (0024 §2) | pending (0025 §3)
  raw text,                                     -- a surrogate's raw value: IP, imported name, remote actor IRI
  operator text,                                -- the operator's actor key for a subsidiary (0024 §1); NULL otherwise
  groups text[] NOT NULL DEFAULT '{}',          -- 0016 §9
  editcount bigint NOT NULL DEFAULT 0,          -- local edit rows, erased included, job rows excluded (0024 §2)
  created_at timestamptz,
  iri text NOT NULL
);
-- The tenant's own accounts: `issuer` is the tenant's derived issuer code (0079 §1), which `local` names.
CREATE UNIQUE INDEX actor_local_name ON view.actor (lower(name)) WHERE issuer = {the tenant's issuer code} AND name IS NOT NULL;
-- Name tombstones (0010 A6) are not here: a vanished account's names are erased
-- from the log, so they live as keyed hashes in private.name_tombstone (§4.16), which survives a rebuild.
CREATE TABLE view.account_link (                -- public links only (0007 §7); a row is deleted on unlink
  local_actor text NOT NULL,
  foreign_actor text,                           -- null for a link that names its account by username (0122 §4; 07 §3.1)
  issuer text NOT NULL, username text, name text, -- the username and display name the profile last gave
  "offset" bigint NOT NULL                      -- the link's one live record
);
CREATE UNIQUE INDEX account_link_key ON view.account_link (foreign_actor) WHERE foreign_actor IS NOT NULL;
CREATE UNIQUE INDEX account_link_name ON view.account_link (issuer, username) WHERE foreign_actor IS NULL;

-- The permission tables of 0016 §9. `layer` is `tenant` for a tenant's own partition and
-- `instance` for an instance partition, which is a floor the tenant layer cannot lower (0040 §5).
-- Expiry is stored and evaluated on read; `actor.groups` lists every current membership row.
CREATE TABLE view."group" (                     -- a group's current definition: the registry's group: entry
  name text NOT NULL, permissions text[] NOT NULL DEFAULT '{}', scope text, "offset" bigint NOT NULL,
  PRIMARY KEY (name)                             -- a global group has tenant '' and a scope (0028 §8)
);
CREATE TABLE view.membership (
  actor_key text NOT NULL, "group" text NOT NULL, layer text NOT NULL, expires bigint, "offset" bigint NOT NULL,
  PRIMARY KEY (actor_key, "group", layer)
);
CREATE TABLE view.block (                       -- the latest block per actor and layer; an unblock deletes it
  actor_key text NOT NULL, layer text NOT NULL, removes text[], expires bigint, "offset" bigint NOT NULL,
  PRIMARY KEY (actor_key, layer)                 -- removes NULL is all-but-read
);
CREATE TABLE view.signing_key (                 -- the latest state of each signing key (07 §5.4); a revoked key keeps its row
  actor_key text NOT NULL, key_id text NOT NULL, alg text NOT NULL, public_key bytea NOT NULL,
  valid_from bigint NOT NULL, valid_until bigint, revoked_at bigint,   -- µs since the epoch
  registered bigint NOT NULL, "offset" bigint NOT NULL,                -- the key's first and latest records
  PRIMARY KEY (actor_key, key_id)
);
CREATE TABLE view.acl (                         -- the current ACL per target; a null record retires it
  target text NOT NULL, restrictions jsonb NOT NULL, read_kind text, extra jsonb, "offset" bigint NOT NULL,
  PRIMARY KEY (target)                           -- extra: parts, reserved, talk, name, members
);
CREATE INDEX acl_confidential ON view.acl (target) WHERE read_kind = 'confidential' OR extra ? 'confidential';   -- the hidden set (§4.14; 0056 A19, A20)
```

**`view.page` gains columns.** [0047](../decisions/0047-special-pages.md) §13 adds four, maintained by the page projection, each with an index with `ns`:

- `len integer`: bytes of the latest text, as MediaWiki's `page_len`;
- `latest_at timestamptz`;
- `revisions integer`;
- `random double precision`, as `page_random`: a function of the page, not a draw, so that a rebuild projects the value the write path did (§6.1). It is the first 52 bits of the MD5 of `{tenant}:{page_id}` as a fraction in [0, 1), uniform as MediaWiki's draw is ([0047](../decisions/0047-special-pages.md) A29).

`is_redirect boolean NOT NULL DEFAULT false` is from [0051](../decisions/0051-page-redirects.md) §5, so `prop=info` and `list=allpages&apfilterredir` need no join. **Reserved page IDs** are rows in `view.page` with `latest_offset` null and a `reserved boolean`; the title index includes them so that `create` finds the ID ([0023](../decisions/0023-moderation.md) §10).

**`view.actor` gains columns and status values.** `operator text` (a local actor key, null for primary accounts) and the status value `retired` ([0024](../decisions/0024-subsidiary-accounts.md) §10); the status value `pending`, which an OAuth-created subsidiary alone takes ([0025](../decisions/0025-oauth-server.md) §8); rows of kind `federated` with `raw` holding the remote IRI ([0022](../decisions/0022-federation.md) §10); `last_active timestamptz` ([0047](../decisions/0047-special-pages.md) §13); `editcount` and `created_at`, maintained by the activity projection from local `edit` rows, erased rows included and job rows excluded, from which the implicit `autoconfirmed` group is computed ([07](07-actors-and-accounts.md)). **The actor key is in the attestation part of a record, never in its header**, except as the key of an actor record itself; the actor tables and `view.activity.actor_key` are projected from the attestation, which is why an attestation cut (erasing that part) leaves the row with no actor. The three instance partitions `actors/{farm}`, `accounts/{farm}` and `log/{farm}` are child tables like any partition; farm accounts are rows in `view.actor` with the farm issuer, and their memberships and blocks in the tables above, with the empty-string tenant that marks the instance; nothing is new in `private`, since farm bindings are bindings and the aggregated bell reads existing inboxes ([0028](../decisions/0028-tenancy-policy.md) §12). The **name registry** is a unique index over the names of farm accounts and of every tenant's accounts, maintained by the actor projection when `identity.shared_names` is on; it is the farm-wide form of `actor_local_name`. Evaluation joins `view.account_link` to reach a tenant account's farm account ([0028](../decisions/0028-tenancy-policy.md) §3–4); L0 caches the result per session.

**An erased actor record still projects a row.** Erasure NULLs `name` and `raw` and sets `status = 'vanished'`; on a rebuild the erased record may be the first for its key, so the row is then created with the default kind, the erased content having held the real one.

Local entity pages get their `page_id` from the same per-tenant sequence as document pages, and mirrored entities take provider-ranged page IDs above 2^40 (§2.3), so `view.entity.page_id` and `view.page.page_id` never collide on a tenant and one `pageid` space covers both kinds of page; the unique key on `view.entity` is `(tenant, page_id)`, since a shared row and a tenant's overlay row for one entity carry the same page ID.

**ACLs and the denormalized flags.** `view.acl` holds moderation ACLs beside graph ACLs, indexed by target; the evaluation path reads it for the target and its enclosures, cached in L0, and the common case, no row, is one indexed miss ([0023](../decisions/0023-moderation.md) §10). Its columns are those of the SQL above, `(target, restrictions jsonb, read_kind, extra jsonb, "offset")` with `PRIMARY KEY (target)`; `target` takes the `tenant` and `set` target kinds of [0056](../decisions/0056-security-model.md) §3 as well, and `read_kind` (`confidential` or `moderation`) is derived from the right that set the record. Denormalized flags keep lists from joining: `view.page.deleted` and `view.entity.deleted boolean NOT NULL DEFAULT false` are derived from `read` ACLs on the target; `view.activity.visibility` and `view.post.hidden` are derived from `record` ACLs together with the erased-parts bitmask of §2.1; `view.actor.status = 'hidden'` from an `actor` ACL.

### 4.6 Activity, jobs and configuration

*Sources: [0013](../decisions/0013-postgres-storage.md) §5.5; [0020](../decisions/0020-change-feeds.md) §6; [0024](../decisions/0024-subsidiary-accounts.md) §10; [0025](../decisions/0025-oauth-server.md) §8; [0022](../decisions/0022-federation.md) §10; [0028](../decisions/0028-tenancy-policy.md) §12; [0056](../decisions/0056-security-model.md) §14; [0083](../decisions/0083-write-path-in-three-tiers.md) §1, §3, §6, §7; [0014](../decisions/0014-caches-and-search.md) A39.*

```sql
CREATE TABLE view.activity (                    -- 0010 §13, 0012 §3: one row per local record, job or event
  time timestamptz NOT NULL, partition bigint NOT NULL, "offset" bigint NOT NULL,
  kind text NOT NULL,                           -- edit | sync | log | job | erased
  source text NOT NULL,
  revid bigint, logid bigint,
  target_kind smallint, target_id text, target_member text,
  actor_key text, operator text, requested_by text, job_id bigint,
  summary_op text, summary_args text, comment text,
  tags text[] NOT NULL DEFAULT '{}',            -- from the attestation part (0030 §5)
  minor boolean, bot boolean, new boolean,
  size integer, delta integer,
  visibility smallint NOT NULL DEFAULT 0,       -- record ACLs and the erased bitmask (0023 §5)
  patrolled boolean NOT NULL DEFAULT false,     -- the patrol projection and the autopatrol rule (0023 §6)
  log_type text, log_action text, params jsonb,
  changes jsonb,                                -- sync summaries (0012 §2.2)
  PRIMARY KEY (partition, "offset")
);
CREATE INDEX activity_time   ON view.activity (time DESC, partition, "offset");   -- recent changes, 0012 §2.3
CREATE INDEX activity_actor  ON view.activity (actor_key, time DESC);             -- contributions
CREATE INDEX activity_target ON view.activity (target_kind, target_id, time DESC);-- history
CREATE INDEX activity_job    ON view.activity (job_id) WHERE job_id IS NOT NULL;
CREATE INDEX activity_unpatrolled ON view.activity (time DESC) WHERE NOT patrolled;  -- the review queue (0023 §10)
CREATE INDEX activity_tags   ON view.activity USING GIN (tags);                     -- tag filters (0047 §4)
CREATE UNIQUE INDEX activity_revid ON view.activity (revid) WHERE revid IS NOT NULL;
CREATE UNIQUE INDEX activity_logid ON view.activity (logid) WHERE logid IS NOT NULL;

CREATE TABLE view.job (                         -- projected from the local log (0011 §6.3)
  job_id bigint PRIMARY KEY, actor_key text NOT NULL, requested_by text,
  source text NOT NULL, source_version text, adapter_version text, mode text, graph text NOT NULL,
  params jsonb NOT NULL, status text NOT NULL, started timestamptz NOT NULL, finished timestamptz,
  counts jsonb, checkpoint_size bigint, sweep_count integer, sweep_threshold integer,
  start_offset bigint NOT NULL, finish_offset bigint,
  batch text                                    -- a batch's hash, for the write that names it (0104 §1)
);
CREATE TABLE view.job_reject (job_id bigint NOT NULL, line bigint NOT NULL, match_key text, reason text NOT NULL, PRIMARY KEY (job_id, line));

CREATE TABLE view.registry (                    -- current configuration (0004 §9): providers, issuers,
  tenant text NOT NULL DEFAULT '',              -- '' for instance-level kinds (0018 §3); the sentinel rule above
  kind text NOT NULL, code text NOT NULL,       -- namespaces, keyed types, roles, graph registry
  config jsonb NOT NULL, "offset" bigint NOT NULL,
  PRIMARY KEY (tenant, kind, code)
);
```

`view.activity` is MediaWiki's `recentchanges`, `revision` and `logging` tables folded into one, because [0012](../decisions/0012-api-requirements.md) §3 already folds their rows into one shape. Its row is written in tier 1, in the appending transaction (§6.2). It grows with local activity and the number of jobs, never with the mirrors: a sync of a million entities is one `job` row and one activity row, and a mirrored entity's own history, its mirror records and the upstream log events about it, is `view.entity_history` (§4.2), never rows here. `view.activity.patrolled boolean` with its partial index `WHERE NOT patrolled` serves the recent-changes filter, set by the patrol projection and the autopatrol rule of [0023](../decisions/0023-moderation.md) §6; the autopatrol decision, like every decision the write path takes from another partition's state (the operator of a transfer is the other), is written into the record's attestation part, and the projection reads it rather than reconstructing "as of" across partitions. `view.activity` gains `read_enclosures text[]`, the enclosures (namespace, sets, tenant) whose `read` ACLs govern the row, evaluated against L0 at serve time so that feed and log rows are filtered by principal without a stored group list going stale ([0056](../decisions/0056-security-model.md) §5, §14; §4.14).

**Feeds over `activity`.** The everything, one-target and watched sets are served by `view.activity`'s `activity_time` and `activity_target` indexes, with cluster and thread expansion done before the query. A watch set of tens of thousands of targets, which experienced MediaWiki editors have, is passed as an array parameter and bounded by the period window; this is the join MediaWiki runs on every watchlist load. Sync rows for a watched mirrored entity are read per target from `view.entity_history`, as a history reads them. Related sets are joins against `page_link_target` or `entity_ref` under the same window and the limit of [0020](../decisions/0020-change-feeds.md) §2. `private.watch` is small per account and never scanned across accounts ([0020](../decisions/0020-change-feeds.md) §6). `(time, partition, offset)` is the display order of a paged list; a stream consumer's resume token is a vector of per-partition high-water marks, which offsets are under the append lock, since source time is not commit order ([16](16-logs-feeds-and-notifications.md)).

`job_reject` holds the first N rejects for the job page ([0010](../decisions/0010-site-ui.md) §9); the full rejects file lives on disk or in object storage, and the download route streams it.

`view.registry`'s key is `(tenant, kind, code)` since [0018](../decisions/0018-tenants.md) §3 split the config kinds by scope; instance-level kinds (`key`, `graph`, `provider`, `issuer`, `keyed-type`, `tenant`, `alias`, and since then `tenancy`, `template`, `consumer`, the instance `sitelink-policy` and `federation-policy` lists, global `group`s, and `primary`, whose single code is `primary` ([0046](../decisions/0046-primary-tenant.md) §2)) have the empty-string tenant. Later ADRs project more kinds into it like every other setting: the rate-limit `site` config records ([0024](../decisions/0024-subsidiary-accounts.md) §10); OAuth consumers and `consumer-policy` ([0025](../decisions/0025-oauth-server.md) §8); `federation-policy` records, with `providers.toml` gaining `trust` (`verified` or `stream`) and the provider's key-chain URL ([0022](../decisions/0022-federation.md) §10); sitelink policy records and aliases ([0026](../decisions/0026-sitelinks.md) §6); the `tenancy`, `template`, `provider-readers` and global `group` kinds ([0028](../decisions/0028-tenancy-policy.md) §12); `view-pin` ([0027](../decisions/0027-preferences-and-portability.md) §5); `resolver` ([0029](../decisions/0029-resolver-namespaces.md) §3); `file-repo` ([0039](../decisions/0039-files-and-media.md) §20).

`provider-readers` ([0028](../decisions/0028-tenancy-policy.md) §5) is tenant scope, a record in the provider tenant's own `config`, not an instance-level kind.

```sql
CREATE TABLE view.tenant (                      -- 0056 §14
  tenant text PRIMARY KEY,
  live_statement_acls integer NOT NULL DEFAULT 0  -- live statement and property read ACLs; composition skips the lookup at zero
);

CREATE TABLE ops.visibility_epoch (             -- the cache purge epoch of §9.6 (0056 §7)
  tenant text PRIMARY KEY,
  epoch bigint NOT NULL DEFAULT 0,              -- bumped by a namespace or tenant read ACL only
  l0_epoch bigint NOT NULL DEFAULT 0            -- L0's epoch for ACLs and sets (§12.2)
);
```

The tenant's `read` ACL records project to both: one on a **namespace or tenant** target moves the visibility epoch in `ops.visibility_epoch` on (a `set` change bumps the generation of the members it touches instead, §9.6), and `view.tenant` keeps the count of live `statement` and `property` `read` ACLs is kept so that composition skips the per-statement ACL lookup while it is zero, which on every tenant but a private one it is; shared-row composition never looks. A tenant's configuration stays in `view.registry`.

The `view.filter`, `view.filter_hit`, `view.constraint_violation`, `view.constraint_count` and `view.value_key` tables of [0030](../decisions/0030-edit-filters.md) §11 and [0031](../decisions/0031-property-constraints.md) §5 sit beside these (§4.4, §4.13).

### 4.7 Page statements, categories, redirects and tables

*Sources: [0038](../decisions/0038-page-metadata-and-categories.md) §10; [0051](../decisions/0051-page-redirects.md) §5; [0045](../decisions/0045-table-content-model.md) §12; [0083](../decisions/0083-write-path-in-three-tiers.md) §6.*

```sql
CREATE TABLE view.page_statements (             -- the resolved statements of a page (0038 §1–2)
  page_id bigint PRIMARY KEY,
  version bigint NOT NULL,                      -- bumped on every change; the cache and ETag key
  statements bytea NOT NULL,                    -- canonical JSON statements, asserted ∪ projected, fused; compressed
  generation integer NOT NULL DEFAULT 0         -- bumped on erasure and hiding (0014 §5)
);

CREATE TABLE view.page_category (               -- categorylinks (0038 §3)
  page_id bigint NOT NULL, category text NOT NULL,   -- the normalized name, without the prefix
  sortkey text NOT NULL,
  from_render boolean NOT NULL DEFAULT false,   -- one writer per row class (§6.1)
  PRIMARY KEY (page_id, category, from_render)
);
CREATE INDEX page_category_members ON view.page_category (category, sortkey, page_id);

CREATE TABLE view.category (                    -- categoryinfo (0038 §4)
  title text PRIMARY KEY, page_id bigint,       -- NULL when the category has no page
  pages integer NOT NULL, subcats integer NOT NULL,
  hidden boolean NOT NULL DEFAULT false
);

CREATE TABLE view.redirect (                   -- MediaWiki's redirect table (0051 §1)
  page_id bigint PRIMARY KEY REFERENCES view.page,
  target_ns integer, target_title text NOT NULL,   -- target_ns NULL for an external redirect
  fragment text, interwiki text,                   -- interwiki set for an external redirect
  target_page_id bigint                            -- resolved at projection; NULL when broken or external
);
CREATE INDEX redirect_target ON view.redirect (target_ns, target_title);
```

**Projection order.** `page_category` and `category` run in step 2 of the replay order of §6.1, with `page`, since they read the latest text. The mapping and status projections, and the resolution of `page_statements`, run in step 4. Search and RDF consume pages in tier 3. A text edit's own categories and mapped statements are composed for the written page after commit (§6.2), so an editor who adds a category sees the mapped statement on reload ([0038](../decisions/0038-page-metadata-and-categories.md) §10). **`page_category`, `page_link` and `page_prop` have one writer per row class**, marked by `from_render`: the page projection writes the source-derived rows (what the stored text says) and the refresh job of [11](11-rendering-templates-and-modules.md) writes the expansion-derived rows, each owning its class exclusively; readers union them, and the refresh job never deletes a row it did not write.

**Redirects** are written in step 2 with `page`, because the projection reads only the page's latest text, and for the written page after commit, so a saved redirect works on the next request. `target_page_id` is refreshed when the target is created, deleted, undeleted or moved, by the title-index maintenance; `page_link` needs none, since it records a link's target by title ([0008](../decisions/0008-namespaces-and-document-pages.md) A42). The links projection ([0008](../decisions/0008-namespaces-and-document-pages.md) §10) records a `page_link` row from the redirect to its target, so "What links here" on the target lists its redirects, `list=backlinks&blredirect` expands through them, and `prop=redirects` is a query on `view.redirect`. The title resolver's lookup of `view.redirect` is one indexed read ([0051](../decisions/0051-page-redirects.md) §5).

**Tables** add no table. The definition is a page record's text ([0008](../decisions/0008-namespaces-and-document-pages.md) §4); the table has a `view.page` row with `content_model` `triplespace-table`; its links are `page_link` rows ([0045](../decisions/0045-table-content-model.md) §8). The grid is assembled from the entities' cached resolved views and is not cached as a whole page, since any row's edit would invalidate it ([0045](../decisions/0045-table-content-model.md) §12).

### 4.8 Threads, talk pages, boards and foreign threads

*Sources: [0019](../decisions/0019-discussions.md) §11; [0049](../decisions/0049-boards.md) §12; [0069](../decisions/0069-synchronized-talk-pages.md) §10; [0090](../decisions/0090-converting-talk-pages-comment-by-comment.md) §9; [0019](../decisions/0019-discussions.md) A44.*

Threads and talk pages get rows in `view.page` (namespace, title, content model `triplespace-thread` or `triplespace-talk` ([0041](../decisions/0041-content-models.md) §10), latest offset and revision ID, deleted, generation), so the title index and `page_link` cover them without change. Beside it:

```sql
CREATE TABLE view.thread (
  page_id bigint PRIMARY KEY REFERENCES view.page,
  target_kind smallint NOT NULL, target_id text NOT NULL, talk_page_id bigint NOT NULL,   -- the home
  subject text NOT NULL, status text NOT NULL DEFAULT 'open',
  created timestamptz NOT NULL, last_post timestamptz NOT NULL, post_count integer NOT NULL
);
CREATE TABLE view.thread_attachment (
  thread_id bigint NOT NULL REFERENCES view.thread,
  talk_page_id bigint NOT NULL,
  home boolean NOT NULL,
  attached timestamptz NOT NULL,
  attached_revid bigint NOT NULL,          -- the record that attached it here
  pinned timestamptz,                      -- when it was pinned here, if it is (0069 §4)
  PRIMARY KEY (thread_id, talk_page_id)
);
CREATE INDEX thread_attachment_talk ON view.thread_attachment (talk_page_id, attached);
CREATE UNIQUE INDEX thread_attachment_home ON view.thread_attachment (thread_id) WHERE home;
CREATE TABLE view.post (
  revid bigint PRIMARY KEY, thread_id bigint NOT NULL REFERENCES view.thread,
  parent_revid bigint, actor text, published timestamptz NOT NULL, updated timestamptz,
  latest_offset bigint NOT NULL,           -- the record holding the current text
  hidden smallint NOT NULL DEFAULT 0, erased boolean NOT NULL DEFAULT false,
  dt_name text, dt_id text,                -- an imported post's DiscussionTools name and ID (0090 §9)
  original timestamptz                     -- an imported post's original time (0090 §6)
);
CREATE INDEX post_thread ON view.post (thread_id, published);
CREATE INDEX post_dt_name ON view.post (dt_name) WHERE dt_name IS NOT NULL;
CREATE INDEX post_dt_id ON view.post (dt_id) WHERE dt_id IS NOT NULL;
CREATE TABLE view.talk_page (
  page_id bigint PRIMARY KEY REFERENCES view.page,
  target_kind smallint NOT NULL, target_id text NOT NULL, UNIQUE (target_kind, target_id)
);
CREATE TABLE view.talk_page_thread (       -- each thread that has been on a talk page (0019 A44)
  talk_page_id bigint NOT NULL, thread_id bigint NOT NULL,
  latest_offset bigint NOT NULL, latest_revid bigint NOT NULL, latest_at timestamptz NOT NULL,
  PRIMARY KEY (talk_page_id, thread_id)    -- the thread's newest record while attached here
);
CREATE INDEX talk_page_thread_thread ON view.talk_page_thread (thread_id);
```

**`view.talk_page_thread` is what a talk page is set back from** ([0019](../decisions/0019-discussions.md) A44). A talk page stands while any thread's record names it, and its latest revision is the newest record a thread wrote while attached to it ([16](16-logs-feeds-and-notifications.md) §6.1); a thread that has moved away or been detached still counts for both, and `view.thread_attachment` no longer shows it. So each record of a thread writes, for every talk page the thread is then attached to, a board included, the thread's row here with the record's offset, revision ID and time. When a thread is erased whole ([01](01-log-and-records.md) §5.3) its rows go; a talk page with rows left takes the newest of them as its latest revision, and one with none loses its `view.talk_page` row and its `view.page` row, a board keeping its page. Migration 0075 fills the table from the attachments that stand; a thread that had already left a talk page gets its row there at the next rebuild of the thread projection.

`view.thread_attachment` is the form of [0049](../decisions/0049-boards.md) §12 with the `pinned` column of [0069](../decisions/0069-synchronized-talk-pages.md) §10; [0019](../decisions/0019-discussions.md) §11 gives it with only `(thread_id, talk_page_id, attached)`. `view.thread.talk_page_id` stays, and is the home. The listing query reads `view.thread_attachment`, which replaces the `thread_talk` index. **A board has a `view.talk_page` row** from its creation, with `target_kind` `page` and `target_id` its own page ID, so every query that starts from a talk page works on boards. These are log-replayed projections in the sense of §6, written for the thread or talk page an interactive write touched in the after-commit slot of §6.2, so a posted thread is listed on the next request. An imported post's `dt_name`, `dt_id` and `original` come from its `imported_from`; `Special:GoToComment` finds a post by either index ([0090](../decisions/0090-converting-talk-pages-comment-by-comment.md) §9; [13](13-mirrored-pages.md) §5.17).

**Foreign threads** are the projection of the followed talk pages' puts ([0069](../decisions/0069-synchronized-talk-pages.md) §2):

```sql
CREATE TABLE view.foreign_thread (               -- instance scope; projection of the followed talk pages' puts (0069 §2)
  repo text NOT NULL, n bigint NOT NULL,           -- page ID = provider number << 40 | 1 << 39 | n
  name_hash bytea NOT NULL,                        -- 16 bytes of SHA-256 of DiscussionTools' heading name
  talk_upstream_page_id bigint NOT NULL,           -- the talk page it belongs to
  at_upstream_page_id bigint NOT NULL,             -- where it is now: the talk page or an archive subpage
  section integer NOT NULL, pinned boolean NOT NULL DEFAULT false,   -- section 0 is pinned
  state text NOT NULL,                             -- open | archived | removed
  first_comment timestamptz, last_comment timestamptz, comments integer NOT NULL DEFAULT 0,
  partition bigint NOT NULL, "offset" bigint NOT NULL,              -- the put that last changed it
  PRIMARY KEY (repo, n)
);
CREATE UNIQUE INDEX foreign_thread_name ON view.foreign_thread (repo, name_hash);
CREATE INDEX foreign_thread_talk ON view.foreign_thread (repo, talk_upstream_page_id, first_comment);

CREATE TABLE ops.upstream_post (                 -- tenant scope; the send of 0069 §5–6
  id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  actor_key text NOT NULL, repo text NOT NULL, upstream_user_id bigint NOT NULL,
  talk_upstream_page_id bigint NOT NULL, thread_n bigint, parent_anchor text,  -- NULL thread_n: a new section
  subject text, wikitext text,                     -- dropped once synced, or seven days after failing
  state text NOT NULL,                             -- queued | sent | synced | failed
  upstream_revid bigint, error jsonb,
  created timestamptz NOT NULL, updated timestamptz NOT NULL
);
```

The talk listing reads `view.thread_attachment` and `view.foreign_thread` and merges them by time.

### 4.9 Files

*Sources: [0039](../decisions/0039-files-and-media.md) §20, A19, A21, A25; [0065](../decisions/0065-mediainfo-captions-and-commons.md) §4.*

| Schema | Table | Holds |
|---|---|---|
| `view` | `file` | `(tenant, page_id, current_partition, current_offset, sha256, mime, media_type, size, width, height)`: the current version of each file page; gains `mediainfo_id` for the foreign file's `WDM` ([0065](../decisions/0065-mediainfo-captions-and-commons.md) §4) |
| `view` | `file_version` | `(tenant, page_id, partition, offset, revid, time, actor_key, comment, action, sha256, sha1, size, mime, media_type, width, height, pages, duration, metadata jsonb, visibility)`, indexed by `sha256` and by `sha1`; `time`, `actor_key` and `comment` are the record's own, kept here since no other projection reads upload records yet ([0039](../decisions/0039-files-and-media.md) A21) |
| `view` | `blob` | `(scope, sha256, size, refs, readable_refs, unreadable_since, state)`: the reference count of [0039](../decisions/0039-files-and-media.md) §9, `unreadable_since` for reclamation, `state` `present` or `gone`. The projection is a pure count with no side effect: byte destruction is an `ops` job that takes a hash whose count reached zero, re-checks the count at the live head under a lock, and deletes, so a replay destroys nothing (§6.1) |
| `view` | `file_link` | `(tenant, from_page_id, file_name)`: file usage ([0039](../decisions/0039-files-and-media.md) §13) |
| `view` | `file_block` | `(alg, hash, takedown_id, expunged boolean)`: from `blob` ACLs and `expunge` records ([0039](../decisions/0039-files-and-media.md) §10), read on every upload and every serve |
| `view` | `file-repo` in `registry` | Repository configuration ([0039](../decisions/0039-files-and-media.md) §11) |
| `ops` | `upload_stash` | `(key, tenant, actor_key, sha256, sha1, size, mime, warnings, created, expires)` ([0039](../decisions/0039-files-and-media.md) §5) |
| `ops` | `blob_delete` | Objects queued for deletion by erasure, expunge and the orphan sweep, with attempts, so that a store outage delays deletion and never forgets it |

**How the count is kept** ([0039](../decisions/0039-files-and-media.md) A19). Hashes in these tables are lowercase hexadecimal text, as the upload record and the blob store's keys hold them. A hash's row of `view.blob` is recomputed from the version rows that name it each time one of them changes, never stepped up or down, so that applying a record twice leaves what applying it once does. A hash that no version names has no row ([0039](../decisions/0039-files-and-media.md) A25): the row is dropped when its count reaches zero, which is what a rebuild derives once an erasure has taken the last version's content, and the `ops` job reads a missing row as zero. The `state` column is not used. `unreadable_since` is the time of the record that took the hash's last readable reference, not the time it was projected, so a rebuild computes the same instant. An upload record is its page's revision ([12](12-files-and-media.md) §1.3), so the file projection also moves `view.page`'s latest revision on. A backup carries `ops.blob_delete`, so that an erasure whose bytes were still to go is finished after a restore, and leaves `ops.upload_stash`, whose entries expire in hours.

**Projection order.** The file projection runs in step 2 of §6.1 with pages, after the ACL projection, since `visibility` and `readable_refs` read ACLs; for an interactive write it is applied for the written file page in the after-commit slot of §6.2, so an upload, deletion or takedown is effective on the next request. Metadata extraction ([0039](../decisions/0039-files-and-media.md) §6) runs behind, as the search indexer does, and a version is served before its metadata is ready.

### 4.10 Reports and site statistics

*Sources: [0047](../decisions/0047-special-pages.md) §13, A43; [0083](../decisions/0083-write-path-in-three-tiers.md) §3, §6.*

```sql
CREATE TABLE view.report_entry (                -- 0047 §4.3: projection and batch reports
  tenant bigint NOT NULL, report text NOT NULL, scope text NOT NULL DEFAULT 'local',  -- graph set (0047 §4.2)
  key text NOT NULL, sort_value bigint, detail jsonb,
  PRIMARY KEY (tenant, report, scope, key)
);
CREATE INDEX report_entry_order ON view.report_entry (tenant, report, scope, sort_value DESC, key);
CREATE TABLE view.report_state (
  tenant bigint NOT NULL, report text NOT NULL, scope text NOT NULL,
  mode text NOT NULL,                           -- projection | batch
  computed_at timestamptz, row_count bigint,
  PRIMARY KEY (tenant, report, scope)
);
CREATE TABLE view.site_stats (                  -- 0047 §9: MediaWiki's site_stats
  tenant text PRIMARY KEY,                      -- text, not bigint: 0013 §5's tenant column
  pages bigint, articles bigint, edits bigint, files bigint, users bigint, active_users bigint, entities bigint,
  admins bigint, computed_at timestamptz        -- when the row was last counted
);
```

The `tenant` column of `report_entry`, `report_state` and `site_stats` is `text NOT NULL DEFAULT ''` like every other (§4.1); the SQL above shows it so.

`articles` counts main-namespace pages with at least one link that are not redirects, MediaWiki's default `$wgArticleCountMethod`, and every local entity, as Wikibase counts an item.

**How the row is kept.** The row is counted from `view` in one statement and kept with the time of the count. A read returns it, and counts again first where there is no row or it is older than five minutes; one count runs at a time for a tenant, and a read that finds one running takes the row as it stands. So a number can be five minutes old, and the first read on a large tenant waits for the scan.

**What is counted** is what an anonymous reader can see ([09](09-security-and-moderation.md) §4.9):

| Column | Counts |
|---|---|
| `pages` | Pages in every namespace that are not deleted and not behind a read restriction, entities' pages among them |
| `articles` | As above |
| `edits` | Local revisions of those pages and entities; an edit to a deleted or restricted page is not counted |
| `files` | 0 until files are projected ([0039](../decisions/0039-files-and-media.md)) |
| `users` | Registered accounts, pending ones left out |
| `active_users` | Registered accounts with an edit or a log entry in the last 30 days, MediaWiki's `$wgActiveUserDays` |
| `entities` | Local entities that are not deleted |
| `admins` | Members of `sysop` or `owner`, the tenant's and the instance's |

`siprop=statistics` answers from the row with MediaWiki's keys (`images` is `files`), `ts-entities`, and `jobs`, which is the job queue's length read live.

**Projection class.** `report` and `site_stats` are **view-derived** projections (§6.1): entity reports consume composition events, triggering only when a canonical's row changes and the cluster has a local member, with freshness bounded by composition lag and shown beside "computed at"; page and user reports follow `activity` and `page_link`; and a rebuild of any of them is a scan of the `view` tables it reads, never a log replay. The refresh job applies their deltas for the tables it writes ([0047](../decisions/0047-special-pages.md) §4.3). Batch runs and export jobs are `ops` work, beside the export jobs of §4.16.

### 4.11 RDF deltas

*Sources: [0032](../decisions/0032-sparql-update-stream.md) §3, A20; [0083](../decisions/0083-write-path-in-three-tiers.md) §3, §7.*

```sql
CREATE TABLE view.rdf_delta (
  seq          bigint PRIMARY KEY,         -- the cursor; assigned by the one delta consumer, so insert order is commit order
  tenant       text NOT NULL DEFAULT '',  -- '': a shared-row delta, visible to every tenant that reads its provider (0018 §6, 0013 §5)
  graph        text NOT NULL,             -- resolved | local | mirror/{provider} | metadata
  provider     text,                      -- for a shared delta, the provider whose graph produced it (0032 §4)
  entity_id    text,                      -- the subject entity, in source form; NULL for a metadata-only event
  partition    bigint, "offset" bigint,   -- the record that caused it, where one did
  resolved_version bigint,                -- 0013 §5.1, for resolved deltas
  deleted      bytea NOT NULL,            -- N-Triples (N-Quads under full), canonical order, lz4
  inserted     bytea NOT NULL,
  retracted    bytea NOT NULL DEFAULT '',  -- `DELETE WHERE` patterns, one to a line: what leaves without being named (0032 A20)
  txn          bigint NOT NULL,            -- the appending transaction; one event per txn (0032 §6)
  time         timestamptz NOT NULL
);
CREATE INDEX rdf_delta_txn ON view.rdf_delta (txn, seq);
CREATE INDEX rdf_delta_tenant ON view.rdf_delta (tenant, seq);
CREATE INDEX rdf_delta_entity ON view.rdf_delta (entity_id, seq);   -- the erasure purge (0032 §5)
CREATE INDEX rdf_delta_record ON view.rdf_delta (partition, "offset");   -- the erasure purge of metadata-only rows

CREATE TABLE view.rdf_shown (              -- what the stream last showed: the old side of the next delta (0032 A15)
  tenant text NOT NULL DEFAULT '', graph text NOT NULL, entity_id text NOT NULL,
  provider text, triples bytea NOT NULL,   -- sorted N-Triples lines, lz4
  PRIMARY KEY (tenant, graph, entity_id)
);
CREATE TABLE view.rdf_overlay (            -- the spans of seq over which a tenant overlaid a shared entity (0032 A16)
  tenant text NOT NULL, entity_id text NOT NULL, from_seq bigint NOT NULL, to_seq bigint,
  PRIMARY KEY (tenant, entity_id, from_seq)
);
CREATE TABLE view.rdf_node (               -- how many entities show each reference or value node (0032 A17)
  tenant text NOT NULL DEFAULT '', graph text NOT NULL, node text NOT NULL, uses integer NOT NULL,
  PRIMARY KEY (tenant, graph, node)
);

CREATE TABLE ops.tenant_epoch (            -- the stream epoch per tenant
  tenant text PRIMARY KEY,                 -- '' for the shared stream
  epoch bigint NOT NULL DEFAULT 0, rendering_version integer NOT NULL,
  enabled boolean NOT NULL DEFAULT true,   -- work is queued while it is
  filled boolean NOT NULL DEFAULT false,   -- the consumer has recorded what the graphs show
  horizon bigint NOT NULL DEFAULT 0,       -- the seq before which the stream cannot be resumed
  loading boolean NOT NULL DEFAULT false,  -- a load is running: nothing is queued or stored (0032 A18)
  fill_at text,                            -- the last entity a fill under way has recorded (0032 A19)
  fill_start bigint                        -- the seq at which that fill began
);
```

- **The delta is a tier-3 consumer** (§6.1), behind the `site` setting `updates.enabled` (default off). It consumes composition events, renders the entity's public form as a dump would, compares it with what the stream last showed (`view.rdf_shown`, which it then replaces) and stores the difference; the first thing it does for a tenant is the fill that records every entity without a delta, a batch of entities to a unit of work (02 §6.2; 0032 A15, A19). A dump load sets `loading`, which stops the queueing and the storing until the load's end queues a fill (0032 A18). It is computed in no write and in no composition; an instance that does not serve the stream pays nothing for it, and bootstrap and bulk modes produce no deltas.
- **`seq` is the cursor, assigned by a single sequencer.** The one delta consumer assigns `seq` as it writes, so insert order is commit order and a consumer reading `seq > cursor` never skips a row that committed late; it is one sequence for the instance, so every tenant's stream is a filter over one total order, and it can be served from a replica. Consumers apply events in `seq` order and never see two events for one entity out of order.
- **A transaction is one event.** Every row carries the `txn` of the appending transaction whose records caused it (`txn bigint NOT NULL`, indexed with `seq`); the consumer delivers the deltas of one transaction, an edit or one block of a bulk job, as one event whose cursor is the transaction's last `seq`, so a consumer applies an edit atomically and never sees half of it.
- **Retention is a window.** Rows older than `updates.retention` (`site` configuration, default 30 days) are deleted by a daily sweep. A consumer whose cursor has fallen out of the window is told to reload ([0032](../decisions/0032-sparql-update-stream.md) §6). This is how a Kafka-fed updater behaves, with the window as the topic's retention.
- **The table is stored, not recomputed.** A rebuild of `view` **truncates** `rdf_delta` rather than replaying it, since replaying a `latest` mirror would emit all of Wikidata's RDF into a thirty-day window to no purpose; delta production restarts at the rebuild's head, and consumers reload from the post-rebuild dump as they do after bootstrap ([02](02-graphs-rdf-and-query.md)). Every cursor carries an **epoch**: `ops.tenant_epoch` holds one per tenant, and one for the shared stream, bumped by a rebuild, by a change to the tenant's provider list or isolation, and by a base alias, so a tenant that opts in to a provider tells only its own consumers to reload. The epoch carries a **rendering version** that a change to `scatter-wikibase-rdf`, `triplespace-rdf` or a normalizer increments, because `DELETE DATA` matches only byte-identical triples; the lexical forms are pinned as a fixture in `wikibase-compat.md`. A cursor from an earlier epoch is refused with the reload response, as an expired one is.
- **A hidden entity's rows hold patterns.** The delta that takes a deleted or read-restricted entity out of a graph has empty `deleted` and `inserted` and its patterns in `retracted`, and the consumer rewrites the entity's earlier rows in that graph the same way, found by `entity_id` (02 §6.3; 0032 A20).
- **Erasure purge** finds rows by `entity_id` and, for metadata-only rows, by `(partition, "offset")` (§9.6).
- **`txn` is stamped when the work is queued.** Composition queues the delta consumer's work in its own transaction, and the work key carries `pg_current_xact_id()`; no record and no other table holds a transaction ID (0032 A15). Both sides of a delta are sorted N-Triples lines, compressed by TOAST's lz4, and `seq` comes from a sequence the consumer draws on while it holds one advisory lock for the instance (0032 A17).
- **A backup carries `ops.tenant_epoch`** and none of the `view` tables here. A restore begins a new epoch for every stream that was on and has it record its graphs again, since the rebuild left no deltas and a cursor from before the restore must not pass as current (0032 A17).
- **A delta is never a record.** Nothing here enters the log; the stream is derived, unverifiable and rebuildable, which is what distinguishes it from the verified sync of [0022](../decisions/0022-federation.md) Part A.

### 4.12 Page repositories, mirrored pages, forks, shallow mirrors and derivations

*Sources: [0052](../decisions/0052-page-repositories-and-title-inheritance.md) §8; [0053](../decisions/0053-mirrored-pages.md) §8; [0054](../decisions/0054-forking-a-mirrored-page.md) §10; [0070](../decisions/0070-shallow-entity-mirroring.md) §10; [0071](../decisions/0071-derived-statements-from-mirrored-pages.md) §12; [0092](../decisions/0092-following-recent-changes.md) §3.; [0104](../decisions/0104-batches-and-the-job-runner.md) §8.*

```sql
CREATE TABLE view.foreign_title (            -- the title index of a repository (0052 §2–3; filled by 0053 §3)
  repo text NOT NULL,                          -- the repository name; instance scope, shared by every tenant that lists it
  ns integer NOT NULL, title text NOT NULL,    -- the repository's own namespace number and normalized title
  upstream_page_id bigint NOT NULL,
  is_redirect boolean NOT NULL DEFAULT false,
  redirect_ns integer, redirect_title text, redirect_fragment text,
  lastrevid bigint, touched timestamptz,
  PRIMARY KEY (repo, ns, title)
);
CREATE INDEX foreign_title_page ON view.foreign_title (repo, upstream_page_id);
```

The table is instance scope, like `files/{repo}` and the shared entity views (§7): a repository's titles are the same for every tenant, and English Wikipedia's are tens of millions of rows kept once. Which tenants read which repository is `pages.repos`. `view.page` is unchanged: foreign pages have no row in it, and the resolver joins the two. A stack is not cached; its two reads are indexed. A rendered foreign page is cached as [0053](../decisions/0053-mirrored-pages.md) §4 says. The `p:` key of a local page gains nothing, since a local primary renders as before ([0052](../decisions/0052-page-repositories-and-title-inheritance.md) §8).

```sql
CREATE TABLE view.foreign_page (                 -- the bundles the instance holds (0053 §1), both modes
  repo text NOT NULL, upstream_page_id bigint NOT NULL,
  ns integer NOT NULL, title text NOT NULL,
  revid bigint NOT NULL, revision_time timestamptz NOT NULL,
  content_model text NOT NULL,
  is_redirect boolean NOT NULL DEFAULT false, redirect_ns integer, redirect_title text, redirect_fragment text,
  metadata bytea NOT NULL,                        -- categories, templates, images, langlinks, page properties, sections; compressed
  retrieved timestamptz NOT NULL, expires_at timestamptz NOT NULL,
  partition bigint, "offset" bigint,              -- the mirrored-page record in mirror mode; NULL in proxy mode
  last_read timestamptz,                          -- for mirror.set = on-demand and the proxy cache's grace
  PRIMARY KEY (repo, upstream_page_id)
);
CREATE UNIQUE INDEX foreign_page_title ON view.foreign_page (repo, ns, title);

CREATE TABLE ops.repo_cursor (                   -- a follower's position: an event stream's or a recent-changes poll's (0053 §6; 0092 §3)
  tenant text NOT NULL DEFAULT '',                -- '' for the instance's followers
  kind text NOT NULL,                             -- repo | provider | source
  name text NOT NULL,                             -- the repository, the provider slug or the source name
  last_event_id text, last_event_time timestamptz,           -- an event stream's
  rc_time timestamptz, rc_continue jsonb, rc_seen jsonb,     -- a poll's: newest time seen, continuation, [[rcid, time], …] within follow.tail
  rc_retry jsonb,                                 -- [[entity ID, revid], …] read stale, to read again (0092 §2)
  loaded_to timestamptz, handed_over boolean NOT NULL DEFAULT false,  -- where the last load ended; whether the follower took over (0092 §5)
  late bigint NOT NULL DEFAULT 0, stale bigint NOT NULL DEFAULT 0,    -- the poll's counters (0092 §7)
  job jsonb,                                      -- the follower's open job, the day's: ID, day, counts so far (0092 A6)
  gap jsonb,                                      -- a gap the follower would not cross: position, oldest change, when found (0092 A15)
  upstream_lag jsonb,                             -- what the wiki last said when it refused for lag, until it answers (0092 A17)
  lag_seconds integer, updated timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant, kind, name)
);
CREATE TABLE ops.page_fetch (                    -- fetch and put queue, deduplicated (0053 §4–6)
  repo text NOT NULL, ns integer NOT NULL, title text NOT NULL, reason text NOT NULL, queued timestamptz NOT NULL,
  PRIMARY KEY (repo, ns, title)
);
```

`view.foreign_page` is instance scope. In `proxy` mode its rows are the pages whose bundles are in the L1 cache (the `fp:` keys of §12.1), and a row is dropped when its bundle is evicted; it is the one `view` table that is not a projection of any log, which the eviction rule and the `proxy` mode's definition ([0053](../decisions/0053-mirrored-pages.md) §4) make deliberate, as [0042](../decisions/0042-template-expansion-and-parsoid.md) §10 made the render tables. In `mirror` mode it is the projection of `pages/{repo}` and is rebuilt from it.

```sql
CREATE TABLE view.fork (                        -- one row per fork, article or dependency (0054 §1, §4)
  page_id bigint PRIMARY KEY REFERENCES view.page,
  repo text NOT NULL, upstream_page_id bigint NOT NULL, upstream_revid bigint NOT NULL,
  upstream_time timestamptz NOT NULL, forked timestamptz NOT NULL, forked_by text NOT NULL,
  kind text NOT NULL,                             -- article | dependency | talk | file-page
  parent_fork bigint,                             -- the article fork a dependency came with
  job_id bigint,
  history_state text NOT NULL,                    -- pending | seeding | complete | partial | metadata-only
  revisions_seeded integer NOT NULL DEFAULT 0, revisions_total integer,
  files_copied timestamptz
);
CREATE INDEX fork_repo_page ON view.fork (repo, upstream_page_id);
```

`view.upstream_revision` takes page subjects as [0054](../decisions/0054-forking-a-mirrored-page.md) §3 says. `ops.fork` is the job queue. `view.page` is unchanged: a fork is a page.

**Shallow mirroring** ([0070](../decisions/0070-shallow-entity-mirroring.md) §10):

- `ops.entity_fetch (tenant, provider, entity_id, reason, enqueued, attempts, depth)` with reasons `read`, `linked`, `closure`, `event`, `sweep`, `manual`, `crawl`; a unique key on `(tenant, provider, entity_id)` so a busy entity is fetched once. `tenant` is `''` for a registry provider; for a tenant's entity source it is the tenant, and `provider` is the source's name ([0078](../decisions/0078-entity-sources.md) §4). `entity_id` is the ID as the upstream knows it (`Q42`), whatever form named it. The provider's or source's follower drains it, deleting a batch's rows in the transaction that commits the batch ([0070](../decisions/0070-shallow-entity-mirroring.md) A9); a backup carries it.
- `ops.job_queue (tenant, job_id, partition, kind, params, payload, actor_key, submitted, claimed_by, claimed_at, heartbeat, attempts, progress, cancel, not_before)` ([0104](../decisions/0104-batches-and-the-job-runner.md) §8): a submitted job waiting for the runner, keyed by the job ID minted at submission; `kind` names the job (`import`, `export`, `dump`, `revert`, `sync`, `adopt`, `follow`), `params` what it needs and `payload` an uploaded file where the kind takes one; a row is claimed under `SELECT … FOR UPDATE SKIP LOCKED` by one runner task per partition, which refreshes `heartbeat` and writes `progress` while it runs, and deleted when the job's finish or fail record is written; a claimed row whose heartbeat has gone stale was a runner that died, and the next claim marks the dead run interrupted and runs the job again under a new ID, `attempts` counting the claims. `not_before` holds a row back until a time: a follower's row, put back after each pass for the next ([0104](../decisions/0104-batches-and-the-job-runner.md) A9).
- `ops.repo_cursor` holds a row of kind `provider` per provider's follower and, under the tenant, of kind `source` per entity source's, whether it follows an event stream or polls recent changes ([0092](../decisions/0092-following-recent-changes.md) §3).
- The set itself is `view.entity_source` rows for the provider (`tenant = ''`); no new table.

**Derived statements** ([0071](../decisions/0071-derived-statements-from-mirrored-pages.md) §12):

- `view.derivation (tenant, source, page_id, extractor, upstream_revid, config_rev, offset, subjects)`, one row per key, the projection of `derived/{source}`.
- `view.derivation_subject (tenant, subject, source, page_id, extractor)`, primary key on all five, indexed by `(tenant, subject)`: the reverse index composition reads ([0071](../decisions/0071-derived-statements-from-mirrored-pages.md) §7) and that `GET /entity/{id}/derivations` serves. **A derivation naming a foreign subject is an overlay trigger** (§7): the tenant's resolved view of `WDQ123` differs from the shared row once a derivation names it, so composition finds the subject's derivations here and writes the tenant's overlay row. The derived statement ID hashes the match key, never the resolved subject, so a later `same-as` that resolves the key to another member of a cluster changes no statement ID and orphans no correction.
- `ops.extraction (tenant, source, page_id, reason, enqueued, attempts)`, unique on `(tenant, source, page_id)`.

The derivation projection runs in step 2 of §6.1, beside `entity_source`, and writes the `derived/{source}` graph's state to `view.graph_state` (§4.2); composition of the subjects it names follows as tier 2.

### 4.13 Edit filters

*Sources: [0030](../decisions/0030-edit-filters.md) §11; [0083](../decisions/0083-write-path-in-three-tiers.md) §1; [0119](../decisions/0119-the-shared-cache-in-valkey.md) A7.*

- `view.filter (id, tenant, version_offset, name, enabled, private, scope, contexts, rule, actions jsonb, exempt_groups, hits bigint, last_hit)`: the projection of the latest record per filter key; the compiled rule is held in L0 per process and rebuilt on change.
- `view.filter_hit (partition, offset, filter_id, filter_version, actor_key, actions, target_kind, target_id, record_partition, record_offset, refused boolean, time)`, indexed by filter and by actor, for the log page and `list=abuselog`; the context variables and attempted content are read from the hit record itself.
- Filters are evaluated in tier 1, the appending transaction (§6.2, after the ACL checks), and hits are appended in the same transaction as the write they concern, or alone for a refusal. A filter's scope excludes job writes by default (`jobs = false`); a filter that opts in sees them, and hits from job writes aggregate into one hit record per (filter, job) carrying a count and the first N record coordinates, as a job's rejects do; the `rate` variable is computed lazily. The `filter` projection runs in step 1 of §6.1, since the write path reads it.
- Throttle counters are `rl:filter:{id}:{key}` in Valkey with the filter's window as TTL; without Valkey, or while it does not answer, they are per-process counters, as the `rl:` counters are (§9.8).
- The abuse-handling store of [0007](../decisions/0007-actor-identity.md) §3 gains a row per hit `(hit partition, hit offset, ip, expires)`, in `private`, under the store's retention.

### 4.14 Sets and visibility

*Sources: [0056](../decisions/0056-security-model.md) §14; [0083](../decisions/0083-write-path-in-three-tiers.md) §3; [0118](../decisions/0118-enforcement-below-the-handler.md) §10, A19; [0014](../decisions/0014-caches-and-search.md) A39.*

| Schema | Table | Serves |
|---|---|---|
| `view` | `set_member (tenant, set_id, kind, id)`, indexed by `(tenant, kind, id)` | The sets a target is in, one lookup per read; written by the ACL projection |
| `view`, `ops` | `live_statement_acls integer` on `view.tenant`; `ops.visibility_epoch`; the partial index `acl_confidential` on `acl` | The purge epoch of §9.6; the counter that lets composition skip the statement-ACL lookup (§4.6); the per-request hidden set that filters feed and log rows by principal ([0056](../decisions/0056-security-model.md) §5) |
| `view` | `read_restriction (tenant, target, grp, expires)`, one row for each confidential `read` restriction of the tenant, `grp` null for a restriction to nobody; written by the ACL projection in the transaction that writes `acl` | What the row-level security policies probe ([09](09-security-and-moderation.md) §9.6) |
| `view` | `acl` (existing) gains the `tenant` and `set` target kinds and a `kind = confidential \| moderation` column, derived from the right that set the record | The two kinds of [0056](../decisions/0056-security-model.md) §2 |

The visibility set of a target is computed at read time from the enclosure chain: the tenant row, the namespace, the sets `set_member` names, the page or entity, and for a statement its property and entity, which is the one indexed query [0023](../decisions/0023-moderation.md) §2 already describes with two more terms. It is cached in L0 per target version and tenant epoch. **A stored row never holds a group list.** A feed or log row stores nothing about visibility. A list is filtered at serve time by the principal's **hidden set**: the targets of the tenant's confidential `read` restrictions in force that the principal does not satisfy (the tenant, the `pages` graph, namespaces, sets and pages, and the threads whose home talk page those hide), read once per request through the partial index `acl_confidential` and applied to the list query as array parameters, as it is to every lookup by title or ID ([0056](../decisions/0056-security-model.md) A19). It is the chain's index (09 §9.2): beside what is absent it carries, tagged apart, what a moderation restriction on the tenant, a graph, a namespace or a set removes, and the pages and threads of an account whose name is hidden; a page's deletion is a flag on its row and is not in it ([0118](../decisions/0118-enforcement-below-the-handler.md) A19). Its cost grows with the number of confidential restrictions, not with rows, and a restriction written, changed or expired changes what every row means at once. Where a tenant holds many individually restricted targets, the set is cached in L0 per tenant, ACL offset and the principal's group set; many targets are better restricted by a namespace or a set, one row each, and a set filters by `set_member` rather than by expanding its members. Search documents store a *reference* to their target's enclosures at projection time (`read_enclosures`: the namespace, the sets and the tenant the target is under), and the groups those enclosures require are evaluated at serve time from the L0 ACL cache, so a namespace or set restriction, or one that expires, changes what a stored document means without a rewrite of every document under it (§11.5). The ACL and visibility re-projection of the rows a restriction touches (the `deleted` and `hidden` flags, the search documents) is a tier-3 consumer (§6.1). Nothing is added to `private`; a watch, inbox row or preference is already the holder's alone, and filtering by what the holder may read happens on the public side of the join ([0020](../decisions/0020-change-feeds.md) §3).

**Row-level security on `view`** ([0118](../decisions/0118-enforcement-below-the-handler.md) §10; [09](09-security-and-moderation.md) §9.6). Every `view` table whose rows are about one page, one entity or one thread has row-level security enabled, with two policies, as `log.record` has for the accounts partition (§1.2): the service roles see every row, and `ts_reader` sees a row where `view.read_restriction` holds no row in force, for the target, its namespace, its graph, its tenant or a set `set_member` names for it, whose group is not among those the connection's setting lists. `page`, `entity` and `thread` are tested by their own columns, a thread through its home page's row; a table that hangs off one of them (terms, revisions, activity, posts, page text) is tested through that row. Tables about no target (the registry, `acl`, `set_member`, jobs) have no policy. `read_restriction` is the one place a group is stored beside a target, and it is the restriction's own row, not a copy on the rows it covers: "a stored row never holds a group list" still holds for every row a restriction encloses. The migration that enables a policy is repeated by the grants that converge on every migration run (§1.2).

### 4.15 Scopes, sprints, schemas, publications and dumps

*Sources: [0060](../decisions/0060-scopes.md) §10; [0061](../decisions/0061-sprints-and-tasks.md) §11; [0074](../decisions/0074-publishing-a-scope-to-an-external-wiki.md) §8; [0076](../decisions/0076-dataset-publication.md) §6; [0083](../decisions/0083-write-path-in-three-tiers.md) §3.*

- `view.scope` and `view.scope_member` as in [0060](../decisions/0060-scopes.md) §5; the scope projection is a tier-3 consumer (§6.1) and the refresh job is in `ops` ([0060](../decisions/0060-scopes.md) §10). **`view.scope_trigger (tenant, trigger_kind, key, scope_page_id)`** is compiled from each scope definition at save, with keys such as `property:P31`, `category:{page}`, `table-row:{page}` and `sitelink`, and held in L0, so a composition event that matches no trigger costs one hash probe. A scope's initial computation is always a job; a truncated scope is "the first N found, refilled by a job when it falls below N", and an `intersection` or `difference` whose non-probeable operand is truncated is refused at save.
- `view.sprint` and `view.task` ([0061](../decisions/0061-sprints-and-tasks.md) §6), a tier-3 consumer following the scope projection; the initial computation as an `ops` job ([0061](../decisions/0061-sprints-and-tasks.md) §11).
- `view.schema_report`: a subject's conformance to an entity schema bound to a scope it is in ([0064](../decisions/0064-entityschema-and-validation.md) §5), written only by the tier-3 validation consumer, never inline; binding a schema to a scope is refused at scope save when bound-schema × scope size exceeds a per-tenant cap an operator may raise. See the catalogue in §5.
- `ops.publication_page (tenant, publication, title, group_key, last_revid, text_hash, written_at, state)` with states `current`, `dirty`, `conflict`; `private.publication_credential (tenant, publication, username, secret)` ([0074](../decisions/0074-publishing-a-scope-to-an-external-wiki.md) §8). The routes and the CLI are in [18](18-api.md).
- `ops.dump (tenant, scope, format, generated_at, blob, sha256, members, manifest)`; dumps run as jobs and appear on `Special:Jobs` ([0076](../decisions/0076-dataset-publication.md) §6). The routes and the CLI are in [18](18-api.md).

### 4.16 The `private` and `ops` tables

*Sources: [0013](../decisions/0013-postgres-storage.md) §4; [0021](../decisions/0021-notifications.md) §8; [0022](../decisions/0022-federation.md) §10; [0024](../decisions/0024-subsidiary-accounts.md) §10; [0025](../decisions/0025-oauth-server.md) §8; [0027](../decisions/0027-preferences-and-portability.md) §8; [0030](../decisions/0030-edit-filters.md) §11; [0089](../decisions/0089-the-auth-host-and-instance-logins.md) §2, §5, §9; [0092](../decisions/0092-following-recent-changes.md) §10; [0100](../decisions/0100-email-addresses-and-verification-codes.md) §8; [0111](../decisions/0111-creating-a-tenant-by-request.md) §5; [0119](../decisions/0119-the-shared-cache-in-valkey.md) A4; [0119](../decisions/0119-the-shared-cache-in-valkey.md) A7; [0122](../decisions/0122-credential-registries.md) §4.*

Beside the `private` tables of [0021](../decisions/0021-notifications.md) §3: `private.tenant_invitation` (tenant, actor key, code hash, created, expires, created by, used), one per owner account whose tenant request named no login, the code's SHA-256 only, unique ([08](08-tenants-and-instances.md) §1.4; [0111](../decisions/0111-creating-a-tenant-by-request.md) A2); `private.fediverse_handle` (actor key, handle, actor IRI, inbox IRI, verified, broken, added), `private.email` (login, address, address key, verified, primary, added, code HMAC, code expiry, wrong entries, code sent, and undeliverable with its reason, `bounce` or `complaint`, after a webhook reported one; [0100](../decisions/0100-email-addresses-and-verification-codes.md) A2), unique on (login, address key) with at most one primary per login and, among verified rows, unique on address key across the instance, keyed by login and not by actor, "never leaves" with the login ([07](07-actors-and-accounts.md) §2.9, §8.3; [0100](../decisions/0100-email-addresses-and-verification-codes.md) §8), `private.ap_key` (tenant, key ID, private key, public key, created) and `private.ap_follower` (the notifier's followers: actor IRI, accepted). The last two are keyed by actor, the notifier being one actor among the opted-in ones, and are read by `triplespace-federation` ([0022](../decisions/0022-federation.md) §10, §13); under [0022](../decisions/0022-federation.md) §10 they become per-actor (`actor_key` beside the notifier's tenant row). The delivery queue for email and fediverse messages is one `ops` table, `ops.delivery` (kind, stream, recipient, sender and its display name, subject, body, `Message-ID`, enqueued, next attempt, attempts, last error, failed, expires), with attempts, next attempt, last error and expiry per item; an email row holds its rendered message and is deleted once the transport accepts it, and a permanent failure sets `failed` and keeps the row with its error until it expires ([16](16-logs-feeds-and-notifications.md) §5.7; [0100](../decisions/0100-email-addresses-and-verification-codes.md) §8). Outbound requests go through the same egress path as live upstream fetches ([0012](../decisions/0012-api-requirements.md) §6); requests an actor initiates, fediverse handle registrations, are rate-limited in the `notify` class, and email verification codes by the limits of [07](07-actors-and-accounts.md) §2.9 ([0024](../decisions/0024-subsidiary-accounts.md) §5). The `notifications.fediverse_domains` allow and deny lists are site configuration. [0022](../decisions/0022-federation.md) §10 uses the `ops` delivery queue of [0021](../decisions/0021-notifications.md) §8, unchanged.

**`private.api_key`** as [0024](../decisions/0024-subsidiary-accounts.md) §4 describes: `(actor_key, key_id, label, hash, grants text[], ip_ranges cidr[], created, expires, last_used, revoked_at)`, unique on `(actor_key, label)`. Read by `triplespace-accounts` only; sessions in Valkey carry `key_id` so revocation can find them. `docs/registry/grants.toml` lists the grants of 0024 §4 and the permissions each covers; `scatter-actors` embeds it ([0024](../decisions/0024-subsidiary-accounts.md) §10).

**OAuth** ([0025](../decisions/0025-oauth-server.md) §8). Consumers are `config` records and project into `view.registry` like every other setting. `private.oauth_consumer` `(slug, secret_hash, created, rotated_at)` holds confidential clients' secrets. `private.oauth_token` `(actor_key, token_id, consumer_slug, grants text[], refresh_hash, access_hash, issued, access_expires, refresh_expires, last_used, revoked_at)`, unique on `(actor_key, consumer_slug)`, is read and written by `triplespace-accounts`, which stores tokens as it stores keys; `triplespace-oauth` ([0025](../decisions/0025-oauth-server.md) §11) speaks the protocol and calls it, so the set of crates that read `private` is unchanged. `last_used` is written at most once a minute per token, as for keys. Authorization codes and device codes are Valkey keys, `oauth:code:{hash}` and `oauth:device:{hash}`, with the ten-minute TTL as their expiry; they are never rows. An instance without a shared cache, or whose Valkey does not answer (§9.8), holds them, with the request handles of [0025](../decisions/0025-oauth-server.md) §9, in `private` through `triplespace-accounts`, as it holds sessions, and a read looks in Valkey and, on a miss, in `private`, so that any replica of an API pool can finish a flow another began ([0057](../decisions/0057-web-tier.md) §13). Sessions opened with a token carry `token_id` beside 0024's `key_id`. The `oauth:{slug}` tag is in the attestation part of each record it applies to ([0030](../decisions/0030-edit-filters.md) §11); no table is added for it. Nothing here enters a header ([0006](../decisions/0006-log-integrity-and-erasure.md) §3): a token, a consumer and a grant are operational state, and the attestation names the subsidiary only.

**Preferences** ([0027](../decisions/0027-preferences-and-portability.md) §8). `private.preference (actor_key, key, value jsonb, updated, PRIMARY KEY (actor_key, key))`. `private.notification_pref` is dropped ([0021](../decisions/0021-notifications.md) §3). `ops` gains the export-job rows for large bundles. Every `private` table carries its portability class ([0027](../decisions/0027-preferences-and-portability.md) §2) in the schema definition. The private extract is not a table; it is produced at move time and destroyed on completion.

**Edit-filter hits.** The abuse-handling store gains a row per hit `(hit partition, hit offset, ip, expires)`, in `private`, under the store's retention ([0030](../decisions/0030-edit-filters.md) §11).

**External identity** ([0088](../decisions/0088-external-identity-providers.md) §3, §5, §7; [07](07-actors-and-accounts.md) §2.7). `private.oauth_client (issuer, client_id, secret, callback, created, updated)`, primary key `issuer`, one consumer per issuer for the whole instance ([0089](../decisions/0089-the-auth-host-and-instance-logins.md) §10), the secret sealed under the instance sealing key, "never leaves" under [0027](../decisions/0027-preferences-and-portability.md) §2. `private.oauth_flow (state_hash, tenant, session, issuer, purpose, verifier, name, returnto, door, outcome jsonb, expires)`, whose `purpose` is `login`, `create`, `link` (a sign-in method) or `account-link` (a public link, [07](07-actors-and-accounts.md) §3.1), a login flow's ten-minute handle where there is no shared cache or it does not answer (`oauthc:{state hash}` in Valkey otherwise, the flow as JSON with the ten minutes as its TTL), swept as sessions are. A flow is read from Valkey and, on a miss, from this table, and is changed where it is kept; a session's pending identity is found in Valkey through `oauthc:pending:{tenant}:{session}`, whose value is the flow's state hash, and keeping a new one drops the flow it named before ([0119](../decisions/0119-the-shared-cache-in-valkey.md) A4). `private.binding (tenant, issuer, subject, holder, partition, offset, added, last_used, username, name)`, unique on `(tenant, issuer, subject)`: the index of bindings, whose truth is the binding records, of a login's external identities (empty tenant, the login as holder, records in `logins`) and of each tenant or farm account's binding to its login (issuer `login`, records in `accounts`); a password binding's index is `private.password`. All three are read and written by `triplespace-accounts` only.

**Upstream logins** ([0092](../decisions/0092-following-recent-changes.md) §10). `private.upstream_login (tenant, kind, name, username, secret, created, updated)`, keyed as `ops.repo_cursor` is, one optional bot password per follower; the secret sealed under the instance sealing key, "never leaves" under [0027](../decisions/0027-preferences-and-portability.md) §2.

**Instance logins** ([0089](../decisions/0089-the-auth-host-and-instance-logins.md) §2, §5; [07](07-actors-and-accounts.md) §2.8). `private.login (id, name, name_key, created, last_used, partition, offset)`, unique on `name_key`, the index of the `logins` partition's login records, with an instance sequence for `id`; "never leaves" under [0027](../decisions/0027-preferences-and-portability.md) §2. `private.password` is keyed by login; until `logins migrate` has moved every row, a row may instead carry the `actor_key` it was keyed by before, one or the other ([0089](../decisions/0089-the-auth-host-and-instance-logins.md) A3); the column is dropped once no row carries it (0089 A7). `private.binding`'s holder column is `holder`: `login:{n}` for a login's external identity, an actor key for an account's binding to its login ([07](07-actors-and-accounts.md) §2.7). `private.auth_request (handle_hash, tenant, state, challenge, purpose, expires)` holds a tenant's request at the auth host's `/auth/authorize` while the person authenticates, and `private.auth_code (code_hash, login, method, subject, username, tenant, challenge, central, authenticated, expires)` a login code for 60 seconds, each where there is no shared cache or it does not answer (`authr:` and `authc:` in Valkey otherwise; a read looks in Valkey and, on a miss, in the table, §9.8), swept as sessions are. `private.session` gains `login` and `central`, the login a session holds and, for a tenant session, the central session it came from.

**Rate-limit configuration** is the `site` config records of [0024](../decisions/0024-subsidiary-accounts.md) §5, projected into `view.registry` like every setting; counters are Valkey keys, never rows ([0024](../decisions/0024-subsidiary-accounts.md) §10).

## 5. The table catalogue

*Sources: [0013](../decisions/0013-postgres-storage.md) §2, §5.1, §5.2, §5.3, §5.4, §5.5, §5.6, §7; [0116](../decisions/0116-inverse-properties.md) §6; [0014](../decisions/0014-caches-and-search.md) §8; [0016](../decisions/0016-permissions-and-access-control.md) §3; [0019](../decisions/0019-discussions.md) §11; [0021](../decisions/0021-notifications.md) §8; [0022](../decisions/0022-federation.md) §10; [0023](../decisions/0023-moderation.md) §10; [0024](../decisions/0024-subsidiary-accounts.md) §10; [0025](../decisions/0025-oauth-server.md) §8; [0026](../decisions/0026-sitelinks.md) §6; [0027](../decisions/0027-preferences-and-portability.md) §8; [0028](../decisions/0028-tenancy-policy.md) §12; [0030](../decisions/0030-edit-filters.md) §11; [0031](../decisions/0031-property-constraints.md) §5; [0032](../decisions/0032-sparql-update-stream.md) §3; [0033](../decisions/0033-backend-stack.md) §4; [0038](../decisions/0038-page-metadata-and-categories.md) §10; [0039](../decisions/0039-files-and-media.md) §20; [0047](../decisions/0047-special-pages.md) §13; [0049](../decisions/0049-boards.md) §12; [0051](../decisions/0051-page-redirects.md) §5; [0052](../decisions/0052-page-repositories-and-title-inheritance.md) §8; [0053](../decisions/0053-mirrored-pages.md) §8; [0054](../decisions/0054-forking-a-mirrored-page.md) §10; [0056](../decisions/0056-security-model.md) §14; [0058](../decisions/0058-packed-record-storage.md) §2; [0060](../decisions/0060-scopes.md) §10; [0061](../decisions/0061-sprints-and-tasks.md) §11; [0065](../decisions/0065-mediainfo-captions-and-commons.md) §4; [0066](../decisions/0066-lexemes.md) §5; [0069](../decisions/0069-synchronized-talk-pages.md) §10; [0070](../decisions/0070-shallow-entity-mirroring.md) §10; [0071](../decisions/0071-derived-statements-from-mirrored-pages.md) §12; [0074](../decisions/0074-publishing-a-scope-to-an-external-wiki.md) §8; [0076](../decisions/0076-dataset-publication.md) §6; [0082](../decisions/0082-source-form-and-the-shared-view.md) §1, §5, §5.1, §6; [0083](../decisions/0083-write-path-in-three-tiers.md) §2, §3, §4, §6, §7, A11; [0087](../decisions/0087-account-registration-and-challenges.md) §3, §6; [0100](../decisions/0100-email-addresses-and-verification-codes.md) §8; [0014](../decisions/0014-caches-and-search.md) A39.*

Each table is specified where it is listed; this table is the index, so that the schema has one map. The first rows are the tables [0013](../decisions/0013-postgres-storage.md) itself defines (§2 and §4 of this chapter); the rest are the rows of [0013](../decisions/0013-postgres-storage.md) §5.6, in its order, with the rows that the "Storage" sections of later ADRs add and that 0013 §5.6 does not list marked in the last column.

| Schema | Table | Serves | Specified in | In 0013 §5.6 |
|---|---|---|---|---|
| `log` | `partition`, `record`, `merkle_node`, `checkpoint`, `segment_manifest` | Partitions, records, Merkle nodes, checkpoints, manifests | [0013](../decisions/0013-postgres-storage.md) §2 | 0013's own |
| `view` | `entity`, `entity_source` | The composed view, in source form, and the version cursor per graph; `tenant` on both; `policy`, `composed_from`, `(tenant, page_id)` unique, and the `revision_counts` counter on `entity`; `seen_job` on `entity_source` | [0013](../decisions/0013-postgres-storage.md) §5.1; [0082](../decisions/0082-source-form-and-the-shared-view.md) §1, §5; [0083](../decisions/0083-write-path-in-three-tiers.md) §2 | 0013's own |
| `view` | `graph_state`, `entity_revision` | The current state of every delta graph per key, written in tier 1; the local-graph state after every local revision | [0083](../decisions/0083-write-path-in-three-tiers.md) §4 | **No** |
| `view` | `entity_history` | A mirrored entity's history: one row per mirror record and per upstream log event of every cluster member, written by composition | [0013](../decisions/0013-postgres-storage.md) §5; the SQL is in §4.2 | **No** |
| `view` | `term`, `sitelink`, `identifier`, `match_key`, `entity_ref` | Terms (local, overlaid, and mirrored in the instance's languages), sitelinks, normalized identifiers, match keys, the reverse index with its counter (`entity_ref_count`, `entity_ref_delta`) | [0013](../decisions/0013-postgres-storage.md) §5.2; [0082](../decisions/0082-source-form-and-the-shared-view.md) §6 | 0013's own |
| `view` | `statement_assertion`, `correction`, `record_statement`, `cluster`, `cluster_member`, `link`, `different_from`, `property_link` | Statement provenance, corrections, value history, clusters and links; `tenant` on the cluster tables, `(tenant, entity_id)` unique on `cluster_member` | [0013](../decisions/0013-postgres-storage.md) §5.3; [0082](../decisions/0082-source-form-and-the-shared-view.md) §5.1 | 0013's own |
| `view` | `keyed_surrogate`, `keyed_map`, `page`, `page_link`, `actor`, `account_link`, `group`, `membership`, `block`, `acl` | Keyed types, pages and links, actors, permissions; `from_render` on `page_link` | [0013](../decisions/0013-postgres-storage.md) §5.4; [0083](../decisions/0083-write-path-in-three-tiers.md) §6 | 0013's own |
| `view` | `activity`, `job`, `job_reject`, `registry` | Activity, jobs, configuration | [0013](../decisions/0013-postgres-storage.md) §5.5 | 0013's own |
| `ops` | `projection_state`, `projection_work`, `composition_failure` | Projection positions (`applied_offset` the contiguous prefix); the queued work that is the unit of truth for lag; the partitions whose composition has stopped at a record (§6.2) | [0013](../decisions/0013-postgres-storage.md) §7; [0083](../decisions/0083-write-path-in-three-tiers.md) §6, A11 | 0013's own |
| `view` | `upstream_revision`, with `tenant`; admits page subjects | Backfilled and observed upstream revisions; the stored half of the upstream-edits fold; seeded revisions of forked pages. Not built: no migration creates it ([01](01-log-and-records.md) §2.6) | [0015](../decisions/0015-record-format-and-partition-registry.md) §4; [0054](../decisions/0054-forking-a-mirrored-page.md) §10 | Yes |
| `view` | `group`, `membership`, `acl`, `block`; `groups text[]` on `actor` | Permissions, ACLs by target and enclosure, blocks | [0016](../decisions/0016-permissions-and-access-control.md) §9; the SQL is in §4.5 | Yes |
| `view` | `thread`, `post`, `talk_page`; rows in `page` for threads and talk pages | Threads, posts and composite talk pages | [0019](../decisions/0019-discussions.md) §11 | Yes |
| `view` | `mirror_hold` | The keys of each mirror partition that an operator's takedown holds, with the `hold` record | [0013](../decisions/0013-postgres-storage.md) A124 | Yes |
| `view` | `talk_page_thread` | Each thread that has been on a talk page, with its newest record while there | [0019](../decisions/0019-discussions.md) A44 | Yes |
| `view` | `thread_attachment` | Every attachment of a thread, home or listing; `pinned` when it is pinned there | [0019](../decisions/0019-discussions.md) §11, [0049](../decisions/0049-boards.md) §12, [0069](../decisions/0069-synchronized-talk-pages.md) §10 | **No** |
| `private` | `watch`, `watch_token` | The watch set, its expiry and `seen`, the Atom token; the four auto-watch preferences | [0020](../decisions/0020-change-feeds.md) §3 | Yes |
| `private` | `inbox`, `inbox_state` | Notifications, seen and read state (the reason × channel matrix was `notification_pref`, now preferences) | [0021](../decisions/0021-notifications.md) §3, [0027](../decisions/0027-preferences-and-portability.md) §1 | Yes |
| `private` | `preference` | Every registered preference key, including the notification matrix, auto-watch flags and shape pins; each `private` table carries a portability class | [0027](../decisions/0027-preferences-and-portability.md) §1–2, §8 | Yes |
| `log`, `view` | Instance partitions `actors/{farm}`, `accounts/{farm}`, `log/{farm}`; farm accounts in `actor` with the instance (empty-string) tenant; the farm-wide name-registry index; `tenancy`, `template`, `provider-readers` in `registry` | Farm identity, global groups and blocks, templates | [0028](../decisions/0028-tenancy-policy.md) §12 | Yes |
| `view`, `private` | `filter`, `filter_hit`; a per-hit IP row in the abuse-handling store | Edit filters and their log | [0030](../decisions/0030-edit-filters.md) §11 | Yes |
| `view` | `constraint_violation`, `constraint_count`, `value_key` | Property-constraint violations, derived from the resolved view | [0031](../decisions/0031-property-constraints.md) §5 | Yes |
| `private` | `email`, `fediverse_handle`, `ap_key`, `ap_follower` | Contact details and their verification, email addresses by login ([07](07-actors-and-accounts.md) §2.9) and fediverse handles by actor; the notifier's key and followers and, since [0022](../decisions/0022-federation.md) §6, each opted-in actor's, keyed by actor | [0021](../decisions/0021-notifications.md) §5, §8, [0022](../decisions/0022-federation.md) §10; [0100](../decisions/0100-email-addresses-and-verification-codes.md) §8 | Yes |
| `private` | IP blocks | Blocks on addresses before a temporary account exists | [0016](../decisions/0016-permissions-and-access-control.md) §3 | Yes |
| `private` | `password` | `(login, hash, updated)` for the built-in `password` issuer, keyed by instance login ([0089](../decisions/0089-the-auth-host-and-instance-logins.md) §3); a portable-class-"re-established" table under 0027 §2 | [0007](../decisions/0007-actor-identity.md) A3 | Yes |
| `private` | `name_tombstone` | `(name_hmac PRIMARY KEY, released, issuer)`: a keyed hash, over the tenant and the lower-cased name, of every name a local account has released by rename or vanish, so that no name is ever reused, and the OAuth issuer whose username it was derived from, to which alone it yields under strict names ([0102](../decisions/0102-strict-names-from-the-provider.md) §3); holds no actor key and no plaintext, survives erasure by design, and is "never leaves" class under 0027 §2 | [0010](../decisions/0010-site-ui.md) A6, A53 | Yes |
| `view` | Moderation ACLs in `acl`; `entity.deleted`, `activity.patrolled`, `page.reserved`; `visibility`, `hidden` and `actor.status` derived from `record` and `actor` ACLs | Protection, deletion, hiding, suppression and patrolling | [0023](../decisions/0023-moderation.md) §10 | Yes |
| `private` | `api_key` | Subsidiary accounts' keys: label, hash, grants, IP ranges, expiry, last used | [0024](../decisions/0024-subsidiary-accounts.md) §4, §10 | Yes |
| `view` | `actor.operator`; status `retired`; `actor.editcount`, `actor.created_at` | The operator of a subsidiary account; the counts behind the implicit `autoconfirmed` group | [0024](../decisions/0024-subsidiary-accounts.md) §1, §2, §10 | Yes |
| `view` | `entity_source.provider_revid`, `entity_source.verified_at_size`; `actor` rows of kind `federated`; `federation-policy` in `registry` | Verified sync from another instance; fediverse surrogates and domain lists | [0022](../decisions/0022-federation.md) §10 | Yes |
| `private` | `oauth_token`, `oauth_consumer` | OAuth tokens as credentials of a subsidiary; confidential consumers' secrets. Authorization and device codes are Valkey keys, not rows | [0025](../decisions/0025-oauth-server.md) §8 | Yes |
| `view` | `consumer` and `consumer-policy` in `registry`; status `pending` on `actor` | Registered OAuth consumers; a subsidiary awaiting approval | [0025](../decisions/0025-oauth-server.md) §2–3, §8 | Yes |
| `ops` | The delivery queue | Email and fediverse deliveries with attempts and backoff; ActivityPub fan-out to followers | [0021](../decisions/0021-notifications.md) §8, [0022](../decisions/0022-federation.md) §7 | Yes |
| `ops` | Export jobs, filter-test jobs, constraint re-check jobs | Asynchronous work that is not a log job: a large user data bundle, a draft filter run over a period, a property-wide constraint re-check | [0027](../decisions/0027-preferences-and-portability.md) §3, [0030](../decisions/0030-edit-filters.md) §6, [0031](../decisions/0031-property-constraints.md) §2 | Yes |
| `view` | `sitelink`, rewritten | Sitelinks as normalized URLs keyed by host, with site aliases; only permitted links are rows | [0026](../decisions/0026-sitelinks.md) §6 (the SQL in §4.3 is the current form) | Yes |
| `view` | `view-pin` in `registry` | Tenant-wide shape pins | [0027](../decisions/0027-preferences-and-portability.md) §5 | Yes |
| `view` | `resolver` in `registry`; no table | Resolver namespaces read `identifier` and `sitelink` | [0029](../decisions/0029-resolver-namespaces.md) §3 | Yes |
| `view`, `ops` | `rdf_delta`; `ops.tenant_epoch` | The deleted and inserted triples of every change to a public graph, in one sequencer-assigned sequence, kept for a retention window and truncated by a rebuild; the SPARQL Update stream and the local quad store read it; the per-tenant epoch and rendering version | [0032](../decisions/0032-sparql-update-stream.md) §3; [0083](../decisions/0083-write-path-in-three-tiers.md) §7 | Yes |
| `view` | `schema_report` | A subject's conformance to an entity schema bound to a scope it is in: `conforms`, the reasons, `depth_limited`, the revisions checked; written after the scope projection, by the subject's write, a scope change, a schema revision or the recheck job | [0064](../decisions/0064-entityschema-and-validation.md) §5 | Yes |
| `view` | `term` rows with `entity_id` of the forms `M{page ID}` and `WDM{page ID}` | Captions: a File page's labels and descriptions, local and mirrored | [0065](../decisions/0065-mediainfo-captions-and-commons.md) §4 | Yes |
| `view` | `entity` rows for `WDM`; `file.mediainfo_id` | The foreign file's MediaInfo entity | [0065](../decisions/0065-mediainfo-captions-and-commons.md) §4 | **No** |
| `view` | `term` kinds 4 lemma, 5 representation, 6 gloss | Lexeme terms, with the part's ID as `entity_id` for representations and glosses | [0066](../decisions/0066-lexemes.md) §5 | Yes |
| `ops` | The cache epoch | An instance-wide counter carried in every L1 key, bumped by every projection rebuild (§9.4) | [0083](../decisions/0083-write-path-in-three-tiers.md) §6 | **No** |
| `ops` | `ap_inbox_seen` | Accepted inbound activity IDs for the replay window | [0022](../decisions/0022-federation.md) §8 | Yes |
| `ops` | `migration` | Each applied migration with a checksum | [0033](../decisions/0033-backend-stack.md) §4 | **No** |
| `view` | `page_statements`, `page_category`, `category`; page subjects (`M{page ID}` for File pages, the decimal page ID otherwise: the one key form of §4.4) in `statement_assertion`, `entity_ref` and `constraint_violation`; `from_render` on `page_category`. `page_category` and `category` run in step 2 of §6.1, page-statement resolution in step 4 | Page statements, asserted and projected; category membership and category info | [0038](../decisions/0038-page-metadata-and-categories.md) §10; [0083](../decisions/0083-write-path-in-three-tiers.md) §6 | Yes |
| `view`, `ops` | `file`, `file_version`, `blob`, `file_link`, `file_block`; `file-repo` in `registry`; `ops.upload_stash`, `ops.blob_delete` | Files and their versions, blob reference counts, file usage, takedown blocks, the upload stash and queued object deletions; the file projection runs in step 2 of §6.1. Blob destruction is an `ops` job that re-checks the live head under a lock with an idempotency key, never a projection step; adoption retirement is the same kind of job ([05](05-providers-and-ingest.md)) | [0039](../decisions/0039-files-and-media.md) §20; [0083](../decisions/0083-write-path-in-three-tiers.md) §6 | Yes |
| `view`, `ops` | `transclusion`, `render_state`; `ops.render_refresh` | What each render read, its epoch and expiry, and the refresh queue; written by the refresh job, not by replay | [0042](../decisions/0042-template-expansion-and-parsoid.md) §10 | Yes |
| `view` | `entity_usage` | Wikibase usage aspects per page and entity | [0043](../decisions/0043-lua-modules.md) §10 | Yes |
| `view` | `report_entry`, `report_state`, `site_stats`; `len`, `latest_at`, `revisions` and `random` on `page`; `last_active` on `actor` | Report pages, live or batch; site statistics; page and user reports | [0047](../decisions/0047-special-pages.md) §4, §13 | Yes |
| `view` | `redirect`; `is_redirect` on `page` | Page redirects and their targets, written in step 2 with `page` | [0051](../decisions/0051-page-redirects.md) §5 | Yes |
| `view` | `foreign_title` (instance scope) | The title index of a page repository, over which the title stack is computed | [0052](../decisions/0052-page-repositories-and-title-inheritance.md) §8, [0053](../decisions/0053-mirrored-pages.md) §3 | Yes |
| `view`, `ops` | `foreign_page` (instance scope); `ops.repo_cursor`, `ops.page_fetch` | The bundles the instance holds for repository pages, in `proxy` mode the L1 cache's index and in `mirror` mode the projection of `pages/{repo}`; the event cursor and fetch queue | [0053](../decisions/0053-mirrored-pages.md) §8 | Yes |
| `view`, `ops` | `fork`; page subjects in `upstream_revision`; `ops.fork` | Forks and their seeding state; seeded upstream revisions of forked pages; the fork job queue | [0054](../decisions/0054-forking-a-mirrored-page.md) §3, §10 | Yes |
| `view` | `page_prop`, with `from_render` | MediaWiki's page properties: `templatedata` and `defaultsort` in step 2, the rest by the refresh job, each class with one writer | [0055](../decisions/0055-templatestyles-templatedata-and-page-properties.md) §6; [0083](../decisions/0083-write-path-in-three-tiers.md) §6 | Yes |
| `view`, `ops` | `set_member`; the partial index `acl_confidential` on `acl`; `live_statement_acls` on `tenant`; `ops.visibility_epoch`; the `tenant` and `set` target kinds and a `kind` (confidential or moderation) on `acl` | The sets a target is in; the hidden set that filters feed and log rows by principal at serve time; the cache purge epoch; the statement-ACL counter; the two kinds of `read` restriction | [0056](../decisions/0056-security-model.md) §14; [0083](../decisions/0083-write-path-in-three-tiers.md) §3 | Yes |
| `log`, `ops` | `storage` on `partition`; `codec` and `dict` on `record`; `fragment_domain`, `fragment`, `dict`; `ops.fragment_candidate` | Packed record storage: domains, fragments, dictionaries and sweep candidates | [0058](../decisions/0058-packed-record-storage.md) §2 | **No** |
| `view`, `ops` | `scope`, `scope_member`, `scope_trigger`; the refresh job in `ops` | Scopes and their membership; the compiled triggers a composition event is probed against | [0060](../decisions/0060-scopes.md) §5, §10; [0083](../decisions/0083-write-path-in-three-tiers.md) §3 | **No** |
| `view`, `ops` | `sprint`, `task`; the initial computation as an `ops` job | Sprints and tasks | [0061](../decisions/0061-sprints-and-tasks.md) §6, §11 | **No** |
| `view`, `ops` | `foreign_thread` (instance scope); `ops.upstream_post`; `pinned` on `thread_attachment` | Synchronized talk pages: foreign threads, the send queue, pinned threads | [0069](../decisions/0069-synchronized-talk-pages.md) §10 | **No** |
| `view`, `ops` | `term` rows of mirrored entities in the instance's `entities.term_languages` only, shallow or full; `ops.entity_fetch`; provider rows in `ops.repo_cursor` | Mirroring: the term budget, the fetch queue and the entity stream's cursor | [0070](../decisions/0070-shallow-entity-mirroring.md) §6, §10; [0082](../decisions/0082-source-form-and-the-shared-view.md) §6 | Yes |
| `view`, `ops` | `derivation`, `derivation_subject`; `ops.extraction`. `derivation` runs in step 2 of §6.1 | Derived statements: one row per page and extractor, the subject index resolution reads, and the extraction queue | [0071](../decisions/0071-derived-statements-from-mirrored-pages.md) §12 | Yes |
| `view` | `projected_statement`, `projection_rule`, `projection_link` | The statements projected between a tenant's entities through inverse properties, subproperties and transitive properties, one row each, keyed by target and indexed by source; the links of transitive properties, by both ends; both written by the composer in step 4 of §6.1 | [0116](../decisions/0116-inverse-properties.md) §6 | **No** |
| `ops`, `private` | `ops.publication_page`; `private.publication_credential` | Publications: the data pages written to another wiki and their state; the bot password a publication writes with | [0074](../decisions/0074-publishing-a-scope-to-an-external-wiki.md) §8 | Yes |
| `ops` | `dump` | Scope dumps and their manifests | [0076](../decisions/0076-dataset-publication.md) §6 | Yes |
| `view` | `page_text` | A `tsvector` column with a GIN index, for `list=search` without OpenSearch | [0014](../decisions/0014-caches-and-search.md) §8 | **No** |
| `private` | `account_request`, `challenge_spent`, `rate_event` | Account requests awaiting review: the chosen name and its case-folded key, the credential, the statement, the address key and, once decided, the decision, reviewer, time and reason, deleted 7 days after a rejection or when the request expires, "never leaves" class under 0027 §2; spent challenges `(mac, tenant, expires)` until they expire, and the `createaccount` and `badlogin` counts `(tenant, class, key, at)` until they leave their window, where there is no shared cache ([07](07-actors-and-accounts.md) §2.6, §6.3) | [0087](../decisions/0087-account-registration-and-challenges.md) §3, §4, §6 | **No** |
| `private` | `ip_block` | Blocks set by hand on addresses and ranges, a tenant's or the farm's: the range, what it removes, whether it holds for accounts too, who set it, why, when and until when, "never leaves" class under 0027 §2, reached only through functions in `ops` ([09](09-security-and-moderation.md) §3.5) | [0016](../decisions/0016-permissions-and-access-control.md) §3 | **No** |
| `private`, `view` | `private.autoblock`; `autoblock` on `view.block` | Autoblocks: the address key a blocked account wrote from, the account it follows, when it was set and when it lapses, "never leaves" class under 0027 §2, reached only through functions in `ops`; and whether a block says `autoblock` ([09](09-security-and-moderation.md) §3.5) | [0016](../decisions/0016-permissions-and-access-control.md) §3 | **No** |
| `private` | `oauth_client`, `oauth_flow`, `binding` | Login through external issuers: client credentials per issuer, the secret sealed; flow handles where there is no shared cache; the index of external bindings with when each was added and last used ([07](07-actors-and-accounts.md) §2.7) | [0088](../decisions/0088-external-identity-providers.md) §3, §5, §7 | **No** |
| `private` | `upstream_login` | An optional bot password per follower, for `apihighlimits` upstream; the secret sealed | [0092](../decisions/0092-following-recent-changes.md) §10 | **No** |
| `private` | `login`, `auth_request`, `auth_code`; `session` columns | Instance logins: the index of the `logins` partition; a tenant's pending request at the auth host and its login code where there is no shared cache; the login and central session a session records ([07](07-actors-and-accounts.md) §2.8) | [0089](../decisions/0089-the-auth-host-and-instance-logins.md) §2, §5 | **No** |

The rows marked **No** are the tables and columns that 0013 §5.6's map of the schema does not yet list.

**Two rules follow from the table.** Every `view` table belongs to a projection of a declared class under §6.1: **log-replayed** (rebuilt by replaying the log) or **view-derived** (rebuilt by a scan of the `view` tables it reads). Three things are pure functions of neither. On a tenant with `wikitext` pages, `transclusion`, `render_state`, `entity_usage`, and the render-owned rows (`from_render`) of the links, categories, page properties and file usage are written by the refresh job and rebuilt by re-rendering, not by replay; where a render read a foreign template repository or the clock, a rebuild can differ ([0042](../decisions/0042-template-expansion-and-parsoid.md) §10, [0055](../decisions/0055-templatestyles-templatedata-and-page-properties.md) §6). `view.foreign_page` in `proxy` mode indexes a cache rather than a log, and is the one `view` table that is a projection of nothing ([0053](../decisions/0053-mirrored-pages.md) §8). `view.rdf_delta` is stored, not recomputed: a rebuild truncates it (§4.11). A report configured as `batch` keeps a dated snapshot in `view.report_entry`: a rebuild empties it, and the next scheduled run fills it; projection-backed report rows are rebuilt with the tables they read ([0047](../decisions/0047-special-pages.md) §4.3). The `ops` queues are not projection targets and are never truncated by a rebuild. Nothing in `private` is: the watch set, inboxes and contact details survive on the strength of that schema's backups, and two things in it are not recoverable at all, `seen` on a watch and `read_at` on a notification ([0020](../decisions/0020-change-feeds.md) §3, [0021](../decisions/0021-notifications.md) §3). Each `private` table also carries a portability class in `triplespace-db`'s schema definition, from which the user data bundle and the private extract are generated ([0027](../decisions/0027-preferences-and-portability.md) §2).

## 6. Projections, synchrony and read-your-writes

*Sources: [0013](../decisions/0013-postgres-storage.md) §7; [0083](../decisions/0083-write-path-in-three-tiers.md) §1, §2, §3, §5, §6; [0119](../decisions/0119-the-shared-cache-in-valkey.md) A2.*

The write path has three tiers, and everything in `view` is written by one of them. **Tier 1** is the appending transaction: it records, and does only what is a function of the written record and the local graph. **Tier 2** is composition: the pure function that turns the graph states into an entity's fused body, run after commit. **Tier 3** is the consumers of composition: everything that is a function of a composed entity, each on its own queue, never in anyone's transaction. §6.1 names the projections of each tier and the order they replay in; §6.2 is the write path, tier by tier, and what read-your-writes means under it; §6.3 is replica routing.

**The record being applied is not decoded again.** The write path hands the projections the operation it has just encoded into a record's content (`IngestStore::encoded`), and a projection takes that rather than decoding the content it reads, and the record itself rather than reading it back by offset ([0013](../decisions/0013-postgres-storage.md) §7, A75). An operation encodes to one canonical form and decodes back to itself, which the ingest tests check on the records a sync appends.

**A sync writes its units as blocks.** A sync takes its items a unit of `batch` at a time, each unit its own transaction ([0013](../decisions/0013-postgres-storage.md) §7, A76). Within a unit, each run of consecutive items a block can take is a block (A92): items whose subjects are their own keys, each named once in the run, and which read and write nothing but their subject's records, so not a state mapped from another upstream ID, a state whose upstream item owned a key before the job, a keyed subject or a clearing deletion. A block is read once (cursors, the records at them, the revisions their keys claimed, page IDs), decided item by item in memory as the item-by-item path decides, appended together and projected over the block by the set-based path a bootstrap load uses (§6.2; [05](05-providers-and-ingest.md) §3.8). An item no block takes is taken by itself where it comes in the unit, after everything before it is written, and so is a run of one; a provider that maps keys has its other items written in blocks all the same. Both write the same records, offsets, page IDs and revision IDs. A snapshot sweep writes its tombstones and clearing `put`s the same way (A86): in the order it lists them, each run of up to `batch` operations whose subjects are their own keys is a block, a keyed entity's clearing `put` is written by itself in its place, and the whole sweep stays in the transaction that finishes the job. The block write is one function for every graph (`write_many`; A87), of which a sync's block is one case: each record has its own request (its author, comment and any revision ID it brings), a tenant's `local` or `pages` record takes that revision ID or the tenant's next, a key without a page ID takes what its first record brings or the sequence's next and keeps it for the block, and a caller-encoded record goes in as an operation does; the IDs are those of writing one record at a time. A key may come more than once: the records are appended together and the projections run over the block's stretches, one after another (A89). A stretch ends before a record whose key it already holds, unless every synchronous projection that accepts the record says the key may repeat (`Projection::repeats_in_block`; the default is no): applied over a block, a projection finds the earlier projections' rows at the key's last record, so one that reads them answers only for the records it leaves the same rows for. Of the projections that take a tenant's change sets and pages, only the entity projection reads another's rows; it lets a local entity's key repeat when the key's records in the block were appended at one time, the first is a whole state (a `create`, or an `adopt` with a state) and the rest are whole states or `add`s, since `resolved_version` only needs to be new ([0119](../decisions/0119-the-shared-cache-in-valkey.md) A2) and `first_seen` is the earliest time its records carry. The others let every such key repeat. A block makes no base-offset check, so an interactive write is written by itself. An adoption writes each unit's revisions this way (A88): each is decided as it arrives and queued, entity revisions and page revisions in blocks of their own, and the queue is written when the unit ends, when the other kind begins, or when the resume check has to read a record that waits in it. A tenant's NDJSON batch writes its operations this way too, 200 at a time (A90): consecutive operations for one graph are a block; an atomic batch writes its blocks in its one transaction; a streamed batch commits a block at a time, and a block in which a write fails is rolled back and written again one operation at a time, each in its own transaction, so that the operation that fails is rejected with its line and the rest land. An interrupted streamed batch has therefore landed whole blocks, and a failed block leaves a gap of its size in the tenant's revision and page IDs. An import writes each page's revisions, and the restoring edit after them, as one block (A91); a page is still its own transaction, and pages are not batched together. No more than four records are written one at a time, by the functions an interactive write uses, since a block's own cost (its lookups, two `COPY`s) is repaid only past a handful. Inside a block, the projections that take a tenant's change sets (revision state, entity source, entity, activity) apply its records a key at a time, the keys together (A93): the rows a record gives are its key's alone, so a key's records are applied in order while the statements of up to thirty-two keys are sent without each waiting for the answer to the one before, which the driver pipelines on the one connection; the rows are those of applying the records in order. Where a block allows it, three of them write a table at a time instead (A95): revision state reads the block's states in one statement, folds each key's records onto its state in memory and writes the states and the revisions' rows in one statement each (a block that names a revision ID twice goes a key at a time); entity source writes each entity the cursor its last record leaves, in one statement, when no record of the block removes a cursor; and the entity projection, for a tenant's `local` block, takes the entities whose one source is that graph (a local ID that nothing mirrors or overlays, whose state the block's last record of it left and which resolves to something), resolves them in memory from the states revision state has just written, and writes `view.entity` in one upsert and their terms and identifiers in one delete and one insert each, leaving every other entity to the key-at-a-time path. A key that repeats where its rows cannot differ (A89) has its entity rows resolved once, as the key stands after its last record, drawing one `resolved_version` for them all. A shared partition's records, which reach every tenant's overlay, and a `convert`, which names two entities, are applied one record at a time. The page projection applies a block's records in order, pages never together, since a page's record reaches the redirects that name its title; but a run of consecutive revisions of one page, a `create` and the `edit`s after it or `edit`s alone, it applies as one (A94): the page's row as the last revision leaves it, every revision's text in one statement, and the redirect, links and categories of the last text, indexed once. The report keys it queues are then the page's title and the links and categories the run removes or leaves, at the run's last offset; one that came and went inside the run changes no report and is not queued. A run with a `move` or an erased record, and one the page's row does not take from its first `edit` (records applied again), goes one record at a time. What needs no database runs on every core (A77): a JSON dump of a provider with no key map is parsed and adapted on worker threads and handed over in dump order, and within a block each state's reconciliation, the decoding of its previous record, its decision and the encoding and hashing of its record are spread over the threads, while the unit's reads, append and projections stay on its connection.

### 6.1 Projections, their tiers and their order

*Sources: [0013](../decisions/0013-postgres-storage.md) §7, A116; [0019](../decisions/0019-discussions.md) §11; [0023](../decisions/0023-moderation.md) §10; [0030](../decisions/0030-edit-filters.md) §11; [0031](../decisions/0031-property-constraints.md) §5; [0038](../decisions/0038-page-metadata-and-categories.md) §10; [0039](../decisions/0039-files-and-media.md) §20; [0047](../decisions/0047-special-pages.md) §13; [0051](../decisions/0051-page-redirects.md) §5; [0060](../decisions/0060-scopes.md) §10; [0066](../decisions/0066-lexemes.md) §5; [0071](../decisions/0071-derived-statements-from-mirrored-pages.md) §12; [0083](../decisions/0083-write-path-in-three-tiers.md) §2, §3, §6, A8, A11; [0116](../decisions/0116-inverse-properties.md) §6.*

Every table in `view` belongs to a named projection, and **every projection declares its class.** A *log-replayed* projection is a function of the log and is rebuilt by replaying it from offset 0. A *view-derived* projection (reports, constraints, `site_stats`, scopes, sprints and tasks, schema reports, entity usage) is populated by a scan of the named `view` tables it reads and never by a log replay; "rebuild projection P for tenant T from `view`" is a named operation. A projection added after a mirror exists is view-derived or it does not exist, since bringing a new projection up by replaying a mirror partition would read the whole mirror to produce a few rows about local entities. The projection order is a partial order over the projections a build registers; `ops.projection_state (projection, partition, applied_offset)` has rows for those only, and `applied_offset` records the contiguous prefix each has applied, with the records tier 1 applied inline entered as done. **`ops.projection_work` is the unit of truth for lag**: one row per projection, tenant, record and key of work not yet applied, and lag is what job pages and the entity page's identity line report ([0010](../decisions/0010-site-ui.md) §9).

**One worker applies every queue** ([0083](../decisions/0083-write-path-in-three-tiers.md) §6, A4). The fan-out a projection queues past the synchronous budget and the work of every tier-3 consumer that follows other projections' tables go through that one table and one generic worker (`scatter_projection::Worker`), which drives each consumer the same way, one tenant of one consumer per unit of work: it takes the tenant's lock for that consumer (a transaction-scoped advisory lock; another worker on the same tenant and consumer moves on rather than waits), leases the tenant's oldest items with `FOR UPDATE SKIP LOCKED`, hands the consumer the distinct keys in queueing order, and removes the items in the unit of work that applied them, so a worker that dies mid-batch leaves them queued and the next applies them again, which every consumer tolerates because its work is a recompute of the key, never an increment. A failed batch is rolled back and the attempt recorded on its items (`attempts`, `last_error`, `failed_at`); an item that has failed the attempt limit (five) is left out of every lease and counted as *failed* in the lag report, so one poisoned key stops neither its tenant's queue nor anyone else's. Several workers run as tasks of the serving process (`--workers`, two by default; `0` for a process that only serves) and share the tenants through the locks; a worker needs nothing the serving process has, so it can run as its own process: `triplespace worker run` is that process, the same loop over the same consumers, for an instance whose servers run with `--workers 0`. An operator reads the queues, and the partitions whose composition has stopped (§6.2), with `triplespace worker status`, lists the failed items with `worker parked`, puts them back in the queue with `worker retry` and removes them with `worker discard`, all of them or those of a consumer, a tenant or a key ([0083](../decisions/0083-write-path-in-three-tiers.md) A8). **The entity projection's fan-out is the first on the queue:** a record in a shared partition composes the shared row with the record, and the row of each tenant that overlays the entity is fan-out, composed inside the write's budget where it has one and by the worker otherwise, so a sync, which has none, leaves every overlay to the worker (A8). A read never applies queued work: a page shows the lag and the worker catches up behind it. The lag is reported per consumer and tenant — waiting, failed, and how long the oldest has waited — by `GET /version` (`queues`; [18](18-api.md) §3.2) and on the consumers' own pages, a report's state among them ([21](21-special-pages.md) §2.3).

**The three tiers.** Tier 1's projections are the ones the write path itself reads, and the two state tables: they are functions of the record alone and are written in the appending transaction. Tier 2 is composition and the tables that are functions of the composed body, written by the composer after commit. Tier 3 is every consumer of "entity X, tenant T, composed to version N", each with its own queue, rate and lag, reporting lag on its own pages, running in no one's transaction, and **off during bootstrap and bulk modes** until the operator turns it on. The log-replayed projections replay in this dependency order, and the tier each belongs to is marked:

1. **Tier 1.** `registry`, `keyed_surrogate`, `actor`, and `group`, `membership`, `acl`, `block` ([0016](../decisions/0016-permissions-and-access-control.md) §9, [0023](../decisions/0023-moderation.md) §10), and `filter` ([0030](../decisions/0030-edit-filters.md) §11), since the write path reads all of these; then `graph_state` and `entity_revision` (§4.2) and `activity` with `patrolled` ([0023](../decisions/0023-moderation.md) §6) and `filter_hit` ([0030](../decisions/0030-edit-filters.md) §11), one row each per written record;
2. **Tier 1 or 2 by kind.** `entity_source`, `keyed_map` ([0009](../decisions/0009-keyed-entity-types-and-domain.md) §9), `page`, `redirect` ([0051](../decisions/0051-page-redirects.md) §5), `page_prop`, `job`, `upstream_revision` ([0015](../decisions/0015-record-format-and-partition-registry.md) §4), `page_category` and `category` ([0038](../decisions/0038-page-metadata-and-categories.md) §10), `derivation` ([0071](../decisions/0071-derived-statements-from-mirrored-pages.md) §12), the thread tables ([0019](../decisions/0019-discussions.md) §11) and the file projection, after the ACL projection ([0039](../decisions/0039-files-and-media.md) §20): each is a function of one record's content (its latest text, its upload, its put) and is written for the written key in the after-commit slot of §6.2, for everything else by the worker;
3. **Tier 2.** `cluster` and `link`, the map composition reads;
4. **Tier 2.** `entity` (composition), and from the same pass `term` (lexeme terms included, [0066](../decisions/0066-lexemes.md) §5), `sitelink` with the denied-host filter ([0026](../decisions/0026-sitelinks.md) §6), `identifier`, `value_key`, `entity_ref`, `statement_assertion`, `correction`, `entity_history`, `projected_statement` and `projection_link` ([0116](../decisions/0116-inverse-properties.md) §6; §4.4) and page-statement resolution ([0038](../decisions/0038-page-metadata-and-categories.md) §10), each a function of the composed body and written by the composer;
5. **Tier 3.** `page_link`, `record_statement`, then `report` and `site_stats`, after `activity` and `page_link` ([0047](../decisions/0047-special-pages.md) §4.3, §13); and `fetch_queue`, which writes no `view` rows but queues the foreign entities a tenant's change set names in `ops.entity_fetch`, in the write's transaction ([0070](../decisions/0070-shallow-entity-mirroring.md) A10);
6. **Tier 3.** the addressing projection that fills inboxes ([0021](../decisions/0021-notifications.md) §1), which reads `activity` and writes to `private`; it is the one projection whose target is not `view`, and it runs under the notifier's role;
7. **Tier 3.** the remaining consumers: constraints ([0031](../decisions/0031-property-constraints.md) §2; §4.4), scopes through `view.scope_trigger`, then sprints and tasks, then schema validation ([0060](../decisions/0060-scopes.md) §5, [0061](../decisions/0061-sprints-and-tasks.md) §6, [0064](../decisions/0064-entityschema-and-validation.md) §5; §4.15), entity usage ([0043](../decisions/0043-lua-modules.md) §10), which checks `view.entity_usage` for the canonical ID and every cluster member by index before computing an aspect diff and does nothing while no page uses an entity, the ACL and visibility re-projection (§4.14), the RDF delta ([0032](../decisions/0032-sparql-update-stream.md) §2; §4.11, behind `updates.enabled`) and the search indexer (§11.3).

**One projection may own several tables.** The list above names tables; `term`, `identifier` and the rest of step 4 are written by the composer from the one composition pass, since each is a function of the composed state and splitting them would compose every subject several times. `ops.projection_state` has one row per projection, so their position is `entity`'s. The ACL projection runs in step 1 with the permission tables, since composition, terms, search and activity all read it, and it is applied in tier 1 so that a deletion is invisible the moment it commits ([0023](../decisions/0023-moderation.md) §10).

**No projection has side effects during replay.** `view.blob` is a pure count and byte destruction is an `ops` job (§4.9); proposal adoption writes `view.proposal.state` and enqueues the retirement, and a job appends the `remove` with the proposal thread and upstream revision as an idempotency key in its content part after checking the current composed state ([14](14-discussions.md)). A rebuild re-derives the tables and re-runs no job; the `ops` queues are not projection targets and are not truncated.

**Rebuild by swap, with a cache epoch.** A projection whose tables are large rebuilds into `view_next` and swaps, so the instance serves throughout. Every rebuild bumps an **instance-wide cache epoch**, carried in every L1 key (§9.4), so a key from before the rebuild never matches a body after it. `rdf_delta` is truncated rather than rebuilt (§4.11).

**Replay order.** A rebuild replays every partition, the instance's and every tenant's, as one sequence in the order the write path appended them: by `appended_at`, set once per appending transaction, then by partition in dependency order, then by offset ([0013](../decisions/0013-postgres-storage.md) A116). A record so meets the rows other partitions' records made as it did when written: a deletion in a tenant's `log` meets the page its `pages` made, and a tenant's edit over a mirrored entity meets the shared row as synced by then, while an upstream change after the edit fans out to the tenant's overlay (§6.2). The views a rebuild makes are therefore the views live composition made, history-dependent columns included: an overlay's `first_seen` is the shared row's, and its `resolved_version` counts the compositions live composition made. The dependency order breaks ties between records one transaction wrote to several partitions (a move over a redirect, [0051](../decisions/0051-page-redirects.md) §2; a keyed subject and its surrogate): the `config` partition, then the instance `log` (surrogates, instance jobs), then mirrors, then the instance's other partitions, then each tenant's; composition fails loudly on a keyed subject whose surrogate it cannot find ([0009](../decisions/0009-keyed-entity-types-and-domain.md) §7). The title index is rebuilt with `deleted` applied in a pre-pass over the ACL partition, so no replay order can hit the partial unique index of §4.5. Where the write path decided something from the state of another partition at the time (autopatrol from memberships, the operator of a transfer), the decision is in the record's attestation part and the projection reads it there (§4.6).

### 6.2 The write path: tier 1 records, tier 2 composes, tier 3 consumes

*Sources: [0013](../decisions/0013-postgres-storage.md) §7; [0030](../decisions/0030-edit-filters.md) §11; [0083](../decisions/0083-write-path-in-three-tiers.md) §1, §2, §3, §5, A9, A11; [0116](../decisions/0116-inverse-properties.md) §5; [0118](../decisions/0118-enforcement-below-the-handler.md) §5.*

**Tier 1: the appending transaction.** It does only what is a function of the written record and the local graph, in this order: authenticate the credential and resolve the actor and its effective permissions, including a key's or token's grants ([0024](../decisions/0024-subsidiary-accounts.md) §4, [0025](../decisions/0025-oauth-server.md) §3); rate limit; ACLs on the target and its enclosures, by the one authorize step of [09](09-security-and-moderation.md) §9.4, which reads them in this transaction and without which the append is refused ([0118](../decisions/0118-enforcement-below-the-handler.md) §5); edit filters ([0030](../decisions/0030-edit-filters.md) §1, §11; a refusal appends only the hit record); normalization of every ID to the internal form and, for a Wikibase write, the diff against the tenant's resolved view that drops unchanged content ([18](18-api.md)); the base check against the local graph ([0006](../decisions/0006-log-integrity-and-erasure.md) §8; a mirror advancing is never a conflict); ID allocation; the append; the written graph's new state into `view.graph_state` and, for a local revision, `view.entity_revision`; the activity row; the step-1 projections the write path reads; commit. **The partition lock of §2.1 covers exactly this**, and nothing composes inside it. Read-your-writes for the thing edited is then a matter of composing it.

**Tier 2: composition, after commit.** Composition is the pure function of §4.2, and it runs in four places. *After commit, for the written key*: the write response composes that one entity inline, with no fan-out and no lock held, and returns the body, so an editor who saves and reloads sees their edit, as on MediaWiki; the same slot writes the written page's own rows of step 2. *In the composition worker, for everything else*: the other members of a changed cluster, the overlays of tenants that hold one, the subjects a derivation names, the targets of the statements an entity projects onto others and the entities that reach it through a transitive property ([0116](../decisions/0116-inverse-properties.md) §5; [06](06-statements-and-properties.md) §7.5, §7.8), the entities a mirror block touched; work is keyed by entity and **coalesced**, so a mirror `put` and a local edit on one key in the same second compose once. *On miss, on the read path*: a read that finds `composed_from` behind the key's newest graph state composes now and stores the result, which is why a cold read immediately after a sync may pay one entity's composition rather than find a row; the worker racing ahead makes this rare. *Set-based in bootstrap and bulk modes*: one pass over the loaded states rather than one call per entity. A composed row is replaced only when its inputs are newer than `composed_from`, so the inline path and the worker cannot overwrite a newer result with an older one. **L1 is written by the composer after commit**, never by the write path before it (§9.3). The budgets `projections.sync_budget` and `projections.sync_time` bound the after-commit slot: the written key's own composition and rows always run there, and anything beyond them is the worker's. Inbound `maxlag` reports the larger of replica lag and the tenant's local-partition composition lag, so a bot throttles itself during a bulk load ([18](18-api.md)).

**The two transactions as built** ([0083](../decisions/0083-write-path-in-three-tiers.md) A9). A projection says whether it runs inside the appending transaction: those of steps 1 and 2 do (what the write path reads, the graph's state, the written entity's cursor, the page's own rows), and clusters, resolution and the activity row are **composed**. The server's stores compose after commit: when a unit of work that appended commits, the store composes each partition it appended to, in a unit of work of its own, before the commit returns, so a handler reads what it wrote. Composition takes a per-partition right (a transaction-scoped advisory lock), so one unit of work at a time composes a partition's records, in offset order, from where the composed projections stand to the head; a record another request appended and has not yet composed is composed by whoever holds the right first. A request that dies between its two transactions leaves its record uncomposed until the next write to the partition or the server's sweep, which looks every second for a partition whose composed projections are behind. A write that composes everything inline (a job's blocks, a command of `triplespace`) takes the same right and composes what is behind before its own records; a bootstrap load into an empty partition does not. A composition that fails does not fail the write, whose record is committed either way. **A projection that cannot apply a record stops its partition there** ([0083](../decisions/0083-write-path-in-three-tiers.md) A11): the record is never skipped, so the partition's later records wait behind it, in log order, and the views stay what a rebuild of the log would make of them; the cure is to fix the cause, after which the next composition applies everything behind it. What stopped is kept in `ops.composition_failure`, one row per partition: the projection, the record's offset, the latest error, the attempts that have failed on that record, when the first of them was, and when the sweep tries again. The failure is printed once, when it is first met on that record, not on every attempt; the sweep tries a stopped partition again after a backoff that doubles from a second to at most five minutes, goes on to the other partitions, in order, whatever one of them does, and deletes the row once composition has passed the record. A write to the stopped partition still tries it, and still succeeds. `GET /version` lists the stopped partitions under `stalled`, for the same tenants as `queues`, with the error for a holder of `ts-config` alone, since it can quote what a tenant holds; `triplespace worker status` prints them with the error. A write that composes inline (a job, a `triplespace` command) composes what is behind first, so it fails while its partition is stopped, and says why. A rebuild stops at the same record, naming it. The page projection, with its link extraction, and the activity row do not yet sit where this section puts them: the first is still inside the lock and the second is composed.

**Tier 3: consumers.** After each composed row commits, the composer emits "entity X, tenant T, composed to version N", and the consumers of §6.1 step 5–7 take it from their own queues. Constraint markers, scope membership, report entries, search documents and the RDF delta therefore follow composition by milliseconds for one entity and honestly, as reported lag, for a sync; none of them is ever "on reload". Each consumer reports its lag on its own pages and in `GET /version` ([18](18-api.md)).

**Three write modes.** *Interactive* is the path above, one record per transaction under the lock. *Bulk append into a live partition*, the mode a weekly re-sync, a `linked` → `all` widening or a stream job uses, takes the partition lock once per block of records, a block as bootstrap writes one ([05](05-providers-and-ingest.md) §3.8; [0083](../decisions/0083-write-path-in-three-tiers.md) A6), `COPY`s the block's records, folds the block's leaves into the tree from the in-memory frontier, writes the block's graph states and commits; tier 2 then composes the block set-based and `ops.projection_state` advances per block; the `put` skip of the version cursor is evaluated in bulk against `view.entity_source` before a block is written, so a re-sync's unchanged entities never reach the lock, and `stream` jobs are one transaction per block, not per entity. *Bootstrap* is for an empty partition ([05](05-providers-and-ingest.md) §3.8), and a provider added to a live instance is loaded that way and then **caught up**: composed against the existing `view`, with its tier-2 links into other providers' entities and the fusion of the clusters it joins queued for the composer. Bulk append and bootstrap are both "tier 1 in blocks, tier 2 set-based, tier 3 off until the operator turns it on".

**Tenant overlays.** Under §7 the shared rows are composed once, under the instance policy, and a tenant's rows only where its own graphs change the result. A record in a tenant partition therefore composes that tenant's overlay of the affected keys; a record in a shared partition composes the shared row and queues the overlays of every tenant that holds one for the key.

### 6.3 Replicas

*Sources: [0013](../decisions/0013-postgres-storage.md) §7.*

Reads may go to streaming replicas. After a write, the session records the commit's WAL position; a read is routed to a replica only when `pg_last_wal_replay_lsn()` on that replica has passed it, and to the primary otherwise; a server for which `pg_is_in_recovery()` is false is the primary whatever its replay position says, since a crash-recovered or promoted primary keeps a stale one. This is MediaWiki's ChronologyProtector, with the LSN in place of the binlog position.

## 7. Shared views and tenant overlays

*Sources: [0018](../decisions/0018-tenants.md) §6; [0013](../decisions/0013-postgres-storage.md) §5; [0082](../decisions/0082-source-form-and-the-shared-view.md) §5, §5.1, §5.2, §6; [0071](../decisions/0071-derived-statements-from-mirrored-pages.md) §12; [0116](../decisions/0116-inverse-properties.md) §6.*

Everything derived from shared source graphs alone is computed once, for the instance. Everything a tenant's own graphs change is an **overlay** keyed by tenant.

**Shared rows are computed under a named instance policy.** The shared row (`tenant = ''`) of every `view` table is composed under one policy record, the instance's `reconcile` record (`reconcile:default` in the instance `config`), which holds for shared rows the provider order among registry providers, the tier-2 link properties, the normalizer overrides, the role bindings the constraint checker and the adapters read (the `role` kind's instance-scope record), and the languages that populate shared `view.term` (§4.3). **A tenant narrows; it does not reorder.** A tenant's own `reconcile` record may hide a provider in its view and API (a filter on read), restrict its own display languages, and add link properties and ordering for the entity sources it declares ([05](05-providers-and-ingest.md) §6), whose graphs are read per tenant anyway; it may not reorder shared providers, change a shared normalizer or rebind a shared role, and a tenant-scope write that tries is refused with `ts-instance-policy` ([23](23-configuration-and-registry.md)). A tenant whose role bindings differed from the instance's would need an overlay row for everything the difference touches, which on a Wikidata mirror is everything; in practice a tenant on a farm does not rebind the constraint roles. **The shared row names the policy it was computed under**: `view.entity.policy` and the shared rows of its dependents carry the policy record's code. Only `default` exists; *resolution profiles*, a shared view computed once per distinct policy record with tenants bound to a profile and the operator deciding how many the instance affords, can be added later by adding records and rebuilding, with no change to the log.

- **Entities.** `view.entity` and its dependents carry the `tenant` column of §4.1. A row with the empty-string tenant is the shared row for a mirrored entity, composed from the shared graphs under the instance policy. A tenant that has local assertions about the entity, a cluster link touching it, a correction on it, a derivation naming it as subject (§4.12), or a statement projected onto it from another entity (§4.4; [0116](../decisions/0116-inverse-properties.md) §6) gets its own `(tenant, id)` row, composed from the shared graphs plus its own; a tenant with none reads the shared one. This is §4.2's "materialize only where it differs", applied per tenant, and because the stored graph is in source form the overlay holds only what the tenant asserted something about, never what references it. `view.term`, `view.identifier`, `view.entity_ref`, `view.statement_assertion`, `view.correction`, `view.graph_state` and `view.entity_source` follow the same rule; `view.page`, `view.activity`, `view.job` and the actor tables are per tenant outright.
- **The overlay-exclusion rule.** A read by primary key is one lookup with the viewer's tenant and one with `''`. **A read over shared rows by any key other than the entity excludes shared rows whose entity the viewer's tenant has overlaid**: `identifier` by `(property, value_key)`, `sitelink` by `url_key`, `entity_ref` by target, `term` by prefix. The overlay may have suppressed the statement the shared row came from, so the shared row cannot stand for the tenant; each of those tables carries an index that makes the anti-join one probe (§4.3).
- **Clusters.** Tier-2 and tier-3 links come from shared graphs under the instance policy and form the shared clusters (`tenant = ''`); tier-1 links are the tenant's own, and its `different-from` blocks are too, and they sit in the tenant's rows of the cluster tables beside the shared cluster (§4.4). A tenant's clusters are the shared clusters with its overlay applied, recomputed for the members its links touch ([0004](../decisions/0004-identity-clusters-and-equivalence.md) §2) and never for their referrers. A conflict is a conflict for the tenant that holds the links that cause it.
- **Search.** One shared `entities` index per provider, holding that provider's entities as the shared view has them, and one index per tenant holding the tenant's local entities and its overlay documents (§11.4). The overlay projection sets a **`tenant_overlaid`** term on the shared document naming the tenants that have overlaid the entity, and a tenant's query excludes shared documents that name it, so the tenant's document *replaces* the shared one in the index itself, with no post-query dedup to break paging and scoring, and a tenant that suppresses an entity from search is representable. Duplicating a provider's index per tenant is not an option at Wikidata scale, so the overlay is the only shape that works.
- **The quad store** holds one shared resolved graph, the instance's under `default`, plus small per-tenant overlay graphs holding the entities each tenant has overlaid; a tenant's dataset is the shared graph with its overlay shadowing ([02](02-graphs-rdf-and-query.md)). Forty tenants mirroring Wikidata share one copy of its resolved triples.
- **Caching.** Cache keys gain the tenant where the value is tenant-specific and omit it where it is shared, so a mirrored entity's JSON is cached once for every tenant that reads it unchanged (§9.4).

## 8. The blob store

*Sources: [0039](../decisions/0039-files-and-media.md) §3, A17, A20; [0033](../decisions/0033-backend-stack.md) §5, A32.*

**Bytes live in a blob store, addressed by SHA-256.** A substrate crate, `scatter-blob`, defines the store over a small backend trait of its own: put (replacing, or only if absent), a streamed write that takes its key only when it completes, copy-if-absent, whole, ranged and streamed reads, metadata, delete, and a listing under a prefix ([0039](../decisions/0039-files-and-media.md) A17). It implements the `fs` backend itself, on tokio's filesystem calls, and the `s3` backend implements the same trait when it is built, on a client not yet chosen that does not bring in `chrono`. The store was first built over the [`object_store`](https://crates.io/crates/object_store) crate (Apache Arrow), which was dropped when `chrono`, part of its public API, was declared unmaintained; the `fs` backend keeps the directory form `object_store` gave it, so a directory written by either is read by the other: each key segment percent-encoded with the same characters, writes made under a temporary `{path}#{n}` name that is never listed, and the directories a deletion empties removed. Two backends are supported and tested:

| Backend | What it is | When |
|---|---|---|
| `fs` *(default)* | A directory: local disk, a volume mounted into the container, or a mounted network filesystem | Every small instance. It keeps [0033](../decisions/0033-backend-stack.md) §1's deployment: the binary and Postgres, with no new service |
| `s3` | Any S3-compatible API, with endpoint, region, bucket, prefix and credentials | Larger instances, and any instance whose storage is object storage already |

The backend is **deployment configuration**, read from the server's configuration file or environment, not a `config` record ([0015](../decisions/0015-record-format-and-partition-registry.md) §3), because it holds credentials and can differ between a primary and its replicas. Everything else about files is in `config`. The client crates are in the table of §9.2.

**Layout.** Within a **scope** ([0039](../decisions/0039-files-and-media.md) §4), objects are keyed:

| Key | Holds |
|---|---|
| `{scope}/sha256/{h[0..2]}/{h[2..4]}/{h}` | Original bytes, `{h}` the lowercase hex SHA-256 |
| `{scope}/thumb/{h}/{transform}` | Thumbnails and other derived renderings ([0039](../decisions/0039-files-and-media.md) §6) |
| `{scope}/stash/{key}` | Uploads in progress and stashed uploads ([0039](../decisions/0039-files-and-media.md) §5) |
| `{scope}/cache/{repo}/{sha1}/…` | Bytes fetched from a proxied foreign repository ([0039](../decisions/0039-files-and-media.md) §11) |
| `{scope}/job/{id}/{name}` | What a job of the runner's wrote for its submitter to fetch: a queued export's file ([0039](../decisions/0039-files-and-media.md) A16; [0104](../decisions/0104-batches-and-the-job-runner.md) A9). Not content-addressed, written once, and removed by age |

Objects under `sha256/` are **immutable**: a key's bytes never change, and identical bytes have one key. So the store needs no locks, a move or rename touches no object, deduplication is free, and two servers writing the same file at once write the same bytes to the same key, which is harmless.

**Bytes first, then the record.** An upload streams into `stash/` while the server computes SHA-256 and SHA-1 and enforces the size limit, is validated ([0039](../decisions/0039-files-and-media.md) §5), and is copied to its `sha256/` key unless an object is already there. Only then is the `upload` record appended. A crash leaves at worst an unreferenced object, which the **orphan sweep** deletes after a grace period (`files.orphan_grace`, default 24 hours); it never leaves a record pointing at bytes that were never stored. The pipeline, `triplespace-files`, ends at the record's content part: the API crate appends the record, with the page's `create` on a first upload, in its own unit of work, as it appends a page edit ([0039](../decisions/0039-files-and-media.md) A20).

**Staging in `scatter-blob`** ([0039](../decisions/0039-files-and-media.md) A15). A streamed write whose caller names no stash key is staged under a store-generated key, `stash/tmp-{pid}-{nanos}-{n}`, which a crash leaves for the orphan sweep like any other. Committing a staged write is copy-if-absent to the `sha256/` key and then deletion of the stash object; a commit retried after the stash object is already gone succeeds when the address holds an object, so a crash between the two steps is retried harmlessly, and fails as not found only when neither exists. The `fs` backend creates its root directory if it is missing and removes a shard directory when its last object goes.

**What a network filesystem must provide.** The `fs` backend writes to a temporary name and renames it into place. A mounted filesystem must make that rename atomic within a directory, which NFS, SMB and local volumes do. A FUSE mount of an object store (s3fs, goofys, rclone) generally does not, and an instance on object storage should use the `s3` backend directly.

**The same store serves Scatterbase**, whose blobs are already content-addressed by SHA-256 ([0006](../decisions/0006-log-integrity-and-erasure.md) §2). `scatter-blob` is a substrate crate for that reason ([0039](../decisions/0039-files-and-media.md) §22).

## 9. Cache layers

*Sources: [0014](../decisions/0014-caches-and-search.md) §1, §2, §3, §4, §5; [0056](../decisions/0056-security-model.md) §7.*

### 9.1 Principles

*Sources: [0014](../decisions/0014-caches-and-search.md) §1; [0056](../decisions/0056-security-model.md) §7; [0119](../decisions/0119-the-shared-cache-in-valkey.md) §2.*

1. **Keys name versions, not things.** A cache entry is keyed by the entity, page or record *and* the version of the data it was computed from. A write creates a new version and a new key. Old entries become unreachable and expire; nothing is purged on an ordinary edit.
2. **Mutable state lives only in Postgres.** The one mutable question, "what is the current version of X?", is answered by `view.entity.resolved_version` and `view.page.latest_offset` (§4), cached briefly in-process and nowhere else.
3. **Shared caches hold the form computed for a visibility set, keyed by that set.** The visibility set of a target is the `read` restrictions enclosing it ([0056](../decisions/0056-security-model.md) §2); an entry computed under set *V* is served to any principal that satisfies *V*, so a private wiki of fifty members caches as well as a public one, and the **public form**, the response as an anonymous reader sees it with hidden fields removed and erased bodies absent, is the entry for the empty set. Only the empty set's entries reach L2 and the proxy. Administrators' moderation views, which include hidden fields and erased gaps' reasons ([0012](../decisions/0012-api-requirements.md) §8), bypass every shared layer, as do `/account` and `/auth`. Nothing from a `private` graph is ever cached outside the holder's session.
4. **Erasure purges; everything else expires.** Erasure, upstream hiding ([0011](../decisions/0011-logs.md) §5), and deletion and hiding by `read` ACL ([0023](../decisions/0023-moderation.md) §5) are the only events that reach into caches. Every entry also has a TTL ceiling, so a purge that is missed is bounded in time.
5. **A small instance runs with no shared cache and no search service.** The layers below are optional above the in-process cache; the code paths are the same, with the shared layer absent and the Postgres fallback (§11.6) in place. A shared layer that is configured and does not answer is treated as one that is absent until it answers again (§9.8).

### 9.2 Layers

*Sources: [0014](../decisions/0014-caches-and-search.md) §2, A40; [0033](../decisions/0033-backend-stack.md) §5, A32; [0039](../decisions/0039-files-and-media.md) A17; [0119](../decisions/0119-the-shared-cache-in-valkey.md) §1, §3.*

| Layer | Technology | Holds | Bounded by |
|---|---|---|---|
| **L0, in-process** | An in-memory LRU in each server process (`moka`) | Registries and role maps; property data types; the canonical ID of each cluster member; labels in the instance's hot languages; current versions of recently read entities and pages, and what each entity version's body was drawn from (§9.3); the additions of §12.2 | Size, and a TTL of seconds (five) for current versions |
| **L1, shared** | Valkey (Redis protocol) | §12.1: resolved entity JSON, term batches, rendered pages, provenance responses, structured diffs, suggestions, upstream fetches. Also rate-limit counters and sessions. | Per-key TTL ceilings (§12.1) |
| **L2, HTTP** | `ETag` and `Cache-Control` on anonymous responses, honoured by the reverse proxy and CDN in front of the instance | Whole responses | Short `s-maxage`, `stale-while-revalidate`, purge by tag on erasure |
| **L2, web tier** | The response cache of `triplespace-web`, in each process (`moka`) or in a Valkey its configuration names (§10.2) | Public API responses to the requests it sends without credentials | Revalidated with `If-None-Match` on every use, except responses whose `max-age` the API sets because no purge can change them, kept for up to 60 seconds; never purged, so it never holds what a purge or an erasure has changed beyond the next request |
| **Replicas** | Postgres streaming replicas | Everything in `view` | LSN routing (§6.3) |

L1 is the layer MediaWiki fills with memcached. Valkey is chosen over memcached for one reason: keys can be enumerated by prefix, so an erasure can delete every entry for an entity rather than rely on generation keys alone (§9.6). **Sessions are not in Valkey.** They live in Postgres, `private.session`, through `triplespace-accounts` ([0025](../decisions/0025-oauth-server.md) §8), whether or not a shared cache is configured: a session is durable and revocable with one statement, adding or removing Valkey moves nothing, and an outage or a flush logs no one out. Each request's lookup is one indexed read. A tenant session's central session is a column of its row, so logging out everywhere is one statement too ([07](07-actors-and-accounts.md) §2.4). That store is what 0013 §4's "sessions' secrets" in `private` refers to. OAuth tokens and bindings stay in Postgres `private` as well (§1.2).

**Connecting.** The server reaches L1 through the deployment settings `cache.valkey_url` (`redis://`, or `rediss://` for TLS), `cache.valkey_password_file` and `cache.valkey_ca_file`, read as the web tier's response cache reads its own (§10.2), with the same checks: in `production` mode a Valkey with no password file is refused unless its URL names a literal internal address, and one whose URL names no such address must be reached over TLS, its certificate verified against the system's roots or against the authority in `cache.valkey_ca_file` alone ([20](20-web-tier.md) §5.3 line 3). These checks read only configuration, and a failure stops the start; whether the Valkey answers does not (§9.8). `cache.valkey_timeout` (default 250 ms) bounds every command.

- **One endpoint.** A standalone Valkey, or a primary whose replicas serve failover behind one address. Cluster mode is not supported: a prefix deletion scans one keyspace, and a cluster would scatter an entity's keys over its nodes.
- **Shared Valkeys.** Several instances may share one Valkey by naming different logical databases in their URLs (`/1`, `/2`). The web tier's `web:` keys may share an instance's database, since no key of the server's begins `web:`.
- **Unset,** there is no L1, and the fallbacks of §9.8 hold throughout.

**Clients** ([0033](../decisions/0033-backend-stack.md) §5):

| Service | Client | Notes |
|---|---|---|
| In-process cache (L0) | `moka` | As 0014. |
| Valkey (L1) | `redis` (redis-rs) with its tokio connection manager | Works against Valkey unchanged. Prefix deletion for erasure (§9.6) uses `SCAN` + `UNLINK`. |
| OpenSearch | `reqwest` with typed request and response structs | The surface used (index, bulk, msearch, aliases, `version_type: external`) is small; a typed client module in `triplespace-search` is easier to keep current than the official client crate. |
| Blob storage | `scatter-blob`'s own backend trait; the `fs` backend on tokio's filesystem calls, the `s3` client not yet chosen ([0039](../decisions/0039-files-and-media.md) A17) | §8 |
| Thumbnails | `image` for raster formats, `resvg` for SVG, in `scatter-files` | [0039](../decisions/0039-files-and-media.md) §6 |

### 9.3 Versions and `ETag`

*Sources: [0014](../decisions/0014-caches-and-search.md) §3, A40, A42; [0082](../decisions/0082-source-form-and-the-shared-view.md) §3; [0083](../decisions/0083-write-path-in-three-tiers.md) §2; [0119](../decisions/0119-the-shared-cache-in-valkey.md) §5, A2.*

Every cacheable thing has one version number, and the key carries it.

| Thing | Version | Where it comes from |
|---|---|---|
| Resolved entity | `resolved_version` | Drawn from one instance-wide sequence, `view.resolved_version_seq`, by the composer once a composition, however many records a block folds into it, for a tenant's row and the shared view's alike, so a version never repeats for an entity, even one that goes and comes back; it grows by any amount, and no reader counts on consecutive values; including one caused by a change to another member of the entity's cluster (§4.2); never by a referrer's change |
| Document page | `latest_offset` | The page's newest record (§4.5) |
| Record-derived data: a diff, a change set, a proof | `(partition, offset)` | Immutable by construction |
| Label batch | The max `resolved_version` of the entities in the batch | Computed at lookup |
| Rendered page HTML | `latest_offset`, the render epoch, the renderer version ([0012](../decisions/0012-api-requirements.md) §4, `action=parse`), and the interface language | The epoch is bumped when anything the render read changes, and the entry's lifetime is capped by the render's `expires_at` ([0042](../decisions/0042-template-expansion-and-parsoid.md) §10) |

**`ETag` is the version.** An entity response's `ETag` is worked out from the versions it is drawn from, before it is built, so that `If-None-Match` naming it is answered `304` without building it ([0014](../decisions/0014-caches-and-search.md) A40). The version also appears in the JSON response body, so a client that has just written can wait for the version its write returned.

- **What it hashes,** for `wbgetentities`: the binary's build, the tenant and its base, every parameter of the request and its `Accept-Language`, the caller's groups, the tenant's L0 epoch (§12.2) and the frontier of its table of names; and for each ID, as given and as served, the versions of its rows in `view.entity`, the tenant's and the shared view's (`resolved_version`, `generation`, and the transaction that last wrote the row), whether the caller may read it and how it is restricted, from its chain as of the request (so a restriction that lapses changes it), and the clusters of the entities its values name, which decide how they are served ([04](04-entities-and-identifiers.md) §4.12). The rest of the body moves `resolved_version`: a member's when another member of its cluster changes, and a target's when what is projected onto it changes, once its queued composition has run (06 §7.5).
- **Where the versions come from.** A request with credentials reads them from Postgres, one indexed query for all its IDs, so an editor never gets a `304` for what they have just changed. One without reads them from L0, which holds them for five seconds, as a proxy holds the answer itself for a minute (§10.1); what an editor's request reads refreshes L0, and the process that writes an entity drops what its L0 holds of it.
- **Before and after.** What a version's values and holding graphs are is known once its body is built: L0 files them under the version, which never changes, and the next request reads them back. A version this process has not built yet is built and tagged.
- **Not tagged by version:** an answer with an ID `view.entity` has no row for (missing, a keyed ID no graph holds, a provider's alias), or with `ts-badges`, which draws on entities beyond those asked; these are tagged by their body. The other entity responses (`Special:EntityData`, the page bundle) are tagged by their body until they are moved.

**Read-your-writes** follows from §6.2. The write transaction commits; the composer composes the written entity after commit, takes its new version, writes the new resolved JSON into L1 and returns the body, so the response reports the version and the editor's next read hits. **L1 is written by the composer after commit, never by the write path before it**, so a rolled-back transaction leaves nothing in the cache. Replica routing by LSN covers the Postgres side.

**L1 holds the internal form, and the rewrite runs after the cache.** A cached entity body is in source form, once per entity version. The layer that rewrites entity IDs to the form the consumer prefers (`prefer`, [18](18-api.md); [04](04-entities-and-identifiers.md)) is applied to a hit on the way out, so there is one cache entry per version and not one per preference. The `ETag` is not shared: it names the body sent, so it hashes the preference with every other parameter, and a client holding one preference's form is never told it holds another's (0014 A42).

### 9.4 Key structure: generation, version, tenant and visibility

*Sources: [0014](../decisions/0014-caches-and-search.md) §4, §10; [0018](../decisions/0018-tenants.md) §6; [0056](../decisions/0056-security-model.md) §7; [0083](../decisions/0083-write-path-in-three-tiers.md) §6; [0119](../decisions/0119-the-shared-cache-in-valkey.md) §3, §6; [0119](../decisions/0119-the-shared-cache-in-valkey.md) A5; [0119](../decisions/0119-the-shared-cache-in-valkey.md) A6; [0119](../decisions/0119-the-shared-cache-in-valkey.md) A8; [0119](../decisions/0119-the-shared-cache-in-valkey.md) A9; [0127](../decisions/0127-one-cache-policy-for-every-response.md) §3, A6.*

The keys themselves are catalogued in §12.1, and every one is built by its family's builder from typed parts (§9.12). `{gen}` is the entity's or page's `generation` (§4.2, §4.5), which changes only on erasure or hiding (§9.6). `{ver}` is the version of §9.3.

**The cache epoch.** Every L1 key begins with the instance-wide **cache epoch**, `c{epoch}:`, a counter in `ops` that every projection rebuild bumps (§6.1), so a key written before a rebuild never matches a body after it, whatever its version says; §12.1 writes the keys without it. It starts from the clock, in microseconds since 1970 when the database is made, so a database made afresh beside a Valkey that kept running, whose versions start again from 1, never meets the keys of the one before it ([0119](../decisions/0119-the-shared-cache-in-valkey.md) A5). It is distinct from a tenant's visibility epoch below and from the stream epochs of §4.11.

**Tenant.** Keys gain a tenant component where the value is tenant-specific, and omit it where the value is shared, so a mirrored entity's JSON is cached once for every tenant that reads it unchanged ([0018](../decisions/0018-tenants.md) §6): a tenant reads it unchanged exactly when it has no row of its own for the entity (§7), and the shared entry is composed under the shared view, never under the tenant that missed first, whose clusters could otherwise reach it ([0119](../decisions/0119-the-shared-cache-in-valkey.md) A8).

**Visibility.** Every key whose value depends on what the viewer may read also carries a **`{vis}`** segment, written after `{gen}`: for a non-empty visibility set, a short hash of the sorted group names of the set together with the tenant's visibility epoch; for the empty set, the public form, **`-{epoch}`** on a tenant key, so that a public entry cached before a namespace restriction lapses with it, and plain `-` on a shared key, which carries no tenant epoch because a shared row is under no tenant's namespace. That is `e:`, `t:`, `prov:`, `p:`, `d:`, `sug:`, `css:`, `post:`, `th:`, `tp:`, `fi:`, `rf:`, `ld:`, `sc:` and `sp:`; `rl:`, `up:` and `fp:` (a repository bundle is public upstream content) do not carry it. §12.1 marks each key. **Only a `namespace` or `tenant` `read` ACL bumps the tenant epoch**, and every entry under the tenant lapses at once (§9.6); a `set` change bumps the generation of the members it touched instead, so adding one page to a confidential set does not cold the tenant's cache. The required privacy test is: an entry cached under the empty set before a namespace restriction is not served after it. A page's render carries the set of its own visibility, which by Rule 2 of [0056](../decisions/0056-security-model.md) §6 bounds every include.

**What an entry is computed for** ([0119](../decisions/0119-the-shared-cache-in-valkey.md) A9). An entry about one target is computed for its visibility set *V* by the set's reader: a principal holding `read` and reading in `*` and *V*'s groups and no other, the least of *V*'s readers, since passing more groups never hides more. It is kept only where that reader was refused nothing within the target, a post's text, author or editor, a listing or a thread; otherwise a reader satisfying *V* could see more than the entry holds, so the entry holds JSON `null`, which answers each reader for itself without asking the set's reader again, and a target restricted to nobody is not kept. A non-empty set's segment is `v` and 16 hex digits of the SHA-256 of the sorted group names with the epoch. An entry whose value holds what an ACL elsewhere hides, which bumps nothing its key names (a thread's listings, an imported post's author), takes the tenant's L0 epoch (§12.2), which moves on every ACL written on the tenant, in place of its visibility epoch: `th:` and `tp:`. Where the parts that hide are few and cheap to read, the entry is the public form's instead and they are taken out on every read, after the entry: `e:` (0119 A5) and `d:`, whose revision's hidden parts and hidden author are worked out per read. A list across many targets, `sug:`, has no one visibility set: its `{vis}` is the reader's index (09 §9.2), `-{epoch}` where nothing is hidden from the reader and otherwise `h` and a hash of the index, so readers with one index share an entry.

**Layout.** A key is written `c{epoch}:{tenant}:{key}`, where `{tenant}` is the tenant's slug for a tenant-specific value and empty for a shared one (`c7::e:Q42:…`), so one pattern finds an ID's keys across tenants. The keys of §12.3, which are not caches, carry neither the epoch nor this segment; those that are a tenant's name it themselves.

**Values.** A value is bytes: a one-byte format, then the body, compressed with zstd where it is over 1 KiB. A value whose format the reading process does not know is a miss, so a release that changes a format needs no flush. A body over 4 MiB after compression is not kept. Every write sets its key's TTL ceiling (§12.1); no key of the server's is written without one.

**Stampedes** are handled per process: concurrent requests for one missing key share one computation (single flight), and a short lock key in L1 keeps two servers from resolving the same entity at once. The request that computes takes `lock:{key}` (§12.3) for five seconds, looks once more for the entry in case another server wrote it in between, computes, writes it, and lets go; a server that finds the lock held looks for the entry at intervals doubling from 10 to 250 milliseconds while the lock lasts, and computes it itself if none has come by then. A computation that fails, or whose request goes away, is not shared: the next waiting request computes instead. The lock is taken on every miss of `e:`, not only a large entity's, since one more round trip is small beside a composition and the size is not known before it. Single flight holds whether Valkey answers or not; the lock is skipped while it does not (§9.8).

### 9.5 L0 additions and the fragment cache

*Sources: [0014](../decisions/0014-caches-and-search.md) §10; [0058](../decisions/0058-packed-record-storage.md) §11.*

Later ADRs add to L0 without adding a layer; the entries are all small and all invalidated by the record that changes them, and §12.2 lists them. The one with its own mechanics is the **fragment cache** of packed storage. Each process keeps an L0 LRU of fragments by `(domain, ref)`, holding their decompressed bytes, together with a set of refs known to be `shared` in the current epoch, which §3.4 uses to skip writes.

- **The known-shared set is dropped whenever the domain's `epoch` differs from the one it was built under.** Every append reads the epoch (§3.4 step 1), so a writer never relies on a ref that a sweep has since deleted.
- **The LRU drops a domain's entries on `NOTIFY ts_fragment`,** and on erasure that is the seventh erasure step of §9.6. Entries also expire after the L0 ceiling, which bounds a missed notification, as the TTL ceilings bound a missed purge.

### 9.6 Erasure, hiding and visibility changes reach every layer

*Sources: [0014](../decisions/0014-caches-and-search.md) §5, §10, A36, A37, A43, A50; [0056](../decisions/0056-security-model.md) §7; [0039](../decisions/0039-files-and-media.md) §20; [0058](../decisions/0058-packed-record-storage.md) §11; [0118](../decisions/0118-enforcement-below-the-handler.md) §8; [0119](../decisions/0119-the-shared-cache-in-valkey.md) §4; [0119](../decisions/0119-the-shared-cache-in-valkey.md) A5, A11, A13; [0126](../decisions/0126-every-store-says-how-erasure-and-hiding-reach-it.md) A4, A7; [0014](../decisions/0014-caches-and-search.md) A39, A48; [0032](../decisions/0032-sparql-update-stream.md) A23, A24; [0127](../decisions/0127-one-cache-policy-for-every-response.md) A5, A7, A8; [0127](../decisions/0127-one-cache-policy-for-every-response.md) A10.*

When an `erase` record is appended ([0006](../decisions/0006-log-integrity-and-erasure.md) §7), an upstream hiding is followed ([0011](../decisions/0011-logs.md) §5), or a `read` ACL deletes or hides something ([0023](../decisions/0023-moderation.md) §5), the projection that removes the derived data also:

1. **bumps `generation`** on every affected entity and page, so every existing key for them is unreachable at once. The bump is on the tenant's own rows: a shared row is bumped only by what is applied to the shared rows, never by one tenant's restriction, which would tell every tenant reading it that something about it was hidden (0014 A37);
2. **deletes the old keys** in L1 by prefix (`e:{id}:*`, `t:*:{id}:*`, `prov:{id}:*`, `p:{pageid}:*`, `d:{partition}:{offset}:*`), so the bytes leave memory rather than wait for the ceiling. The projection does not do this itself: L1 is a consumer of the purge queue of step 3, keeping its position in it as the purge hook does (`ops.purge_hook`, a row of its own, `valkey:l1`, which no hook's URL can name; [0119](../decisions/0119-the-shared-cache-in-valkey.md) A5). It maps each tag to its prefixes, under the current cache epoch and every tenant segment (§9.4): `entity:{id}` to the ID's `e:`, `t:` and `prov:` keys; `page:{id}` to every key of §12.1 that begins with the page's ID; `record:{partition}:{offset}` to the record's `d:` keys; `file:` and `blob:` to the file's `fi:` keys; and `suggest:{tenant}` to the tenant's `sug:` keys. A suggestion list's key names the reader's index and no entity, so nothing an erasure moves makes it unreachable: an erasure that reaches an entity queues `suggest:{tenant}` beside the entity's tag, once however many entities it reached, so that an erased label or alias is not suggested from L1 for the rest of the list's 60 seconds ([0119](../decisions/0119-the-shared-cache-in-valkey.md) A11). The erasure composes the entity in its own unit of work (§9.10), so the entity's terms are rewritten before the purge is read and one purge is enough: no list read after the erasure commits finds the erased label ([0119](../decisions/0119-the-shared-cache-in-valkey.md) A11, A13; [0126](../decisions/0126-every-store-says-how-erasure-and-hiding-reach-it.md) A4). A tenant's, a namespace's or a set's tag deletes nothing, since its visibility epoch has already made every entry under it unreachable. The consumer reads a batch of rows, scans the keyspace once for the whole batch (`SCAN` with `UNLINK`), and advances its position only when the scan has finished, so a Valkey that does not answer delays a deletion and loses none (§9.8);
3. **purges L2 by tag.** Every anonymous response carries a cache tag for each entity and page it is about (`Cache-Tag: entity:Q42, page:17`; label sources are not tagged, §10.3), and its tenant's, `tenant:{slug}` (§12.4; [0014](../decisions/0014-caches-and-search.md) A36); the purge names the tags. A proxy or CDN that cannot purge by tag gets a shorter `s-maxage` in configuration instead (`cache.s_maxage`, §10.1; [0014](../decisions/0014-caches-and-search.md) A43), on the API's answers about subjects and the embedded site's pages alike, while an answer about no one target (a list, a feed) takes it only where it is under the default 60 seconds, and is never kept longer than that (§10.4; [0127](../decisions/0127-one-cache-policy-for-every-response.md) A5, A8), and `web.cache.s_maxage` on the standalone web tier's ([0014](../decisions/0014-caches-and-search.md) A48). The purge is a row of the purge queue, and the queue has a consumer, the **purge hook** ([0056](../decisions/0056-security-model.md) A30, A32): where the deployment names a purge address (`purge.url`, [23](23-configuration-and-registry.md) §3.6), the server sends it the tags queued since it last answered, a tenant at a time and at most 30 a request, as the JSON body `{"tags": [...]}` or space-separated in the header `purge.tags_header` names, by the method `purge.method` names, so a restriction reaches the proxy within seconds and does not wait out `s-maxage`. Two kinds of answer are kept by a proxy far longer than `s-maxage`, media bytes and a dump's file asked for by its dump's name, and that life rests on the purge: it is given only where a purge address is set, and without one a proxy keeps them `cache.s_maxage` as it does any other answer (§10.4; [0127](../decisions/0127-one-cache-policy-for-every-response.md) A10). The hook's position moves only when every request was answered 2xx, so a cache that is down is sent the same tags when it is back; a hook seen for the first time starts at the queue's end; and server processes take turns by the position's row lock. The web tier's own cache needs no purge, since it revalidates on every use (§10.2), and `GET /purges` still lists the queue for an operator's script;
4. **deletes the search documents** (§11.3);
5. **deletes the inbox rows** whose activity was hidden or erased, in every inbox ([0021](../decisions/0021-notifications.md) §2);
6. **rewrites the `rdf_delta` and `rdf_shown` rows** of each entity the erasure composed again, in the erasure's unit of work, whatever their age and whether or not the wiki is public now: each stored delta loses its two sides and holds patterns, and a delta of patterns is stored ([02](02-graphs-rdf-and-query.md) §6.3; [0032](../decisions/0032-sparql-update-stream.md) §5, A23, A24). The metadata graph's rows, found by the record's `(partition, offset)` (§4.11), are not built;
7. in a packed partition, **sweeps the erased parts' fragments** and drops the domain's fragment cache in every process (§3.7, §9.5).
8. **recomputes the stored reports' entries** (§4.10; [21](21-special-pages.md) §2.3) for every title and category that the rows an erasure takes named, in the erasure's unit of work and not through the report projection's queue, so that no report lists what only the erased text named once the erasure answers (0126 A7). A hiding or a restriction still queues the page's key for the worker.

The end-to-end erasure test of 0014's Consequences covers all of these. A rename or vanish ([0007](../decisions/0007-actor-identity.md) §4) bumps the generation of the actor's user pages and of every activity row's actor display, which is served uncached in any case. The TTL ceilings in §12.1 are the bound on a missed purge. An instance under a legal deadline lowers them for the duration.

**Deletion and hiding** ([0023](../decisions/0023-moderation.md) §4–5) take the same path: a `read` ACL on a page, entity, record, actor, statement or property bumps the target's generation, purges its keys and tags, deletes or re-sends its search document and clears its inbox rows, because the shared layers hold only the public form (§9.1) and the public form has changed. What carries the generation is an entity or a page, so the others bump what holds them (0014 A37): a page's ACL bumps the page, the talk page whose deletion changed with it (and queues its tag) and an entity filed under the page's ID; a statement's bumps its entity, the ID before the GUID's `$`, and a record's the page or entity it was written to, and each queues that subject's tag beside its own, since the answers about the subject carry the subject's tag and not the statement's or the record's. An **actor's** bumps nothing, since no entity or page is the account, and queues the tenant's tag beside its own, written or retired (0014 A50): a history, a thread, a diff and the account's own pages show the account and are public answers, which a proxy keeps under their subjects' tags and the tenant's, and none carries the account's, so the tenant's tag is the one that drops them all, where the account's alone left them with the name until `s-maxage`. In L1 nothing is left to reach: a thread's entry, which holds its posts' authors as a reader is shown them, is keyed by the tenant's L0 epoch, which the ACL moves (§12.2), and a diff's holds the key and takes the shown form per request (09 §9.9). The purge is the tenant's whose ACL it is; another tenant's kept answers that show the account, through a shared record, lapse with their `s-maxage`, since one tenant's restriction does not drop every tenant's answers. A `property` read ACL bumps every entity the property appears on, as a snak's property or as a value, found through `view.entity_ref`, which is the one moderation action with a fan-out; it queues the tenant's tag rather than one per entity, as a namespace does, since a property used on millions of entities would otherwise queue millions of purges. Protection purges nothing. A **sitelink or federation policy change** ([0026](../decisions/0026-sitelinks.md) §3, [0022](../decisions/0022-federation.md) §8) recomposes the affected entities through the `host` index and gives them new versions, not their generations, since nothing was hidden for privacy.

**Visibility changes** ([0056](../decisions/0056-security-model.md) §7). A `read` ACL written, changed or retired on target *T*, of either kind, bumps *T*'s **generation**, as hiding does above, since both kinds of read restriction hide for privacy and no entry at any version may remain reachable; a version bump is for changes that hide nothing. On a **namespace, graph or tenant**, it bumps the tenant's **visibility epoch**, a counter in `ops.visibility_epoch`, so that a backup carries it and a restore sets it ([01](01-log-and-records.md) §8.2), that is part of every `{vis}` segment for that tenant, the public `-{epoch}` included (§9.4), so that every entry under the enclosing target lapses at once, and queues the tenant's tag beside the target's own (`ns:4`, `graph:{g}`), so that the proxy and the CDN drop every public answer of the tenant as L1's keys lapse: the epoch's counterpart in L2, since no answer carries a namespace's or a graph's tag ([0014](../decisions/0014-caches-and-search.md) A36); on a **set**, adding or removing a member bumps the generation of the members touched and nothing else, and a change to the set's restriction itself (written, changed or retired) bumps every member (0014 A37). The trade is coarse purges for the two targets whose ACLs change rarely, and exact ones for the one that changes often. Both run through the same path as erasure, including the inbox purge; the re-projection of stored flags and search documents is a tier-3 consumer (§4.14).

**Files** ([0039](../decisions/0039-files-and-media.md) §20). Deletion, hiding, takedown and erasure take the purge path above and also purge the Cache-Tags `blob:{scope}:{h}` and `file:{tenant}:{page id}` on every media response. **Rendering** ([0042](../decisions/0042-template-expansion-and-parsoid.md) §10, [0043](../decisions/0043-lua-modules.md) §6): every rendered page carries a `Cache-Tag` for each page and entity in its manifest, and erasing, deleting or hiding a dependency bumps the epoch of each page that read it and purges their tags.

**What the change encloses is worked out once.** The targets a `read` restriction encloses, which the purge above needs, are also queued for every consumer that keeps a public form of them: the update stream, reports and site statistics, inboxes and composition ([09](09-security-and-moderation.md) §9.7; [0118](../decisions/0118-enforcement-below-the-handler.md) §8). A restriction on a namespace, a graph, a set or the tenant reaches each of them as one on a single entity does.

### 9.7 What is not cached

*Sources: [0014](../decisions/0014-caches-and-search.md) §4, §10; [0045](../decisions/0045-table-content-model.md) §12; [0052](../decisions/0052-page-repositories-and-title-inheritance.md) §8.*

Activity lists, histories and contributions are served from `view.activity` with continuation, and are not cached above L2: their pages change with every edit and their cost is one index scan. Anything under `/account` and `/auth` is `no-store` ([0012](../decisions/0012-api-requirements.md) §8) and never enters L1 or L2.

**Never cached above L2,** in addition: the watchlist and every response under `/watchlist` ([0020](../decisions/0020-change-feeds.md) §5), the inbox and everything under `/inbox` and `/notifications` ([0021](../decisions/0021-notifications.md) §7), everything under `/account`, including preferences, subsidiaries, keys, authorizations and the data export ([0024](../decisions/0024-subsidiary-accounts.md) §8, [0025](../decisions/0025-oauth-server.md) §9, [0027](../decisions/0027-preferences-and-portability.md) §6), all of which are `Cache-Control: private` or `no-store`. The everything feed's page and Atom forms are public and cache briefly at L2 ([0020](../decisions/0020-change-feeds.md) §5). The stream ([0020](../decisions/0020-change-feeds.md) §4) is not cached; it is a fan-out from the activity projection. Constraint reports and the filter log are feeds or lists over `view` and follow the activity-list rule. The SPARQL Update stream and `/updates` ([0032](../decisions/0032-sparql-update-stream.md) §6) are range reads over `view.rdf_delta` and are not cached either; its batch files under `/dumps/updates/` are immutable once written and cache like dumps. Responses to signed media URLs are `private, no-store` ([0039](../decisions/0039-files-and-media.md) §20).

A table page's grid is assembled from the entities' cached resolved views and is not cached as a whole page, since any row's edit would invalidate it ([0045](../decisions/0045-table-content-model.md) §12). A title stack is not cached; its two reads are indexed ([0052](../decisions/0052-page-repositories-and-title-inheritance.md) §8).

### 9.8 When Valkey is absent or does not answer

*Sources: [0119](../decisions/0119-the-shared-cache-in-valkey.md) §2, A1, A3; [0119](../decisions/0119-the-shared-cache-in-valkey.md) A7.*

Valkey is never required ([22](22-crates-and-stack.md) §4.1 rule 1), and a configured Valkey that does not answer is treated as one that is not configured. No request fails because L1 is down.

- **Caches miss.** A read that gets no answer is a miss, computed from Postgres; a write is dropped. Single flight still holds within each process; the lock key between servers (§9.4) is skipped.
- **Counters count as without Valkey.** The `rl:` counters and the filter throttles (§12.3) fall back to the per-process counters of an instance without Valkey, and the `createaccount` and `badlogin` counters to its rows in `private.rate_event` ([07](07-actors-and-accounts.md) §6.3), so that an outage resets none of the counters that guard account creation and logins. For the outage the per-process limits hold per process rather than across the pool, and a lazily counted `read` is counted in process. What was counted in `private` during an outage is not added to Valkey's counts once it answers ([0119](../decisions/0119-the-shared-cache-in-valkey.md) A3).
- **Short-lived state goes to Postgres.** Spent challenges (a challenge Valkey has not seen is looked for in `private.challenge_spent` before it is accepted), the OAuth flows' request handles and authorization and device codes, external-login flows, and the auth host's requests and login codes are written to their `private` tables (§4.16) while Valkey does not answer. A read of any of them looks in Valkey and, on a miss, in the `private` table, so a flow begun during the outage can be finished after it. A flow begun in Valkey just before the outage is begun again; a challenge spent in Valkey just before it could be spent once more during it, within its ten minutes.
- **Deletions wait.** L1's deletions follow the purge queue and advance only once Valkey has answered (§9.6 step 2), so an outage delays them and loses none; the generation bump has already made every old key unreachable.
- **No added latency.** A command that fails or exceeds `cache.valkey_timeout` marks Valkey down in the process; until a probe succeeds, at intervals doubling from one second to thirty, calls fail at once without being sent, so an outage costs a request nothing after the first.
- **Reported.** The server logs when Valkey stops and starts answering, and `instance check` reports a configured Valkey that does not answer. Where one is configured, `siprop=triplespace` reports `cache: {backend: "valkey", answering}`, `answering` being what the serving process last saw of it; without one, `cache: {backend: "none"}`. The answer sends nothing to Valkey and is no availability probe: it says how the answer it is part of was served (0119 A1).
- **Starting.** A Valkey that does not answer at the start does not stop it; configuration that cannot be right does (§9.2).
- **Nothing in Valkey is the only copy.** Sessions and every other durable thing are in Postgres, so a flushed or replaced Valkey costs what an outage costs, and Valkey needs no persistence. One that persists is held to [20](20-web-tier.md) §5.3 line 3.

### 9.9 Every store says how erasure and hiding reach it

*Sources: [0126](../decisions/0126-every-store-says-how-erasure-and-hiding-reach-it.md) §1, A1, A2, A3, A4, A5, A7, A9, A10, A11, A12, A13, A18, A19, A20, A21, A24, A25, A26, A27, A28; [0127](../decisions/0127-one-cache-policy-for-every-response.md) A10; [0118](../decisions/0118-enforcement-below-the-handler.md) A28.*

**A table or an output that can hold a part of a record says what erasure and hiding do to it,** in the same entry that says who may read it ([09](09-security-and-moderation.md) §9.8 rules 1 and 3). Every table of `view` has its entry in `view-tables.toml`, every table of `private` in `private-tables.toml`, and every output in `outputs.toml`. Beside what those rules ask, each entry says:

- **`holds`**: which parts of a record it can keep a copy of, or something derived from one: `content`, `comment` and `attestation`, the three parts an erasure takes ([01](01-log-and-records.md) §5.3), and `name`, an actor's name, which hiding takes (09 §6.3). An entry that holds none of them says `holds = []` and why, such as a queue position or a counter.
- **`erase`**: how an erasure reaches it. `rederive` names the handler that rewrites its rows from the log in the erasure's unit of work (§9.10); `purge` is an output dropped by tag or key through the purge queue (§9.6); `expires` is an output that keeps what it held until a ceiling no longer than the TTL ceilings of §12.1, and says the ceiling; `withdrawn` is an output refused from the moment the record that reaches it is applied and deleted later, as a dump is ([09](09-security-and-moderation.md) §9.7; 0126 A21).
- **`hide`**: how a deletion, a hiding or a `read` restriction reaches it. `read-time` is a table filtered by the viewer at every read ([09](09-security-and-moderation.md) §9.3); `flag` names the handler that sets a stored flag; `purge`, `expires` and `withdrawn` are as for `erase`.

An entry whose `holds` is not empty and that lacks `erase` or `hide` is a check failure.

**The check reads the database and the code.** The check of 09 §9.8 rule 1, run against a migrated database, also fails for a table of `private` with no entry, and for a handler that an entry names and the dispatch of §9.10 does not list, or the reverse. A table added with no decision about erasure therefore fails the build, as one added with no decision about reading does.

**As built** ([0126](../decisions/0126-every-store-says-how-erasure-and-hiding-reach-it.md) A1). `view-tables.toml` and `private-tables.toml` are written and `triplespace-db` embeds them (`stores`). An entry's `erase` is `{ rederive = "handler" }` and its `hide` is `"read-time"` or `{ flag = "handler" }`; one that holds nothing says `why` and neither. Each file opens with `undeclared`, the tables that have no entry yet: the check fails for a table of a migrated database that is neither declared nor listed there, for a name with no table, and for one named twice, so a new table needs an entry and the list only shrinks. Fifty-one tables of `view` and all twenty of `private` are declared (0126 A2, A3, A5, A7, A9, A10, A11, A12, A13, A18): the activity rows, the site's counts, an entity's stored revision states, the tables of a page and of a thread, those of an entity and of a file, an account's links, the update stream's four, the five of identity, and the thirteen that an account's, a group's, an ACL's, a signing key's, a config, a mapping, a hold and a job's records write; and of `private`, the tables the accounts service writes from a request, which are in no record and hold no part of one, with a recipient's inbox, the tombstones of released names and the indexes of bindings and of logins. One table of `view` is listed, `match_key`, which nothing writes yet ([0002](../decisions/0002-source-graphs-and-mass-ingest.md) §8.5). **The thirteen are written by records that no entry point erases** (§9.10): an erasure takes a revision, a link, a binding or a login's record, and a mirror's entity that is not keyed. Each entry names the module that applies the record and says what replaying an erased one does: an actor's name and raw value are emptied and the account marked vanished, a group's or a config's row is deleted, a mapping's key is emptied; an erased membership, block, signing-key or job record writes nothing, so a rebuild has no row where an incremental replay keeps one. Whether those records are to be erased, and the handlers called in the erasure's unit of work, is open (0126 Q5). A login's row goes when its newest record is erased, which deleting the login does ([07](07-actors-and-accounts.md) §2.8; 0126 A10). An inbox holds a position and an ID and the notifier deletes its rows for an erased or hidden record ([16](16-logs-feeds-and-notifications.md) §5.2); a tombstone is a keyed hash that is kept when its account's records are erased, which is its purpose (§4.16). The tables an entity's composition writes (`entity`, `term`, `identifier`, `entity_ref` and `entity_ref_delta`) are written in the erasure's unit of work, which composes the entity (§9.10; 0126 A4); `entity_ref_count` alone follows later, when the worker folds the deltas, and it holds a number and a target's ID. A handler's name is the module that does the work today, of `triplespace-projections` (`activity`, `revision_state`, `pages`, `threads`, `moderation`, `entities`, `refs`, `sources`, `files`, `actors`, `identity`, `registry`, `jobs`) or, for `private.binding` and `private.login`, of `triplespace-accounts` (`bindings`, `logins`), or, for the update stream's tables, of `triplespace-rdf` (`updates`), until §9.10 gives the dispatch its names. **The handlers' names are checked** (0126 A28). `triplespace-projections`' `erasure` module lists the handlers, each with its crate and whether it re-derives, flags or both: fifteen modules of its own, which the list fails to compile without, and three of the crates above it (`bindings` and `logins` of `triplespace-accounts`, `updates` of `triplespace-rdf`), which a test of `triplespace-server` holds against those modules. `erasure::check_handlers` fails for a handler that an entry of the three registry files names for an erasure or a hiding and the list does not have for that, and for a handler of the list that no entry names. The list is of names: the erasure still calls its handlers by name, and the dispatch of §9.10 that would call them from the list is not built. The check reads the embedded files and needs no database.

**The outputs are declared, and the declaration is checked** (0126 A19, A27). `outputs.toml` lists fifteen: the update stream and an operator's query store fed from it, the dumps with their bundle, the two search tables, the stored reports, the statistics, the inbox, mail, media in the blob store, an export job's files, the three cache layers, and the web tier's cache. The cache of labels fetched from other sites is not one: it holds no part of a record of this instance (0126 A20). Feeds, sitemaps, federation and a stored render are not built and not listed. An entry says `audience`, `stored`, `holds`, `erase`, `hide` and `why`. `erase` and `hide` take three values beside a table's: `purge`, dropped by tag or key through the purge queue (§9.6); `{ expires = "ceiling" }`, kept until a setting's value or a duration; and `withdrawn`, refused from the moment the record that reaches it is applied and deleted later. `triplespace-db` embeds the file (`stores::outputs`) and refuses an entry that holds a part of a record and lacks `erase` or `hide`, one that holds nothing and says either, an erasure by a flag or at read time, a hiding by re-derivation, an empty value, an unknown field and a name used twice. The draft's field `gap`, for what did not reach an output yet, is gone with the last gap (0126 A26): an output is added with the way it is reached. An output is not a table, so nothing holds the list against a database: an output nobody lists is found by the battery (§9.11), not by this check. The fields, the values and the list are still to be confirmed ([0118](../decisions/0118-enforcement-below-the-handler.md) A4).

**What was to be done about each gap is decided** (0126 A20) **and built** (0126 A21, A25, A26). An erasure, a mirror's takedown and a new confidential `read` restriction withdraw the dumps that could hold what they reach, as a suppression does ([09](09-security-and-moderation.md) §9.7); a deletion or a hiding that is neither does not. Withdrawing starts no dump: one may be written at any time, and none is required. A `read` restriction on a namespace or on a graph begins a new epoch of the update stream ([09](09-security-and-moderation.md) §9.7). An operator's query store has no rule of its own: it holds what the stream sent it, and a store that misses part of the stream loads a dump again.

**An erasure takes its tenant's kept export files with it, and a hiding leaves them to `export.keep_days`** (0126 A20, A25). A file is in the blob store, which no transaction of the database reaches, so what the erasure does in its unit of work is move the tenant's **export epoch** (`ops.export_epoch`), and a file is served only at the epoch its job read. The job reads the epoch before it reads anything it writes from, and its finish record keeps it (`export.epoch`); `GET /export/{id}` answers `410 export-expired` for a file whose job read another, and removes it. So a file written from what stood before an erasure is refused from the moment the erasure commits, whether its job had finished or was still reading. The bytes go without waiting to be asked for: the blob worker removes the files of finished jobs at another epoch within seconds of an epoch moving, and each export job does before it writes. A takedown in a mirror's partition moves an epoch every tenant's is read with, since any tenant's export may hold the mirror's content. An erasure of anything takes every kept file of the tenant, whether or not the file held what was erased: which records a file holds is not kept, the files are few and short-lived, and the submitter asks again.

**Bytes a proxy keeps long are kept so only where it is purged** (0126 A20; [0127](../decisions/0127-one-cache-policy-for-every-response.md) A10; [0118](../decisions/0118-enforcement-below-the-handler.md) A28). Media is given the long life at a proxy only where a purge address is set, and otherwise the `s-maxage` other answers have; a browser's day is kept, since nothing recalls a browser's copy. A dump's files carry a tag naming their dump, which withdrawing it queues ([09](09-security-and-moderation.md) §9.7); a file asked for by its dump's name has the long life at a proxy only where a purge address is set, and a day in a browser, where it had a year in both (§10.4).

### 9.10 One entry point applies an erasure

*Sources: [0126](../decisions/0126-every-store-says-how-erasure-and-hiding-reach-it.md) §2, A4, A6, A9, A10, A11, A12, A13, A14, A15, A16, A17, A22, A23.*

**Every `erase` record is appended through one function** of `triplespace-api-ingest`, the one that already serves a record, a subject and a thread ([01](01-log-and-records.md) §5.3). The append on its own (`append_erase`) is private to it, so an account's binding or a link is erased through the same path as an edit, and is re-derived, purged and vacuumed like one.

**The handlers are a list, and the list is the registry's.** In the erasure's unit of work, the entry point calls the dispatch of `triplespace-projections`' `erasure` module: one handler for each table whose entry says `erase = "rederive"`, called when its `holds` meets an erased part. Each handler reports what it changed, as subjects (a page, an entity, a record, a thread, a file version), and the dispatch, not the caller, turns them into the generation bumps, the purge tags and the queues of §9.6 and the VACUUM of [01](01-log-and-records.md) §5.2. The VACUUM queue covers `private` as it covers `log` and `view`. A match on a record's part kind names every kind ([09](09-security-and-moderation.md) §9.8 rule 2).

**An entity is composed in the erasure's unit of work** (0126 A4). An entity whose change sets lost their content is composed there, after its states are folded again: its row, terms, identifiers and references are written from the states that are left, and taken when none is, before the erasure commits. The composition is not queued for the worker, since until the worker ran a search, a label lookup or a suggestion would still find an erased label. A takedown in a mirror partition composes the entity for each tenant that overlays it the same way.

**The row a service keeps for a record goes with the record** (0126 A9, A10). A link's row of `view.account_link`, a binding's of `private.binding` and a login's of `private.login` are deleted by the erasure of their record, in its unit of work, by the handler their entry names; the caller that asked for the erasure deletes nothing. The handler of a table of `private` is a function of `triplespace-accounts`, which owns the schema, and the entry point calls it for a record of that table's kind alone: a binding is therefore erased on a connection that may write `private`, and a link on one that may not.

**Hiding takes the same shape.** The moderation projection calls one handler for each entry whose `hide` is `flag`, and turns what they report into bumps and tags the same way.

**As built** (0126 A4, A6). `erasure::rederive` and `rederive_mirror` compose each entity they folded again, with the order of the tenant's graphs taken from the registry and the tenant's sources. The count of entities that refer to a target is still folded by the worker from the deltas the composition appends. `append_erase` is private to `triplespace-api-ingest`'s `erasure` module, whose functions are the entry points: one for each thing erased (a record, a subject, a thread, a mirror's entity, and a service's own record), since their checks differ. An account's binding and a link go through `erase_own_record`, which re-derives, purges and queues the VACUUM as an edit's erasure does, and applies no route's check. The erasure of a link's record deletes its row in `rederive` (`actors::unlink`), and the erasure of a binding record deletes the row that points at it in `erase_own_record` (`triplespace_accounts::bindings::erased`), found by the record's partition and offset, which `private.binding` indexes; `unlinkaccount`, `DELETE /account/links` and `logins migrate` delete no row themselves (0126 A9). The erasure of a login's newest record deletes its row the same way (`triplespace_accounts::logins::erased`; 0126 A10). A change set that linked entities, blocked a link or retired an ID loses its rows of the identity tables in `rederive`, and the clusters around them are worked out again there (`identity::erased`; 0126 A12). The erased record may itself have removed a link or a block, and a replay reads it as saying nothing, so the earlier record's link stands: the erasure folds the records left under the record's key, which a link and its removal share, and puts back what they say, a retired ID that a later record of its key had brought back among them (0126 A16). An inferred link is not deleted by the erased record's position, which is that of whichever record last changed who holds the value and may be on a row that joins two other entities; on a mirror's takedown the inferred links of each value the entity held are worked out again from who holds it now (0126 A17). Stream work that the recomputation queued for an ID that names no entity is taken off the queue (0126 A14). An entity that a statement of the erased one was projected onto by an inverse rule ([06](06-statements-and-properties.md) §7.5) is composed again there too, bumped and tagged as the erased entity is, and is among those withdrawn from the update stream (0126 A13). So is each other member of the erased entity's identity cluster, which holds the fused body the erased content was part of (0126 A15). The cluster is read as it stood before the erasure: where the erased record is the one that made the link, the entities it joined are in no cluster with it afterwards and held its content all the same, so they are composed, bumped, tagged and withdrawn too. A former partner that names no entity, an ID the erased link gave and no graph holds, has no rows and shows nothing: it is left out, so that neither the work queue nor the purge queue keeps an ID that was erased content (0126 A14). A mirror's takedown does the same for every shared entity it composed again, on each tenant that overlays one and with its tag queued for every tenant, and for a tenant's own entities that the tenant had linked to what was taken down, on that tenant (0126 A22). An entity composed again because it was a rule's target or a former partner brings the other members of its own cluster with it: each holds the fused body its composition wrote again, so each is bumped, tagged and withdrawn from the stream. And such an entity is composed for each erased entity whose statements reached it, the last of them included, so that where one erasure takes two sources of a target, or a source and its target, the target's row is written after the last source's rows are gone (0126 A23). The entry points that erase an entity's content, and a mirror's takedown, withdraw the entity from the update stream after the re-derivation (`triplespace_rdf::updates::erased`; [02](02-graphs-rdf-and-query.md) §6.3; 0126 A11). Not built: the `erasure` module of `triplespace-projections` has no dispatch, and its handlers are called by name; and the VACUUM queue does not cover `private`, so the row versions a deleted binding leaves wait for autovacuum.

### 9.11 The erasure battery

*Sources: [0126](../decisions/0126-every-store-says-how-erasure-and-hiding-reach-it.md) §3, A7, A8, A14.*

**A test erases what it planted, and then looks everywhere.** It reuses the fixtures and the request generator of [09](09-security-and-moderation.md) §9.8 rule 4, written with a marker in every part of every record and through every writer a record of that kind comes through: an edit, an upload, a thread's post, a link, an account's binding, a job.

1. **Fill the caches.** Every read the generator makes is sent once by a reader with no account, with L1 on and a stub purge hook (§9.6 step 3) recording the `Cache-Tag` of every response.
2. **Erase,** one test for each part kind, then **hide**, one test for each kind of target.
3. **Search the stores.** After an erasure, no column of a text, JSON or byte type, in any table of `view` and `private` and in `log` outside the erased parts, holds a marker. The columns are read from `information_schema`, so a table added later is searched without anyone listing it. The tables of `ops` are searched with them, so that a queue that copies a part of a record is found with no declaration (0126 A8). Where an erasure is meant to leave something, the test names the columns that still hold it, and the search fails on any other column and on a named one that holds it no longer. No L1 value holds a marker. A hiding leaves the log and the views as they are, so this step is for erasure alone.
4. **Search the outputs.** Every response recorded in step 1 whose body held a marker carried a tag that the purge queue now holds; and once the queue is drained, every read of step 1, sent again, answers with no marker.

A marker found in an output whose entry says `expires` is allowed while its ceiling has not passed. Known leaks are listed in the test with where each is recorded, checked both ways as rule 4's are, and the list only shrinks. The battery replaces the hand-written list of tables in the erasure test as the proof of §9.6; the comparison with a rebuild stays.

**As built** (0126 A7, A8, A14). Steps 2 and 3 are built for six kinds of record. In `triplespace-server`'s `moderation` tests, an item's change sets, a page's revisions and a thread's posts are planted with a marker in every text, and three tests erase a comment, a content and a text, and the three subjects whole. The fixtures' tenant has its update stream on from before the first of them, a second item minted as the same thing as an entity source's item, whose number is a marker since the identity tables hold IDs and no text, and an inverse rule under which the item's statement is projected onto another item (0126 A14); a projected statement holds no text either, so the test reads the other item's composed row for the erased item's ID. A fourth test follows one item's label through the stream's stored deltas. An upload, a link and a sign-in method are searched in the tests of their own routes (`upload`, `account_links`, `external_identity`): a file uploaded twice, with each version's hash a marker beside its texts, loses its old version, then a comment, then its page; a link is moved to a new name, which erases the record under the old one, and then unlinked; and a sign-in method is removed. All of them search every column of every table of `view`, `private`, `log` and `ops` through one function of the tests' shared module, when the erasure answers and, where a worker has something to do, again after it has run. A byte column is read as text and as hexadecimal digits, so a hash kept as its bytes is found, and a partition is read through its parent. Each marker is looked for before the erasure too, and one the search cannot see fails the test; the markers that no table of `view` holds (a post's text, which is read from its record) are listed, and that list only shrinks, as the list of known leaks does, which is empty. The first run found the stored reports listing the titles and categories an erased page named, which step 8 of §9.6 closed. The run with the stream on and a same-as planted found the ID at the other end of the erased link in the stream's work queue, where the recomputation of the clusters had put it; the erasure now takes such work off the queue when the ID names no entity (`rdf_work::unqueue_absent`).

**What the search finds left, and why** (0126 A8). Three things are named by the tests that meet them, each by its columns. Unlinking leaves the sign-in method the link was made through ([07](07-actors-and-accounts.md) §3.1), whose row keeps the username and the display name the provider's profile gave (`private.binding.username`, `private.binding.name`; [07](07-actors-and-accounts.md) §2.7), and no other column holds either. A first upload writes two records in one request, the page's creation and the version, each with the upload's comment ([12](12-files-and-media.md) §3.1); erasing the version's record erases its own comment and leaves the other's (`log.record.body`, `view.activity.comment`) until that record's comment is erased in its turn, after which no column holds it. Whether one erasure should reach both is open (0126 Q3). And an erased version's hash is named by the two queues that act on it: `ops.blob_delete.sha256` until the job has destroyed the bytes, and `ops.purge.tag`, since the tag of the bytes is their hash (§9.6) and the queue's rows are never taken away. Whether they should be is open (0126 Q4). No queue holds a text.

Not built: the fixtures and the request generator of 09 §9.8 rule 4 are not reused, and nothing is planted through a job; no hiding is tested; an attestation's actor key is not searched for, since the actor's own rows hold it, so the comparison with a rebuild stays the check of it; L1's values are not searched; and steps 1 and 4, the outputs, are not built.

### 9.12 Keys are built by type

*Sources: [0127](../decisions/0127-one-cache-policy-for-every-response.md) §3, A2, A6.*

**An L1 key is a value of `Key`, built by its family's builder in `triplespace-cache`,** one for each family of §12.1, and never composed from strings by its caller. Each builder takes typed parts:

- what the key is about, by its own type: an `EntityId` for a key about an entity (`e:`, `t:`, `prov:`, and `d:`, which names its entity, [0119](../decisions/0119-the-shared-cache-in-valkey.md) A10), a page ID, a record's partition and offset;
- free text as a `Segment`, percent-encoded once by its constructor, and a hash as a `Hashed`, SHA-256 and nothing else ([0119](../decisions/0119-the-shared-cache-in-valkey.md) A11);
- for a family whose value turns on what the reader may read, the reader's `Vis`, which only the viewer makes ([09](09-security-and-moderation.md) §9.2), and the subject's `Generation`, which only the read of its versions makes (§9.4). A caller cannot leave either out, or pass a number it computed itself.

The tag-to-prefix mapping of the L1 purge (§9.6 step 2) is derived from the same builders, by a match on the tag's variant that names every variant (§10.5), so a family whose keys no tag deletes, or a tag that deletes no family, does not compile.

**As built** (0127 A2, A6). `Key`, `Segment`, `Hashed`, `Vis` and `Generation` are in `triplespace-cache`'s `key`, with `Ver` beside `Generation` for the version of the same read. **The store reads and writes under a `Key` and nothing else:** `get`, `get_many`, `set` and `unlink` of `L1` take one, a scan gives them back, and nothing outside the crate can make one from a string, so a key composed by its caller does not compile. The keys of §12.3, which are not caches, stay strings, with a deletion of their own (`forget`).

**A builder exists for each family that is written:** `e:` on a tenant and on the shared view, `t:`, `prov:`, `d:`, `sug:`, `th:` and `tp:`. The other families of §12.1 are named in `Family`, each with what deletes its keys, and get a builder when something first writes them.

**The purge's mapping is derived from the families.** Each family says, in a match that names every family, which kind of tag deletes its keys or that none does and why; `key::purge_patterns_of` matches every variant of `Tag` with no catch-all arm and writes one pattern for each family the tag deletes. So a new family, or a new kind of tag, does not compile until it has said. That a tag meant to delete something finds at least one family is held by a test, not by the compiler, as is that every key a builder makes matches its family's tag's pattern.

**Two things rest on where the code is, not on the type** (0127 A6). `Vis` and `Generation` have public constructors, because `triplespace-cache` sits below the viewer and the read of versions and cannot name either: a `Vis` is made in `l1_vis` of `triplespace-api-action` and, for the public form of an entity's key, in `entity_cache`; a `Generation` in `entity_cache` and `thread_view`, from the rows just read.

## 10. HTTP and response caching

*Sources: [0014](../decisions/0014-caches-and-search.md) §6; [0057](../decisions/0057-web-tier.md) §5, §6.*

### 10.1 HTTP caching of API responses

*Sources: [0014](../decisions/0014-caches-and-search.md) §6, A41, A43, A48; [0056](../decisions/0056-security-model.md) §7; [0127](../decisions/0127-one-cache-policy-for-every-response.md) §1, A3, A5, A8.*

For anonymous requests:

- `Cache-Control: public, max-age=0, s-maxage=60, stale-while-revalidate=300`, and `ETag` as in §9.3. Readers see at most a minute of staleness through a proxy, and none when they revalidate, because `If-None-Match` is cheap.
- `Vary: Accept, Accept-Language`. Cookies are absent on anonymous requests, so `Vary: Cookie` is not needed; an authenticated request is never served from L2.
- `Cache-Tag` as in §9.6.

MediaWiki purges its CDN on every edit because its `s-maxage` is long. Triplespace keeps `s-maxage` short and purges only on erasure. A proxy that can purge by tag may raise `s-maxage`; the default is chosen so that a proxy that cannot is still correct. A deployment sets it as `cache.s_maxage` ([23](23-configuration-and-registry.md) §3.6; [0014](../decisions/0014-caches-and-search.md) A43): every public answer about subjects carries the configured value in place of the default 60 seconds, with `stale-while-revalidate` five times it, at most 300 seconds, and none at zero; an answer about no one target takes the lower of it and the default (§10.4; 0127 A5, A8), and an answer with another `s-maxage`, such as media bytes', keeps its own. The embedded site's pages (`server.ui = embedded`) are given it by the same rule, since the CDN in front of the server holds them with the API's answers and a short `s-maxage` is set so that a restriction reaches that CDN sooner ([0014](../decisions/0014-caches-and-search.md) A48). The standalone web tier is configured apart from the server, and takes its own setting, `web.cache.s_maxage` ([20](20-web-tier.md) §1.2), by the same rule, since a CDN in front of it is as likely to be one that cannot purge by tag.

For authenticated requests: `Cache-Control: private, no-cache`, with `ETag` still present so the client revalidates. Only a response with empty visibility carries public `Cache-Control`; every other response is `private, no-cache` with an `ETag`, as authenticated responses already are ([0012](../decisions/0012-api-requirements.md) §8). The proxy and the CDN therefore never hold a restricted form; L1 may, because it is inside the boundary ([0056](../decisions/0056-security-model.md) §10).

Media bytes are the exception to the short `s-maxage`: a public file version is served with a long one, because any change that makes it unreadable purges its tags ([0039](../decisions/0039-files-and-media.md) §7; §9.6).

**Every route says how it is cached.** It says so with a `CachePolicy` (§10.4), which is unset, and private, until it does, and every answer's headers are written from one (0127 A3, A5). A response that says nothing of its caching, such as an extractor's refusal of a malformed path, is made `private, no-cache` by a layer under every route, so that nothing a handler did not build is kept by a proxy. The update stream and its range reads are `private, no-store` (§9.7), and so is a health check. A read that answers every caller with no credential alike, and did not fail, is public; the few that stay private to such a caller (the caller's own `meta=userinfo`, a sign-in challenge, streams, and the administrative reads of [0014](../decisions/0014-caches-and-search.md) Q9) are listed, each with its reason, by the marker test, which holds these rules over every operation the server serves (09 §9.8).

### 10.2 The web tier's response cache

*Sources: [0057](../decisions/0057-web-tier.md) §5, A25.*

The web tier may cache API responses that are the same for everyone, in its own memory (`moka`) or in a Valkey named by `web.cache.valkey_url`. The CDN in front of it is purged by tag (§9.6) and the web tier's cache is not, so the cache never serves a response the API has since changed: a cache that cannot be purged, beneath one that can, would refill the CDN with what a purge or an erasure had just removed.

- **Only credential-free requests consult it.** A `GET` the web tier sends without `Cookie` or `Authorization` may use the cache; any other request goes to the API, as does one that is itself conditional.
- **Only public responses enter it.** A response with `Cache-Control: public`, an `ETag` and no `Set-Cookie`, keyed `web:{host}:{hash of method, path, query and Accept-Language}`, the host being the one the browser named. A body over 1 MiB is passed on and not kept, the in-process cache holds 64 MiB of bodies at most, and an entry nobody asks for is dropped after an hour in either backend, which bounds space and not staleness (0057 A16).
- **Every use revalidates.** The web tier sends the cached `ETag` in `If-None-Match`; the API answers `304` while the response is current, and a new version, a purge ([0057](../decisions/0057-web-tier.md) §14) or an erasure changes the `ETag` (§9.3). The cache saves the API building and sending the body and the web tier parsing it, not the round trip.
- **Except what no purge can change.** A response whose `max-age` is greater than zero is used without revalidation for that long, never longer than `web.cache.max_ttl`, whose default and ceiling is 60 seconds, the default `s-maxage` of §10.1, whatever `s-maxage` a deployment configures. The API sends such a `max-age` only on responses that purging, erasure and moderation never change: `meta=siteinfo`, the registries and message bundles, which today are `meta=siteinfo` and `meta=allmessages` asked for alone and `GET /version` (0057 A16). What a private tenant answers a reader outside it is not among them: the tenant's `read` ACL made that answer and its lifting unmakes it, so it carries no `max-age` and is revalidated, and a tenant made public is public on its site at once ([0057](../decisions/0057-web-tier.md) A25). A `web.cache.max_ttl` above the ceiling is refused at startup, and zero makes every use revalidate. The web tier never honours `s-maxage`, which is set for proxies that can be purged.
- **The Valkey is held to [0056](../decisions/0056-security-model.md) §10 line 3,** `AUTH` or a private address, whether it is the instance's L1 Valkey or a separate one, and `instance check` covers it. In `production` mode `triplespace-web` refuses a Valkey that has no password file unless its URL names a literal internal address; a Valkey that cannot be reached, or refuses the password, stops the start (0057 A16).
- **Over TLS where it is not internal.** A `rediss://` URL reaches the Valkey over TLS (rustls on aws-lc-rs, as every other connection; [22](22-crates-and-stack.md) §3), its certificate verified against the system's roots, or against the authority in `web.cache.valkey_ca_file` alone where the Valkey's is a private one; a certificate that does not verify stops the start. In `production` mode a Valkey whose URL does not name a literal internal address is refused unless it is reached over TLS, since its password and every cached body would otherwise cross a network in the clear; and a URL that carries a password is refused wherever it points, since secrets come from files (20 §1.2). In `development` each is a warning (0057 A20).
- **The embedded site uses no response cache;** the API's own layers (§9.2) already serve it. Nor does a web tier pointed at an API that is not the instance's (`web.upstream_host = fixed`).
- **Losing it costs only latency.** The replicas stay interchangeable.

A notice after a redirect ("Your edit was saved") travels as a short-lived cookie holding a message key from a fixed set, as MediaWiki's `postedit` does; it needs no signing and is not state. The cookie is `tsnotice`, `HttpOnly` and `SameSite=Lax`, and lasts 20 seconds; the page that shows the notice clears it and is `private, no-store`. The set is `saved` ("Your edit was saved", after a document page's edit form), and grows by a code and a message key (0057 A16).

### 10.3 A page's own cacheability

*Sources: [0057](../decisions/0057-web-tier.md) §6, A24; [0014](../decisions/0014-caches-and-search.md) §6, A36; [0085](../decisions/0085-settings-and-preferences.md) §2.2; [0097](../decisions/0097-versioning-and-skins.md) §15.*

A page or fragment is composed from several API responses, and its HTTP caching follows from theirs:

- **It is public only if every response it used was public;** otherwise `private, no-cache`. This is [0056](../decisions/0056-security-model.md) §6 rule 1 applied to HTTP.
- **Its `ETag`** hashes the web tier's build ID, the interface language and the `ETag`s of the responses it used. The build ID names the binary's build and the skin that drew the page, with its version ([0097](../decisions/0097-versioning-and-skins.md) §15).
- **Its `Cache-Tag`s are exact and bounded.** A composed page carries a tag for each of its subjects (the entity or page it is about), for each page in its render manifest, and its tenant's, which every API response it used carries ([0014](../decisions/0014-caches-and-search.md) A36), and nothing else: label dependencies are not tagged, since a large item draws labels from thousands of entities and a tag per label source would exceed every proxy's header limit and let a mirror sync purge the whole site. Label staleness is accepted up to `s-maxage`, as MediaWiki accepts it in its label cache; the purges of §9.6 reach the page through its subject and manifest tags. The web tier applies the rule to what the API sends it: of the `entity:` tags on a response it keeps those of the entities the response was asked for, and drops the tags of the entities their values name, which the API keeps on its own responses ([04](04-entities-and-identifiers.md); 0004 A27), so a cluster formed or dissolved around a value reaches the page when its `s-maxage` runs out, as a label does. **The list is capped** at 128 tags and 4096 bytes of header value. A page over the cap carries no tags and is sent `private, no-cache`: a list cut short would leave a kept page that a purge of the missing tag never reaches (0057 A17).
- **It varies on `Cookie` and `Accept-Language`**, and the web tier's public cache keys it by the negotiated interface language rather than the raw header, so content negotiation does not split the cache by every browser's `Accept-Language` ([0085](../decisions/0085-settings-and-preferences.md) §2.2).
- **A token never appears in public HTML.** Anonymous pages fetch `meta=tokens` from their components when they need one; a logged-in page is `private` and may carry its tokens in its data blocks.

A region fetched with `action=render` is cached the same way, with its page's tags. The About panel of an entity page has a response of its own, with its own short `max-age`, since its counters (§4.2) change without the entity's version changing; a page's budget of API calls to first byte and the bulk-labels route that meets it are in [18](18-api.md) and [20](20-web-tier.md).

### 10.4 One policy type for every response

*Sources: [0127](../decisions/0127-one-cache-policy-for-every-response.md) §1, A1, A3, A5, A7, A8, A10; [0118](../decisions/0118-enforcement-below-the-handler.md) A28.*

**A response's caching is a value of `CachePolicy`, in `triplespace-cache-control`, and nothing else writes the headers.** Its constructors are the only ways to make one:

- `private()` and `no_store()`;
- `public(tenant, subjects)`, where `subjects` is a non-empty set of `Subject` values, each typed: a page ID, an entity ID, a record, a file version. The tags are derived from them (§10.5), with the tenant's always among them;
- `tenant_wide(tenant, why)`, for an answer about no one target (a list, the settings, the version, a registry), tagged with the tenant alone and kept no longer than the default `s-maxage` of §10.1: a `cache.s_maxage` under the default shortens it, for a proxy that cannot purge, and one over it does not lengthen it, since no purge of one target reaches it (0127 A8). `why` is one of a closed set of reasons, so each such route shows in review;
- `immutable(subject)`, for media bytes, whose long `s-maxage` rests on the purge of their subject ([0039](../decisions/0039-files-and-media.md) §7): a file version's subject derives its `file:`, `blob:` and `page:` tags, and its tenant's. The long life is written only where the proxy is sent purges, and the deployment's `s-maxage` otherwise; a client's day is written either way ([0127](../decisions/0127-one-cache-policy-for-every-response.md) A10);
- and one for each answer with a keeping of its own (0127 A5):
    - `stable(tenant, why)`, a tenant-wide answer that no purge, erasure or moderation can change (`meta=siteinfo`, the version), which clients keep for a minute too ([0057](../decisions/0057-web-tier.md) §5);
    - `revalidated(tenant)`, a credential document, which anyone may keep and must revalidate each time;
    - `dump(tenant, name, named)`, a file of the dump `name`, tagged `dump:{tenant}:{name}` beside its tenant's tag ([0118](../decisions/0118-enforcement-below-the-handler.md) A28). Asked for under its dump's name it is kept as media bytes are, a day by a client and long by a proxy that is sent purges, since a dump never changes but may be withdrawn ([0127](../decisions/0127-one-cache-policy-for-every-response.md) A10); as `latest` or a manifest it is kept five minutes. A listing of dumps is no dump's file and is not written by it ([0127](../decisions/0127-one-cache-policy-for-every-response.md) A7);
    - `asset(hashed)`, one of the site's own files, the same for every tenant and caller, so it takes no proof: kept for a year under a name that holds its hash and for a minute otherwise;
    - `kept()`, bytes the caller's own identity opened, which that client keeps for a day and no shared cache does;
    - `drawn(tags)`, a page of the site drawn from public answers, kept as an answer about subjects is and tagged with the answers' tags, since the site holds tags and no subjects ([22](22-crates-and-stack.md) §1.2 rule 6).

**The writer is told what the proxy is** ([0127](../decisions/0127-one-cache-policy-for-every-response.md) A10): `headers` and `write` take a `Proxy`, the deployment's `s-maxage` and whether a purge address is set (`purge.url`), which the server passes from its configuration. The site's pages are written for a proxy that is sent none, which changes nothing of theirs: no page has a life that rests on a purge.

**Public needs proof that the request may be cached.** `public`, `tenant_wide` and `immutable` take a `Cacheable`, which only the test of §10.1 makes (a credential-free `GET`, no cookie, no error, an empty visibility), so a handler cannot make an authenticated or failed answer public.

**Unset is private.** The Action API's context, the REST handler's response and the site's page start with no policy, and the layer of §10.1 answers a response with none `private, no-cache`. A module that says nothing of its caching is private, never public.

**One function writes it.** `Cache-Control`, `Cache-Tag` and `Vary` are written from the value by one function of the crate, which applies `cache.s_maxage` and `web.cache.s_maxage` once (§10.1). A page's policy is the meet of its inputs' (§10.3): public only if every input's is, with the union of their subjects.

**CI holds the rule.** A check of `cargo xtask` fails on a string literal naming `Cache-Control`, `Cache-Tag` or `s-maxage`, or beginning `public,`, outside `triplespace-cache-control`, against a list of the sites that remain that may only shrink, as `xtask/sql-remaining.toml` does for SQL ([22](22-crates-and-stack.md) §1.2 rule 13).

**As built** (0127 A1, A3, A5). `CachePolicy` and `Cacheable` are in `triplespace-cache-control`, with `meet` for a page's inputs. **The one writer is `CachePolicy::write`,** which takes a response's headers: it replaces `Cache-Control`; it writes the policy's `Cache-Tag`, in the order of the tags' text, and takes one off an answer whose policy has none, so that a response made private after it was built keeps no tag; and it writes `Vary` for an answer a shared cache keeps for a short time, where the response has none, so that a private or unstorable answer gets none from it and a site's page keeps its own (`Cookie, Accept-Language`). The API crates reach it through `http_cache::write`, `with_policy`, `private` and `no_store`, the site through `with_policy`, `private`, `no_store` and `caching` of `triplespace-ui-kit`'s `pages`.

**Every answer is written by it** (0127 A5): the API's central writer, which turns the class a handler asked for and the subjects it named into a policy; media bytes, a dump's files, a credential document; the private and unstorable answers of A3; the site's pages and its own files; and the answers that said a bare `no-store` before, the site's error pages and a few of its forms, the rate limiter's refusal, the health check and a media route's refusal, which now say `private, no-store` as §10.1 gives the health check. The check is `cargo xtask cache`, whose list in `xtask/cache-remaining.toml` is empty: it also counts a literal that is a caching header's value, since a header named by a constant is seen only by its value: one that begins `public,`, `private,`, `no-store,` or `no-cache,`, a bare `no-store` or `no-cache`, and one that holds `max-age=` or `stale-while-revalidate` in any place, a cookie's `Max-Age` apart ([0127](../decisions/0127-one-cache-policy-for-every-response.md) A7), and it leaves out a file's unit tests, which assert headers and write none.

**The API's writer takes the tenant and the deployment's `s-maxage` from the request,** so a public answer is written once, with its tenant's tag and `cache.s_maxage`, and the layer that added both afterwards is gone. An answer for no tenant carries no tenant's tag. The site's pages are written at the default, and the embedded site's layer and the standalone web tier's still put `cache.s_maxage` and `web.cache.s_maxage` in its place (§10.1): the page writer is not given the setting.

**Two things are looser than the rule** (0127 A5). A route that names no subject does not yet say why its answer is the tenant's alone: the central writer gives it the reason `Unsaid`, a member of the closed set that a new route may not use, and each such route is to name one of the others. And the proof is attested, not derived: a handler asks for a public class, `Class::permitted` puts the request's facts to the one test, and the writer makes the proof for a class that came through; a handler that named a public class without `permitted` would not be caught by the type. The site's page makes its proof from its inputs, each public only where the API answered a request with no credential.

### 10.5 One tag vocabulary

*Sources: [0127](../decisions/0127-one-cache-policy-for-every-response.md) §2, A1, A4, A7, A9; [0118](../decisions/0118-enforcement-below-the-handler.md) A28.*

**A cache tag is a value of `Tag`,** in `triplespace-cache-control`, with a variant for each prefix of §12.4 and of the purge queue (`page`, `entity`, `tenant`, `record`, `file`, `blob`, `actor`, `ns`, `graph`, `set`, `suggest`), one way to write it and one way to read it. Three more variants name what a restriction queues for its own target and no response carries: `statement:{GUID}`, `property:{ID}` and a takedown's `blob:{takedown ID}`, which names the takedown and never the hash (§9.6; [12](12-files-and-media.md) §5.4; [0127](../decisions/0127-one-cache-policy-for-every-response.md) A4). `dump:{tenant}:{name}` names one dump: its files carry it and its withdrawal queues it ([09](09-security-and-moderation.md) §9.7; [0118](../decisions/0118-enforcement-below-the-handler.md) A28). The purge queue has one writer, which takes `Tag` values. Whatever reads a tag reads it by the type: the L1 consumer reads the queue's rows so, and the site's client a response's `Cache-Tag`. An answer with a tag the client cannot read counts as not public, so no proxy keeps a page drawn from it: a tag dropped would leave a kept page that no purge of that tag reaches (0127 A4). A `Cache-Tag` line that is not text is a line of tags the client cannot read, and every line of the header is read (0127 A9).

**A tag is written in ASCII** (0127 A9). Of the text a tag is made of (an ID, a slug, a key), every byte outside printable ASCII, and a space, a comma and a percent sign, is written `%XX`, and the reader decodes it: `entity:keyword:caf%C3%A9`. A keyword's ID may hold any letter, and a notation's a space, a comma or a percent sign: written raw, such a tag would be a header value that cannot be read as text, or one that every reader of the list splits in two, and its purge would match nothing. Written so, a tag is one token of a header's list whatever its ID holds, and the purge queue holds the spelling the response carried, which the hook sends. An ID of printable ASCII with none of the three, which is every minted ID, is written as it is. The writer makes an answer private where its tags are no header value, which no tag of this type is, so neither end leaves an answer public without its tags.

**A subject's tags are its purge's tags.** `Subject::tags` is the one function that gives both the tags a response about the subject carries and the tags a purge of it queues. Every producer of the purge queue (the moderation and ACL projections, erasure, `action=purge`) queues `Tag` values from subjects; the purge hook sends them as written, and the L1 consumer maps them by the match of §9.12. A test generates a subject of every kind and checks that the moderation path and the erasure path for it queue every tag a response about it carries.

**What a subject is** (0127 A4). A subject is a page, an entity, a record or a file version. A file version's tags are its bytes', its file's, its record's and its page's ([12](12-files-and-media.md) §4.4), so hiding or erasing one version queues all four, whether or not another version still names the bytes. A response names the subjects it is about and its tags are theirs, beside its tenant's. A record's subjects are the record, the page or entity it was written to and, for an upload's record that still names its bytes, the file version; one function finds them for hiding and for erasure. A post's record is written to its thread, and the talk pages that list the thread, or ever did, draw the post in their listings and histories: hiding a part of a post queues their tags with the thread's, as erasing it does ([0127](../decisions/0127-one-cache-policy-for-every-response.md) A7). A target that is no subject (a namespace, a graph, a set, the tenant, an actor, a statement, a property, a takedown) queues its own tag, beside the tags of the subjects it changes (§9.6).

**As built** ([0127](../decisions/0127-one-cache-policy-for-every-response.md) A1, A4, A9). `Tag` and `Subject` are in `triplespace-cache-control`; `Tag`'s writer escapes its text and `Tag::parse` reads it back. The API's response writer (`http_cache::respond`) takes subjects and writes their tags, and every route, module and the media route name subjects; no tag is written with `format!`. `triplespace_projections::purges::queue` is the only statement that writes `ops.purge`: the moderation projection, the set-member projection, erasure and `action=purge` call it with `Tag` values. The site's client reads a response's `Cache-Tag` into `Tag`s, for which `triplespace-client` depends on `triplespace-cache-control`, and the page writer writes them back. A subject's tags do not include its tenant's: the policy adds that to a response, and a purge of one subject does not take the tenant's answers with it. The test over a subject of every kind is in the server's upload tests: for a page, an entity, a record and a file version it reads the tags of a public answer and checks that hiding and erasing queue each. No route writes a record's restriction on an upload record yet, so a file version's hiding is checked in the file projection's tests.

## 11. Search

*Sources: [0014](../decisions/0014-caches-and-search.md) §7, §8, §10.*

### 11.1 Indexes and fields

*Sources: [0014](../decisions/0014-caches-and-search.md) §7; [0019](../decisions/0019-discussions.md) §11; [0038](../decisions/0038-page-metadata-and-categories.md) §12; [0039](../decisions/0039-files-and-media.md) §19; [0042](../decisions/0042-template-expansion-and-parsoid.md) §17; [0045](../decisions/0045-table-content-model.md) §12; [0049](../decisions/0049-boards.md) §12; [0051](../decisions/0051-page-redirects.md) §5; [0053](../decisions/0053-mirrored-pages.md) §7; [0060](../decisions/0060-scopes.md) §10; [0061](../decisions/0061-sprints-and-tasks.md) §11; [0064](../decisions/0064-entityschema-and-validation.md) §7; [0065](../decisions/0065-mediainfo-captions-and-commons.md) §4; [0066](../decisions/0066-lexemes.md) §5; [0069](../decisions/0069-synchronized-talk-pages.md) §10; [0082](../decisions/0082-source-form-and-the-shared-view.md) §1, §2, §5.1.*

**Two indexes, one query.**

| Index | One document per | Fields |
|---|---|---|
| `entities` | Entity in the resolved view, under the ID its source wrote: local, foreign and keyed, of every type | `id`, `type`, `provider`, `namespace` (MediaWiki number); `cluster_id`; `labels.{lang}` with `.prefix` and `.near_match` subfields; `labels_all`; `descriptions.{lang}`; `aliases.{lang}`; `key`, `key_ulabel` and `key_parents` for keyed types; `statement_keywords`; `sitelink_count`, `statement_count`, `incoming_links`; `resolved_version`; on a shared document, `tenant_overlaid` (§7) |
| `pages` | Document page that is not deleted | `page_id`, `namespace`, `title` with `.prefix`, `text` (the content model rendered to plain text; for `wikitext`, the rendered text after expansion, and `source_text` the source, [0042](../decisions/0042-template-expansion-and-parsoid.md) §17), `content_model` (a content model registry ID; threads are `triplespace-thread`, [0041](../decisions/0041-content-models.md) §10), `origin`, `latest_offset`, `categories` (for `incategory:`) and `statement_keywords` over the page's statements (for `haswbstatement:`, [0038](../decisions/0038-page-metadata-and-categories.md) §12), `redirect_titles` (the titles of the page's redirects, [0051](../decisions/0051-page-redirects.md) §5; redirect pages themselves are not documents unless broken or external) and `short_description` ([0055](../decisions/0055-templatestyles-templatedata-and-page-properties.md) §6) |
| `pages-{repo}` | A page a repository in `mirror` mode holds, one shared index per repository at instance scope ([0053](../decisions/0053-mirrored-pages.md) §7) | `title`, `text` (the HTML stripped), `categories`, `redirect_titles`, `origin`; searched beside the tenant's `pages` index when `search.inherited` is on |

Field semantics follow WikibaseCirrusSearch where a field exists there, so that its analysis configuration, its query builders and its ranking can be reused or compared:

- **`labels.{lang}`** holds the label and the aliases for that language, so a prefix match finds either. Language analyzers come from the same analysis configuration CirrusSearch uses, including the ICU plugin.
- **`labels_all`** holds every label and alias in every language, for a query with no language or a language with no label.
- **`statement_keywords`** holds `P31=Q5`-style tokens for item-valued and external-id statements in the resolved view, in source form, so `haswbstatement:` works; a `haswbstatement:` constant that names a clustered entity is expanded to the member set at query time, as every entry point expands its input ([04](04-entities-and-identifiers.md)). Properties excluded from it are registry configuration. On `pages` it covers the page's statements, so `haswbstatement:P40=Q812` finds the pages tagged for cleanup, whether the tag is asserted or projected ([0038](../decisions/0038-page-metadata-and-categories.md) §12).
- **`incoming_links`** is the reference count of §4.2 (`view.entity_ref_count`), summed over the cluster. `sitelink_count` and `statement_count` are read from the resolved JSON.
- **Keyed types** ([0009](../decisions/0009-keyed-entity-types-and-domain.md)): `id` is the prefixed ID, `domain:en.wikipedia.org`, as everywhere an entity ID appears ([0017](../decisions/0017-entity-id-grammar.md) §4); `key` keeps the bare key in its A-label form, `key_ulabel` the display form, and `key_parents` is the list of the key and every parent by removing labels from the left, so `wikipedia.org` matches `en.wikipedia.org` and a search for a zone finds its hosts. This is the DNS hierarchy of 0009 §5, made searchable.
- **Results collapse by cluster.** Every document carries `cluster_id`, maintained by the cluster projection and bounded by members, never by referrers; `wbsearchentities` and the search page return one result per cluster, the member the consumer's preference selects ([18](18-api.md)). A search for any member's ID is a `/resolve`, not a search, since every entry point accepts any member.

**What each page kind indexes.**

- **Threads.** A thread is one document in the `pages` index: subject plus post text, with the `Thread` namespace; hidden and erased text is not indexed, and the document is re-sent with the thread's latest revision ID as its external version ([0019](../decisions/0019-discussions.md) §11). A thread's document gains the IDs of all its attachments as a field, so a search can be limited to a board or talk page ([0049](../decisions/0049-boards.md) §12). Foreign threads are documents in the repository's `pages-{repo}` index with the thread fields, so a talk-page search covers both ([0069](../decisions/0069-synchronized-talk-pages.md) §10).
- **Redirects.** A redirect page is not indexed as a document. Its title is added to its target's document in the `pages` index, in a `redirect_titles` field, as CirrusSearch's `redirect` field does, so that a search for *Heart attack* finds *Myocardial infarction* and the suggester offers the redirect title with "→ Myocardial infarction". Broken and external redirects are indexed as documents of their own, so they can be found and fixed ([0051](../decisions/0051-page-redirects.md) §5).
- **Expanded text.** The `text` field of the `pages` index is the rendered text, as CirrusSearch indexes it, and `source_text` keeps the source. A `hastemplate:` keyword reads `view.transclusion` ([0042](../decisions/0042-template-expansion-and-parsoid.md) §17; the filter half of that section is in [09](09-security-and-moderation.md)).
- **File pages** are documents in the `pages` index like other pages, with the current readable version's fields: `file_media_type`, `file_mime`, `file_size`, `file_width`, `file_height`, `file_resolution`, `file_bits` and `file_text` (text the metadata projection extracts from PDFs and SVGs), supporting CirrusSearch's `filetype:`, `filemime:`, `filesize:`, `fileres:`, `filew:` and `fileh:` keywords. A version that becomes unreadable ([0039](../decisions/0039-files-and-media.md) §8) is removed from the document, as hidden text is. Foreign files are not indexed; a local page annotating a foreign file is ([0039](../decisions/0039-files-and-media.md) §11), with the foreign file's fields ([0039](../decisions/0039-files-and-media.md) §19).
- **Tables** are indexed as pages, with the text of [0045](../decisions/0045-table-content-model.md) §3 ([0045](../decisions/0045-table-content-model.md) §12).
- **Scopes and sprints** index the plain text of their definitions ([0060](../decisions/0060-scopes.md) §3, [0061](../decisions/0061-sprints-and-tasks.md) §3); member lists and tasks are not indexed ([0060](../decisions/0060-scopes.md) §10, [0061](../decisions/0061-sprints-and-tasks.md) §11).
- **Mirrored pages.** In `proxy` mode a foreign page is not indexed: its text is a cache entry, not something the tenant holds. The suggester and `list=prefixsearch` read the title index for served namespaces after the local hits, each row marked with its origin ([0052](../decisions/0052-page-repositories-and-title-inheritance.md) §6), so a reader can reach any inherited title by typing it. In `mirror` mode a repository has one shared index, `pages-{repo}`, at instance scope like a provider's `entities` index, indexing each mirrored page's title, text (the HTML stripped), categories and redirect titles ([0053](../decisions/0053-mirrored-pages.md) §7).

**Other entity types.** The entity index gains lexeme documents with `lemma`, `language`, `lexical_category`, `representation` and `gloss` fields; `wbsearchentities&type=lexeme` matches lemmas and shows "lemma (language, category)" as Wikidata does, `type=form` matches representations and `type=sense` glosses, each returning the part's ID; the search box's entity suggester offers lexemes under their own heading ([0066](../decisions/0066-lexemes.md) §5). Entity schemas index their terms as any entity's and their ShExC text as a plain-text field, and `wbsearchentities&type=entityschema` finds them ([0064](../decisions/0064-entityschema-and-validation.md) §7; the special pages and API of that section are in [21](21-special-pages.md) and [18](18-api.md)). Captions index as the File page's terms ([0065](../decisions/0065-mediainfo-captions-and-commons.md) §1, §4).

### 11.2 Queries

*Sources: [0014](../decisions/0014-caches-and-search.md) §7; [0053](../decisions/0053-mirrored-pages.md) §7.*

| Route | Query |
|---|---|
| `GET /suggest?q=` ([0010](../decisions/0010-site-ui.md) §3) | One `msearch` with a request per kind: items and properties, foreign entities by type, keyed entities, and pages. Entities match `labels.{lang}.prefix` with the viewer's language fallback chain, rescored by `incoming_links` and `sitelink_count`; pages match `title.prefix`. If the input parses as an ID or a key, the title resolver's answer is the first suggestion and the index is not asked for it. |
| `wbsearchentities` | The entity request of `/suggest`, with `type` and `language` as given and the same continuation as Wikibase |
| `list=search` | Full text over both indexes, with `srnamespace` selecting which. Entity results use `labels_all` and `descriptions`; page results use `text` and `title`. `haswbstatement:` is honoured, and `hastemplate:` reads `view.transclusion` ([0042](../decisions/0042-template-expansion-and-parsoid.md) §17). |
| `list=prefixsearch` | `title.prefix` on `pages`, and `labels.{lang}.prefix` on `entities` for entity namespaces |

`list=search` and the search box run one `msearch` across the tenant's `pages` index and the `pages-{repo}` indexes of the repositories it lists in `mirror` mode, local hits first; the `site` setting **`search.inherited`** (`on` by default where a mirrored repository is listed) turns the foreign indexes off for tenants that want search to mean "what this wiki holds" ([0053](../decisions/0053-mirrored-pages.md) §7).

**Sitelinks and resolvers add nothing to the indexes.** A denied host's sitelink is left out of the entity document because it is left out of the resolved view ([0026](../decisions/0026-sitelinks.md) §3); a resolver key is recognised by the title resolver before the index is asked ([0029](../decisions/0029-resolver-namespaces.md) §4), as an ID is.

### 11.3 Indexing is a projection

*Sources: [0014](../decisions/0014-caches-and-search.md) §7; [0056](../decisions/0056-security-model.md) §8; [0083](../decisions/0083-write-path-in-three-tiers.md) §3.; [0115](../decisions/0115-publishing-the-shared-crates.md) §13*

The search indexer is a tier-3 consumer (§6.1), with its own queue, rate and lag, off during bootstrap and bulk modes:

- It consumes the composition event `(id, tenant, resolved_version)`. The indexer reads the composed JSON and the reference count from `view`, builds the document, and sends it in bulk with `version_type: external` and `version: resolved_version`. Out-of-order deliveries are rejected by the index, so retries and parallel workers are safe.
- A page record does the same with `latest_offset`.
- An erased or tombstoned entity or a deleted page is deleted from the index with the same versioning.
- The index holds no moderation-hidden data: no hidden names, no erased bodies, nothing from an internal-only or private graph. Redaction is applied when the document is built, and the erasure path of §9.6 deletes documents. It does hold content under a **confidential** restriction (§11.5).
- **Bootstrap** indexes from `view` in one pass after the set-based composition, with the refresh interval raised and replicas set to zero for the duration, as CirrusSearch's reindex does.
- **Reindexing** into a new index and swapping an alias is the only way a mapping changes. The alias is what queries name.

**Mappings.** The mappings and analysis settings are committed as JSON under `docs/search/`, versioned, and named in the alias, so a running instance can report which mapping it serves. Building a document from the resolved JSON is pure and lives in `scatter-wikibase-fusion` as a function ([0115](../decisions/0115-publishing-the-shared-crates.md) §13), so the audit tooling can produce the same documents without a server.

**Consistency.** The index is eventually consistent with `view`, by the consumer's lag. A suggestion may name an entity whose page has moved on; the page is served from `view`, and the difference is the lag reported by `ops.projection_work`.

### 11.4 Indexes per provider, tenant and repository; farm-wide search

*Sources: [0014](../decisions/0014-caches-and-search.md) §10; [0018](../decisions/0018-tenants.md) §6; [0053](../decisions/0053-mirrored-pages.md) §7; [0082](../decisions/0082-source-form-and-the-shared-view.md) §5.1.*

**Indexes multiply by provider and tenant** ([0018](../decisions/0018-tenants.md) §6): one shared `entities` index per provider, holding that provider's entities as the shared view has them, and one index per tenant holding its local entities and its overlay documents. `/suggest` and `wbsearchentities` run one `msearch` across the tenant's own index and the indexes of its opted-in providers. **A tenant document replaces the shared one in the index**: the overlay projection sets `tenant_overlaid` on the shared document, naming the tenants that have overlaid the entity, and a tenant's query adds a filter excluding shared documents that name it, so the two indexes never return the same entity and no post-query dedup is needed (§7). `incoming_links` on a shared document is the instance-wide count. A repository in `mirror` mode has one shared `pages-{repo}` index at instance scope in the same way ([0053](../decisions/0053-mirrored-pages.md) §7).

**Farm-wide search** ([0028](../decisions/0028-tenancy-policy.md) §9): under `search.farm_wide`, `/suggest` and `list=search` at the farm base run one `msearch` across every tenant's index and every provider index, each hit carrying its tenant, gated to global groups or to everyone by policy. Redaction stays per tenant.

### 11.5 Restricted content, with a filter

*Sources: [0056](../decisions/0056-security-model.md) §8; [0014](../decisions/0014-caches-and-search.md) §7.*

**Documents carry `read_enclosures`.** Each document in a tenant's index gains `read_enclosures`: references to the enclosures its target is under (the namespace, the sets `set_member` names, the tenant), empty for a target under no restriction, and never a group list, since a stored group list goes stale when a namespace or set restriction changes or expires (§4.14). At query time the server evaluates from L0 which enclosures the principal satisfies and adds one filter: `read_enclosures` is empty, or every value in it is among the enclosures the principal may read, which OpenSearch expresses as a `terms_set` query whose `minimum_should_match` is the field's length. Anonymous queries match the empty case only. `/suggest`, `wbsearchentities`, `list=search` and the farm-wide `msearch` all apply it; the Postgres fallback (§11.6) applies the same predicate in SQL.

**Moderation stays out of the index.** A deleted, hidden or suppressed target is not indexed: the moderation kind has no readers who search for it. Only the confidential kind is indexed, so a private wiki's members can search their wiki.

**Consequences for the deployment.** The index holds text that not everyone may read. It is inside the boundary of [0056](../decisions/0056-security-model.md) §10, the server is its only client, and nothing else, no dashboard and no reporting tool, is pointed at it. The per-provider shared indexes hold public form only, because they are built from public data; the per-tenant indexes are where `read_enclosures` is non-empty.

**Re-indexing.** A `read` ACL change on a target re-indexes that target's document through the tier-3 visibility consumer (§4.14) on the trigger of §9.6, with the same versioning §11.3 uses, and a document whose target becomes moderation-hidden is deleted; a change on an enclosure rewrites no document, since the enclosure is evaluated at query time.

### 11.6 Postgres fallback

*Sources: [0014](../decisions/0014-caches-and-search.md) §8; [0056](../decisions/0056-security-model.md) §8; [0082](../decisions/0082-source-form-and-the-shared-view.md) §2, §6.*

Where OpenSearch is absent, the same routes are served from Postgres:

| Route | Fallback |
|---|---|
| `/suggest`, `wbsearchentities` | `view.term` with the `term_prefix` index (§4.3), partial over the tenant's rows: `lower(text) LIKE lower($q) || '%'` over labels and aliases in the requested language and its fallbacks, collapsed by `cluster_id`, ordered by references |
| `list=prefixsearch`, and pages in `/suggest` | `view.page`, a case-insensitive prefix of the title within the namespaces asked for |
| `list=search` | A `tsvector` column on a `view.page_text` table with a GIN index, together with the title prefix; entities by `term_prefix` for an entity namespace named in `srnamespace` |

**Entities.** The languages read for a requested language are itself, each shorter prefix of its code (`de-at`, then `de`), then `mul` and `en`; `strictlanguage`, and `mul` itself, read the one language. `/suggest` takes the whole chain from its caller, as `GET /labels` does, and reads the site's language this way where none is given. A result is one per identity cluster: the cluster's canonical member ([04](04-entities-and-identifiers.md) §4) where the caller may read it, else the member that matched; it carries the text that matched, whichever member's it was, and its own label and description. An exact match of the whole text comes first, then the entities that most entities refer to, then the shorter text. The count is the reference counter of §4.2: `view.entity_ref_count` for the tenant and for the shared rows, summed over the result's cluster; it lags an edit by the worker (§4.3). Each candidate's count costs index lookups only: one in no cluster counts its own references, and a clustered one finds its members through `entity_cluster` (§4.2), so a search that ranks all 2,000 candidates reads no table whole. The ranking is among the 2,000 best-matching terms, exact and shortest first: without an index ordered by the count, ordering every entity that begins with a letter by it is a scan, which is what the search index (§11.1) is for. Mirrored entities are found with local ones, through the shared rows of `view.term`, which hold a mirrored entity's terms in the instance's term languages (§5).

**Pages.** `view.page_text` holds one row per page: the words of its title, without the namespace, at weight A, and of its latest stored text at weight D, in Postgres's `simple` configuration, which lower-cases words and does nothing else. The page projection writes it with the page's links, on every revision and move; it is log-replayed with `view.page`. Only the first 256 KiB of a text are indexed, which keeps any page under the megabyte a `tsvector` may hold; what a longer page says after that is not found by its words. `list=search` matches a page whose row holds every word asked for (`websearch_to_tsquery`: quoted phrases, `or`, `-word`), or whose title begins with the text; an exact title leads, then a title that begins with the text, then the rank of the words, the title's above the text's. `srwhat=title` matches titles alone and `srwhat=text` words alone. Redirects are not listed. `srnamespace=*` means every namespace that holds document pages, as it does for `list=prefixsearch`; entities are listed, before pages, only for an entity namespace it names. A page's `snippet` is cut from its stored text around the first word found, with tags, link brackets, emphasis and heading marks taken out; the fallback does not render the page. `list=prefixsearch` does not search the entity namespaces: entities are found by their labels ([19](19-site-ui.md) §2.1).

**`GET /suggest?q=&language=&limit=`** answers `{q, language, goto?, groups}`. `groups` holds, in the order items, properties, domains, pages, each kind that has a hit as `{kind, hits}`, with at most `limit` hits (4 by default, 20 at most). An entity hit is `{id, title, label?, description?, match: {type, language, text}}`, with `provider` naming the provider of a foreign ID; a page hit is `{title, ns, pageid}`. `goto` is present when the text names an entity by its ID, its title or the bare key of a Domain, resolved through its cluster to the member the site shows, or else is the exact title of a document page, however cased; it is found without the term index (§11.2). The OpenAPI document holds the schema.

**Restrictions.** The fallback leaves out what the index's filter leaves out (§11.5), and a `read` restriction on a graph is among them: an entity it hides from the caller is not a result, whichever route asked ([0056](../decisions/0056-security-model.md) A30). The graph serving an entity is read from `view.entity_source`: `local` where the tenant holds the entity, else the first mirror graph that does (A31).

The fallback has no `haswbstatement:`, no ranking beyond the above, and no analysis. It is the **small profile's** search: `term_prefix` is partial over local entities and overlays, so it is small on every profile and part of the schema everywhere, but the large profile never reads it, and an instance holding a full mirror has no prefix index over mirrored terms at all; `wbsearchentities` at Wikidata scale is the search index. The profile table of [0013](../decisions/0013-postgres-storage.md) §11 (in [22](22-crates-and-stack.md)) defines the sizes. `meta=siteinfo&siprop=triplespace` ([0012](../decisions/0012-api-requirements.md) §4) reports `search: opensearch` or `search: postgres` so the UI knows which features to show. The fallback applies the restriction of §11.5 after the scan: each hit's visibility set is computed at read time ([0056](../decisions/0056-security-model.md) §2) and a hit the principal may not read is dropped before paging; a cluster member the principal may not read neither matches nor stands for its cluster. No visibility column is added to `view.term`, `view.page` or `view.page_text`; the fallback is for instances small enough that the wider scan does not matter. **A search is bounded and goes with its request.** Its queries run for at most 10 seconds, and are cancelled in Postgres when that passes or when the request is dropped, as a type-ahead box drops each search the next keystroke supersedes; dropping the request alone would leave the query running and holding its connection. A search stopped by the limit answers `ts-search-timeout`, as an Action API error from `wbsearchentities`, `list=prefixsearch` and `list=search`, and with status 503 from `/suggest`. `/suggest` is public for a caller without credentials and private otherwise, and carries the `Cache-Tag` of each entity it names.

## 12. The cache and index catalogue

*Sources: [0014](../decisions/0014-caches-and-search.md) §4, §10; [0018](../decisions/0018-tenants.md) §6; [0019](../decisions/0019-discussions.md) §11; [0024](../decisions/0024-subsidiary-accounts.md) §10; [0025](../decisions/0025-oauth-server.md) §8; [0028](../decisions/0028-tenancy-policy.md) §12; [0030](../decisions/0030-edit-filters.md) §11; [0031](../decisions/0031-property-constraints.md) §5; [0039](../decisions/0039-files-and-media.md) §20; [0049](../decisions/0049-boards.md) §12; [0051](../decisions/0051-page-redirects.md) §5; [0052](../decisions/0052-page-repositories-and-title-inheritance.md) §8; [0053](../decisions/0053-mirrored-pages.md) §7; [0056](../decisions/0056-security-model.md) §7, §14; [0058](../decisions/0058-packed-record-storage.md) §11; [0060](../decisions/0060-scopes.md) §10; [0061](../decisions/0061-sprints-and-tasks.md) §11; [0069](../decisions/0069-synchronized-talk-pages.md) §10.*

The ADRs after 0014 add to the layers of §9.2 without adding a layer. This section is the index, so that erasure (§9.6) and the privacy test have one list to walk. The first rows of each table are [0014](../decisions/0014-caches-and-search.md) §4's; the rest are the rows of [0014](../decisions/0014-caches-and-search.md) §10 and the "Caches" trailers of later ADRs, with the entries 0014 §10 does not list marked.

### 12.1 L1 keys

*Sources: [0014](../decisions/0014-caches-and-search.md) §4, §10; [0018](../decisions/0018-tenants.md) §6; [0019](../decisions/0019-discussions.md) §11; [0039](../decisions/0039-files-and-media.md) §20; [0049](../decisions/0049-boards.md) §12; [0051](../decisions/0051-page-redirects.md) §5; [0056](../decisions/0056-security-model.md) §7; [0060](../decisions/0060-scopes.md) §10; [0061](../decisions/0061-sprints-and-tasks.md) §11; [0069](../decisions/0069-synchronized-talk-pages.md) §10; [0082](../decisions/0082-source-form-and-the-shared-view.md) §3; [0083](../decisions/0083-write-path-in-three-tiers.md) §2, §6; [0087](../decisions/0087-account-registration-and-challenges.md) §4; [0089](../decisions/0089-the-auth-host-and-instance-logins.md) §2, §5, §9; [0119](../decisions/0119-the-shared-cache-in-valkey.md) §3, §6; [0119](../decisions/0119-the-shared-cache-in-valkey.md) A5; [0119](../decisions/0119-the-shared-cache-in-valkey.md) A8; [0119](../decisions/0119-the-shared-cache-in-valkey.md) A9, A10, A11.*

Every key below is written with the instance-wide cache epoch in front of it, `c{epoch}:` (§9.4), omitted here for brevity; a projection rebuild bumps it and every key before it is unreachable. A segment of free text, such as `sug:`'s `{q}`, is written with `%` and `:` percent-encoded and glob metacharacters escaped, so that it stays one segment wherever it stands and two keys never collide; a hashed segment, such as `prov:`'s last, is 16 hex digits of SHA-256, the same on every server and Rust release ([0119](../decisions/0119-the-shared-cache-in-valkey.md) A11).

| Key | Value | TTL ceiling | Added by | In 0014 §4 or §10 |
|---|---|---|---|---|
| `e:{id}:{gen}:{ver}` | The entity's composition in source form, compressed: the resolved entity with its derived terms, its page fields, its cluster's canonical member and how it is held, from which who may read it is decided and the served JSON built, rewritten to the consumer's preferred ID form, on every read (§9.3). Written by the read that composed it, on a miss; one entry serves every reader, so it is keyed as the public form; `{gen}` and `{ver}` name the tenant's row and the shared view's, `{tenant}.{shared}`, since what is served is composed from both ([0119](../decisions/0119-the-shared-cache-in-valkey.md) A5). For a tenant with no row of its own, which reads the shared row (§7), the entry is the shared view's, composed under the instance policy, and kept once for every such tenant under the shared key, `c{epoch}::e:{id}:{gen}:-:{ver}` of the shared row alone ([0119](../decisions/0119-the-shared-cache-in-valkey.md) A8) | 24 h | [0014](../decisions/0014-caches-and-search.md) §4 | Yes |
| `t:{lang}:{id}:{gen}:{ver}` | Label and description in one language; the label cache that serves every language `view.term` does not hold, read from the record body (§4.3). A shared key, of the shared row, since only a mirrored entity's record holds such languages and a tenant with no row reads the shared view; written, on a miss, for every language the read asked of the entity at once, from its `e:` entry; the entries one request asks for are read in one round trip ([0119](../decisions/0119-the-shared-cache-in-valkey.md) A8) | 24 h | 0014 §4 | Yes |
| `prov:{id}:{gen}:{ver}` | The provenance response ([0003](../decisions/0003-statement-ui.md) §6, [0012](../decisions/0012-api-requirements.md) §5). Always the tenant's key, with a last segment hashing what can change with no new version: each graph's sync time, upstream version and job, and the frontier of the tenant's table of names ([0119](../decisions/0119-the-shared-cache-in-valkey.md) A8) | 24 h | 0014 §4 | Yes |
| `p:{pageid}:{gen}:{offset}:{epoch}:{renderer}:{lang}` | Rendered HTML of a document page; `{epoch}` is the render epoch ([0042](../decisions/0042-template-expansion-and-parsoid.md) §10). A followed redirect's view is cached under the **target's** key, since its HTML is the target's with a notice whose text is the request's title; the notice is added outside the cached fragment ([0051](../decisions/0051-page-redirects.md) §5) | 24 h, or the render's `expires_at` if sooner | 0014 §4 | Yes |
| `d:{partition}:{offset}:{id}:{gen}` | A structured diff ([0012](../decisions/0012-api-requirements.md) §7): the part of a change's answer every reader shares, with the revision's comment and actor as stored; whether its content is hidden, its hidden parts and an author an `actor` ACL hides are worked out on every read, so the key is the public form's, as `e:`'s is. `{id}` is the entity the change is asked about, whose read decision and generations the entry was found under, so that a record is never served under another entity's URL, and an entry is served only as a change of that entity ([0119](../decisions/0119-the-shared-cache-in-valkey.md) A10; [0118](../decisions/0118-enforcement-below-the-handler.md) §1). `{gen}` is that entity's, the tenant's row and the shared view's, `{tenant}.{shared}`; a record never changes, so there is no version ([0119](../decisions/0119-the-shared-cache-in-valkey.md) A9). The record leads the key, so `record:{partition}:{offset}` deletes every entity's entry of it (§9.6 step 2) | 24 h | 0014 §4 | Yes |
| `sug:{lang}:{kinds}:{q}` | A suggestion list ([0012](../decisions/0012-api-requirements.md) §5): `{lang}` the language chain joined with `\|`, `{kinds}` every kind at the route's limit (`all.{limit}`), its `{vis}` the reader's index (§9.4; [0119](../decisions/0119-the-shared-cache-in-valkey.md) A9) | 60 s | 0014 §4 | Yes |
| `up:{provider}:{id}:{from}:{to}` | Upstream edits fetched live ([0012](../decisions/0012-api-requirements.md) §6) | Configured; minutes | 0014 §4 | Yes |
| `rl:{class}:{key}` | Rate-limit counters, the key being the actor key or, for anonymous requests, the address key: the IPv4 address or the IPv6 /64 ([07](07-actors-and-accounts.md) §6.3; [0087](../decisions/0087-account-registration-and-challenges.md) §4) | The limit window | 0014 §4 | Yes |
| `authr:{handle hash}`, `authc:{code hash}` | A tenant's request at the auth host's `/auth/authorize`, and a login code ([0089](../decisions/0089-the-auth-host-and-instance-logins.md) §5) | 10 min; 60 s | [0089](../decisions/0089-the-auth-host-and-instance-logins.md) §5 | Yes |
| `fp:{repo}:{ns}:{title}:{revid}` | A page repository's bundle: rewritten HTML and metadata ([0053](../decisions/0053-mirrored-pages.md) §4). The key has no tenant segment: a repository is instance-level and its stored rewrite is tenant-independent, so one bundle serves every tenant that selects the repository and the tenant pass is applied at serve time ([13](13-mirrored-pages.md)) | The repository's `cache_ttl`, or until an event purges it | 0014 §4 | Yes |
| `css:{pageid}:{gen}:{offset}` | The sanitized form of a `sanitized-css` page ([0055](../decisions/0055-templatestyles-templatedata-and-page-properties.md) §2) | 24 h | 0014 §4 | Yes |
| `post:{revid}:{gen}:{offset}` | A rendered post; `{offset}` is the record holding its current text. Not kept yet: a post's rendering depends on the pages and entities it links and the templates it expands, which move no key it names, so it waits with `p:` on the render manifest and epoch of [0042](../decisions/0042-template-expansion-and-parsoid.md) §10 ([0119](../decisions/0119-the-shared-cache-in-valkey.md) A9) | | [0019](../decisions/0019-discussions.md) §11 | Yes |
| `th:{pageid}:{gen}:{revid}` | A thread, keyed by its page ID and latest revision ID; without its rendering, which `html=1` adds on every read. Its `{vis}` takes the L0 epoch (§9.4; [0119](../decisions/0119-the-shared-cache-in-valkey.md) A9) | 24 h | 0019 §11 | Yes |
| `tp:{pageid}:{gen}:{listing}` | A talk page's thread listing, keyed likewise by the talk page ID; `{listing}` is the **listing version**, the maximum activity ID over the threads attached to the page, local and foreign ([0049](../decisions/0049-boards.md) §12, [0069](../decisions/0069-synchronized-talk-pages.md) §10), computed in Postgres at read time, so a thread record or a followed `put` makes the old entry unreachable with no purge. Built as a digest of every thread attached with its latest record, generation, deletion, home and pin, since a detached thread would let a maximum fall back to a version already kept; its `{vis}` takes the L0 epoch ([0119](../decisions/0119-the-shared-cache-in-valkey.md) A9) | 24 h | 0019 §11 | Yes |
| `t:`, `e:`, `prov:` and the rest of 0014 §4 | Gain a tenant component where the value is tenant-specific, and omit it where the value is shared | | [0018](../decisions/0018-tenants.md) §6 | Yes |
| `e:`, `t:`, `prov:`, `p:`, `d:`, `sug:`, `css:` | Gain a `{vis}` segment after `{gen}` (§9.4): `-{epoch}` for the public form of a tenant key, `-` for a shared key | | [0056](../decisions/0056-security-model.md) §7 | Yes (§4) |
| `fi:{tenant}:{page id}:{gen}` | A file's imageinfo | | [0039](../decisions/0039-files-and-media.md) §20 | Yes |
| `rf:{repo}:{name}` | A foreign file's imageinfo | The repository cache TTL | 0039 §20 | Yes |
| `ld:{tenant}:{pageid}:{gen}:{offset}` | A parsed data module ([0043](../decisions/0043-lua-modules.md) §6) | | [0042](../decisions/0042-template-expansion-and-parsoid.md) §10, [0043](../decisions/0043-lua-modules.md) §6 | Yes |
| `sc:{page id}:{definition revid}:{listing}` | A scope's member pages, `{listing}` being the listing version (the maximum activity ID over the members) at the last recomputation; the scope page itself follows the page rules | | [0060](../decisions/0060-scopes.md) §10 | **No** |
| `sp:{page id}:{definition revid}:{listing}` | A sprint page's counts and leaderboard, `{listing}` being the maximum activity ID over the sprint's tasks; the one hot key here, cached at L1 to absorb a busy drive | `sprints.cache_ttl` (default 30 s) | [0061](../decisions/0061-sprints-and-tasks.md) §11 | **No** |

Listing keys (`tp:`, `sc:`, `sp:`) are versioned like every other key: the listing version replaces the tag purges on ordinary writes, so principles 1 and 4 of §9.1 hold for them; tag purges remain for erasure and hiding (§9.6).

### 12.2 L0 entries

*Sources: [0014](../decisions/0014-caches-and-search.md) §2, §10, A38, A39; [0023](../decisions/0023-moderation.md) §10; [0028](../decisions/0028-tenancy-policy.md) §12; [0030](../decisions/0030-edit-filters.md) §11; [0031](../decisions/0031-property-constraints.md) §5; [0039](../decisions/0039-files-and-media.md) §20; [0056](../decisions/0056-security-model.md) §7, §14; [0058](../decisions/0058-packed-record-storage.md) §11; [0118](../decisions/0118-enforcement-below-the-handler.md) A19.*

Beside the registries and role maps, property data types, cluster canonical IDs, hot-language labels and current versions of §9.2, all small, all invalidated by the record that changes them: the current ACLs of a target and its enclosures, including the `statement` and `property` targets ([0023](../decisions/0023-moderation.md) §2, §10); the compiled CEL rule of every enabled filter ([0030](../decisions/0030-edit-filters.md) §11); the parsed constraints of a property, keyed by its `resolved_version` ([0031](../decisions/0031-property-constraints.md) §5); the class chain walked by a *type* constraint check, to its depth limit ([0031](../decisions/0031-property-constraints.md) §2); the farm-account join behind global groups and blocks, per session ([0028](../decisions/0028-tenancy-policy.md) §12); the fragment cache of packed storage (§9.5); `file_block` held whole, since it is small and read on every request ([0039](../decisions/0039-files-and-media.md) §20); a session's effective permissions and group memberships, for seconds, the subset test of [0056](../decisions/0056-security-model.md) §6 and the visibility set of recently read targets, per target version and tenant epoch ([0056](../decisions/0056-security-model.md) §7, §14).

**How an entry learns of a change** ([0014](../decisions/0014-caches-and-search.md) A38, A39). L0 is in each server process, and the record that changes an entry may be applied in another, so each entry is held on one of two terms:

- **What a moment's staleness cannot harm** (clusters, links, blocks and retired IDs; the tenant's registry, its table of names included) is dropped on notice. The projection that changes it says so on the Postgres channel `ts_l0`, `cluster:{tenant}` or `registry:{tenant}`, in its own transaction, so the notice is delivered when the change commits and not at all if it rolls back. Each server process holds a connection listening on the channel and drops the tenant's entries; a notice for the shared view, which has no tenant, drops every tenant's, and a registry notice drops the tenant's clusters too, since its reconcile policy decides them. These entries are served only while the listener is connected: before it first connects, and from losing its connection until it has connected again and dropped everything, a read asks Postgres. An answer read while a change was being handled is not stored. The bound on staleness is the notice's delivery, a few milliseconds after the commit.
- **What staleness would harm** (the ACLs of a target and its enclosures, the tenant's enclosing ACLs and each set's members, which the chain and its index both read (09 §9.2), the sets a page or entity is in, and the principals for whom nothing on the tenant is hidden, 09 §5.3) is keyed by the tenant's **L0 epoch**, `ops.visibility_epoch.l0_epoch`. The ACL projection moves it on in the transaction that changes an ACL or a set's members, and on a reset; a restore sets it, with the visibility epoch, to the restore's time. A request reads it once, on its first question about ACLs, and asks only for entries held under it, so a change is seen by every process from the moment it commits, and by the next request of the one that made it. Rows read after the epoch are at least as new as it, so an entry is never older than its epoch and no guard against races is needed. The new epoch is the clock in microseconds, or one past the old where that is ahead, so a tenant made again under a dropped one's slug never reaches an epoch whose entries a process still holds; with no row the epoch is 0. These entries are served whether or not the listener is connected. A request that changes an ACL and then reads it reads through its own connection, not L0. Of the hidden set, only the empty answer is held, and only for a principal that no enclosing ACL of the tenant refuses, by its groups, the groups it reads as and is excluded from, and whether it holds `read` ([0118](../decisions/0118-enforcement-below-the-handler.md) A19): a non-empty one also moves with pages and threads written under what it hides, and so does one that is empty only because nothing is yet under a restriction that refuses the principal.

Partition rows are fixed at creation and need neither. The write path's unit of work never reads L0: it reads the rows it has just written, and answers from Postgres and its own cache (§6.1). Each cache holds at most 100,000 entries, the least recently used going first.


### 12.3 Valkey keys that are not caches

*Sources: [0014](../decisions/0014-caches-and-search.md) §4, §10; [0024](../decisions/0024-subsidiary-accounts.md) §10; [0025](../decisions/0025-oauth-server.md) §8; [0030](../decisions/0030-edit-filters.md) §11; [0083](../decisions/0083-write-path-in-three-tiers.md) §1; [0087](../decisions/0087-account-registration-and-challenges.md) §2, §3, §4; [0119](../decisions/0119-the-shared-cache-in-valkey.md) §3, A3; [0119](../decisions/0119-the-shared-cache-in-valkey.md) A6.*

`lock:{key}`, the lock on computing the cache key `{key}` between servers, whose value is its holder's token, released only by that holder and otherwise at its five-second TTL (§9.4); it begins with neither prefix, so no purge's pattern finds it. `rl:filter:{id}:{key}`, a filter's throttle counter with the filter's window as TTL ([0030](../decisions/0030-edit-filters.md) §4, §11); `oauth:code:{hash}` and `oauth:device:{hash}`, authorization and device codes with a ten-minute TTL ([0025](../decisions/0025-oauth-server.md) §8). The rate-limit counters `rl:{scope}:{key}` (`{key}` beginning `{tenant}:` for the classes counted per tenant, `read` and `createaccount`) have the classes and windows of the site policy of [0024](../decisions/0024-subsidiary-accounts.md) §5 (`edit`, `create`, `move`, `link`, `job`, `read`, `stream`, `atom`, `upstream`, `notify`, `account`, `createaccount`), keyed by actor key or, for anonymous requests, by address key, the IPv4 address or the IPv6 /64 ([0087](../decisions/0087-account-registration-and-challenges.md) §4); counters are Valkey keys, never rows ([0024](../decisions/0024-subsidiary-accounts.md) §10). The `createaccount` class joins them, counted by address key whoever the caller is. `ch:{tenant}:{mac}` marks a challenge spent until its expiry, and `ch:{tenant}:bad:{key}` and `ch:{tenant}:badu:{account}` count failed `password` logins by address key over 5 minutes and by account, its name lower-cased since the account named may not exist, over 10 minutes, for the `badlogin` trigger ([0087](../decisions/0087-account-registration-and-challenges.md) §2, §3; [07](07-actors-and-accounts.md) §2.6). Each counter's window starts at its first act and is its TTL. The `read` class is counted for authenticated principals only once a per-process count passes a quarter of the limit ([0119](../decisions/0119-the-shared-cache-in-valkey.md) A3), and **never for a response served from L0 or L1**, so a cache hit is not a round trip to Valkey ([07](07-actors-and-accounts.md)). Sessions are not Valkey keys: they are rows of `private.session` (§9.2).

### 12.4 Cache tags

*Sources: [0014](../decisions/0014-caches-and-search.md) §5, §10, A36; [0039](../decisions/0039-files-and-media.md) §20; [0057](../decisions/0057-web-tier.md) §6; [0127](../decisions/0127-one-cache-policy-for-every-response.md) §2, A4.*

Every anonymous API response carries `Cache-Tag: entity:{id}, page:{page id}` for each entity and page it is about (§9.6), and `tenant:{slug}` for the tenant that served it ([0014](../decisions/0014-caches-and-search.md) A36). An Action API answer is about the pages it lists in `query.pages`, an entity's page also by its ID; a thread's answer about the thread and, for a talk page's listing, the talk page and every thread listed, each a page; a record's answer about `record:{partition}:{offset}`, the tag a `read` ACL on the record queues. Lists (`list=allpages`, recent changes, backlinks) are about no page they list and carry the tenant's tag alone, so a page restricted on its own leaves them when their `s-maxage` runs out; a history, a talk page's feed and a title's log are about their page or their entity, and a feed of no one subject is such a list (0127 A4); every rendered page carries a tag for each page and entity in its manifest ([0042](../decisions/0042-template-expansion-and-parsoid.md) §10); every media response carries `blob:{scope}:{h}` and `file:{tenant}:{page id}` ([0039](../decisions/0039-files-and-media.md) §20); a page the web tier composes carries exact tags for its subjects, its render-manifest pages and its tenant only, never for the entities it drew labels from (§10.3). Each tag is a value of one type, derived from the response's subjects by the function a purge of them uses (§10.5).

### 12.5 Search indexes

*Sources: [0014](../decisions/0014-caches-and-search.md) §7, §10; [0018](../decisions/0018-tenants.md) §6; [0053](../decisions/0053-mirrored-pages.md) §7; [0082](../decisions/0082-source-form-and-the-shared-view.md) §5.1.*

| Index | Scope | Holds |
|---|---|---|
| `entities`, one per provider | Instance | That provider's entities as the shared view has them, under their source IDs; public form only; `tenant_overlaid` names the tenants whose own document replaces each |
| `entities`, one per tenant | Tenant | The tenant's local entities and its overlay documents; `read_enclosures` may be non-empty |
| `pages` | Tenant | Document pages that are not deleted, threads, file pages, tables, scope and sprint definitions |
| `pages-{repo}`, one per repository in `mirror` mode | Instance | Mirrored pages and foreign threads |

Thumbnails and proxied foreign bytes are caches kept in the blob store (§8), not in Valkey.

## 13. Stores beside the caches

*Sources: [0014](../decisions/0014-caches-and-search.md) §1, §10; [0028](../decisions/0028-tenancy-policy.md) §12; [0024](../decisions/0024-subsidiary-accounts.md) §10.*

Two stores sit beside Valkey in the deployment without being caches: the email and fediverse delivery queue in `ops` ([0021](../decisions/0021-notifications.md) §8), which is durable and survives a restart; and the rate-limit counters of §12.3.

**The query store** ([0059](../decisions/0059-query-service.md) §4, in [02](02-graphs-rdf-and-query.md)) is instance infrastructure like OpenSearch ([0028](../decisions/0028-tenancy-policy.md) §9): one store holding every public tenant's graphs under their names, isolated at query time by the SPARQL Protocol's dataset. A tenant may instead have an embedded store of its own (`query.isolation = store`), which the `isolated` preset of [0028](../decisions/0028-tenancy-policy.md) §1 selects. A private tenant has no graphs in the shared store ([0028](../decisions/0028-tenancy-policy.md) §12); with `query.isolation = store` it has a store of its own, fed with the form its `tenant` ACL's group may read and queried only by principals that satisfy that ACL, so that it lacks the public endpoint, the stream and the dump and nothing else ([09](09-security-and-moderation.md)).

**A small instance** runs with no shared cache and no search service (principle 5 of §9.1), with the Postgres fallback of §11.6 in place; OAuth codes, request handles and sessions are then held in `private` through `triplespace-accounts` ([0025](../decisions/0025-oauth-server.md) §8). The profiles themselves are in [22](22-crates-and-stack.md).
