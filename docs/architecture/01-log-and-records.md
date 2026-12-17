# 01. Log and records

This chapter describes the append-only log that is Triplespace's source of truth: its partitions and their policies, what a record is (a header the Merkle tree commits to and a body of erasable parts), how records are encoded and hashed, how the tree, segments and signed checkpoints make the log verifiable, and what erasure, compaction, edit conflicts, verification and export mean at the level of the log. It assumes the per-tenant partition layout and the instance partitions from [08](08-tenants-and-instances.md), the Postgres tables and the physical packing of rows from [03](03-storage-caches-and-search.md), the change-set payload and the jobs that write mirror records from [05](05-providers-and-ingest.md), actors and their keys from [07](07-actors-and-accounts.md), permissions and visibility from [09](09-security-and-moderation.md), log events and job records from [16](16-logs-feeds-and-notifications.md), and the API surfaces that expose revision IDs from [18](18-api.md).

## 1. The log and its partitions

*Sources: [0005](../decisions/0005-crate-organization.md) §4.2; [0006](../decisions/0006-log-integrity-and-erasure.md) §1, §4; [0046](../decisions/0046-primary-tenant.md) §4.*

### 1.1 Scope: the log, not the claim

*Sources: [0006](../decisions/0006-log-integrity-and-erasure.md) §1.*

Integrity is specified at the level of the log, not of the claim.

| Concern | Level | Covered here |
|---|---|---|
| Canonical encoding, record hashes, Merkle log, signed checkpoints | Log | Yes |
| Erasure with a verifiable gap | Log | Yes |
| Edit conflicts per entity | Log | Yes (§7) |
| Client signatures, attribution keys, key registration by clients | Claim | No. The attestation part (§2.4) holds them: [0015](../decisions/0015-record-format-and-partition-registry.md) §1 defines the `signature` field and the `key` record, and [0024](../decisions/0024-subsidiary-accounts.md) §4 lets subsidiaries use them |
| Prior-use acknowledgments for each term | Claim | No. The attestation slot has room for them |
| Claim IDs and their preimages | Claim | No. Scatterbase specifies them |

Triplespace's instance key is the only signer of checkpoints and manifests (a client signature in the attestation, §2.4, is in addition). A signed checkpoint means "this instance attests that these records were appended in this order". It does not prove which person wrote a record.

### 1.2 Partitions carry their own policy

*Sources: [0005](../decisions/0005-crate-organization.md) §4.2; [0006](../decisions/0006-log-integrity-and-erasure.md) §2, §3, §4, A57.*

The log is split into partitions by source graph ([0002](../decisions/0002-source-graphs-and-mass-ingest.md), Consequences). A partition is identified by 64 random bits, drawn when the partition is created and never changed ([0018](../decisions/0018-tenants.md) §2), except the instance `config` partition, whose ID is 0, so that the log has an entry point found before the registry it holds is read ([0015](../decisions/0015-record-format-and-partition-registry.md) A74). Each partition has:

- a **history policy** (`full` or `latest`, [0002](../decisions/0002-source-graphs-and-mass-ingest.md) §2): keep every record, or compact to the latest record for each key;
- an **integrity policy:** `logged`, a Merkle log over the whole partition with signed checkpoints, or `hashed`, commitments for each segment only;
- a **segment size** 2^k and the **hash function**, fixed at creation. Changing the hash function means starting a new partition. This release computes SHA-256 only (§3.3), named `sha-256`: a partition is not registered under another, and one whose registry row names another is refused at every read and append, rather than hashed with the wrong function ([0006](../decisions/0006-log-integrity-and-erasure.md) A50).

**A partition has no genesis record.** Its name, hash function, `k`, history policy, integrity policy and export policy are its `graph:` record in the `config` partition ([0015](../decisions/0015-record-format-and-partition-registry.md) §3; [23](23-configuration-and-registry.md)), which the export bundle carries (§8); the partition's first record is an ordinary record at offset 0. In `config` itself that record is the founding record, the `key:` record that registers the instance key or, for a tenant, copies it in (§2.4, §4.3).

Scatterbase's claim partition keeps everything and is `logged`. Triplespace's mirror partitions compact. `scatter-log` supports both from its first release. Adding either one later would change the on-disk format.

The two integrity policies are fixed when the partition is created:

| Policy | What is committed | Compaction | Used for |
|---|---|---|---|
| **`logged`** | Every header, in one Merkle tree for the whole partition, with signed checkpoints (§4) | Never | Triplespace's local and configuration partitions; Scatterbase's claim, meta and server partitions |
| **`hashed`** | Every header, in one Merkle tree for each sealed segment, with a signed manifest for each sealed segment and nothing else | Allowed | Triplespace's mirror partitions; Scatterbase's foreign partition |

**A `logged` partition keeps its full history.** A graph or a partition registered `logged` with history `latest` is refused, and compaction by key, the one way the write path compacts, refuses a `logged` partition; the `LogStore` trait's `compact` deletes the offsets it is given and checks no policy (§1.3) ([0006](../decisions/0006-log-integrity-and-erasure.md) A50).

**`logged` partitions prove that history is complete and in order.** A verifier can show that no record was added, removed, altered or reordered between any two checkpoints. `log.checkpoint` rows exist for `logged` partitions only ([03](03-storage-caches-and-search.md) §2.2).

**`hashed` partitions prove less.** A verifier can show that each record in a sealed segment is unaltered since the segment was sealed. A `hashed` partition has segment manifests and no checkpoints: the "checkpoint" a job writes at its end (§4.2) is the manifest of the last sealed segment plus an unsigned head offset, and the records in the open segment are **uncommitted until the segment is sealed**. A compacted offset keeps its leaf, so a segment's tree and its manifest are unchanged by compaction, and the holes are visible. A verifier cannot show that compaction kept the right records. That limit is deliberate: a mirror's source of truth is upstream, and [0002](../decisions/0002-source-graphs-and-mass-ingest.md) §2 lets a mirror forget.

**Retained mirror entities stay in `hashed` partitions.** They are exempt from compaction ([0002](../decisions/0002-source-graphs-and-mass-ingest.md) §5), but they get no extra commitment. Their durable copy is the record that materializes them into the local graph when the tombstone arrives, and that record is in a `logged` partition.

A mirror with the `full` history policy is still `hashed`. It simply never compacts.

**A partition may be backed by files or by Postgres.** The `segments` backend writes one file per segment. The Postgres backend of [0013](../decisions/0013-postgres-storage.md) §1–2 stores records as rows, and a segment is then the offset range `[n·2^k, (n+1)·2^k)`. Both implement `LogStore`, and export bundles use the file format whichever backend is live. A third, in memory (`scatter_log::memory::MemoryStore`), backs the tests and the conformance suite every backend passes, and is never an instance's store ([0006](../decisions/0006-log-integrity-and-erasure.md) A57).

### 1.3 The `LogStore` trait

*Sources: [0005](../decisions/0005-crate-organization.md) §4.2; [0083](../decisions/0083-write-path-in-three-tiers.md) §1.*

**`LogStore` is asynchronous and transaction-shaped.** Its nine methods (`create_partition`, `partitions`, `head`, `append`, `append_slot`, `read`, `scan`, `erase_parts`, `compact`) return `Send` futures, because an interactive write in Postgres appends and does the rest of the appending transaction, the base check, ID allocation, the written graph's state and the activity row, in one transaction on the async driver ([0083](../decisions/0083-write-path-in-three-tiers.md) §1; [03](03-storage-caches-and-search.md) §6): the Postgres backend implements the trait on a handle that borrows the caller's transaction, so the append composes with everything else in it, and the conformance suite ([0005](../decisions/0005-crate-organization.md) rule 8) exercises the same append the write path uses. The trait needs no runtime (rule 2). The store fills in only the header fields it alone can know, the partition, the offset and the commitment; the caller's `Draft` carries the time, the payload type, the key and the global IDs, which the write path allocates from its own per-tenant sequences in the same transaction ([0013](../decisions/0013-postgres-storage.md) §6, [0015](../decisions/0015-record-format-and-partition-registry.md) §2).

**`append_slot` restores rather than appends.** It writes an existing slot at the next offset, as a restore or a replica does: a record keeps its own header, which must name the partition and that offset, and a compacted slot keeps only its leaf. The Postgres backend runs the append policy (§1.4) on `append` and not on `append_slot`, since a restored record was accepted by the log it came from; a `PgLog` checks with the policy `with_policy` gives it, and with none it checks nothing.

**`create_partition` through the trait carries only the segment layout.** A backend that keeps more about a partition registers it through its own call: Postgres keeps a registry row for each partition, with its tenant, name, graph IRI, history, integrity, export policy and hash ([03](03-storage-caches-and-search.md) §2.1), and `instance create`, `tenant create` and a restore register each partition with its row through `scatter-log-postgres`'s own `create_partition`. Through the trait, Postgres registers an unnamed instance partition, `logged`, `full` and exported internally, which serves the conformance suite and `Genesis::append` in tests; no write path of the product creates a partition that way.

### 1.4 Instance records live in instance partitions

*Sources: [0046](../decisions/0046-primary-tenant.md) §4, A10, A13, A14, A15, A16, A17; [0040](../decisions/0040-instance-prerogatives.md) A11.*

Every record in an instance partition is attested by one of:

- for the records a load or a follower writes into `mirror/*`, `actors/{provider}`, `log/{provider}` and `files/{repo}`, the upstream actor where the source names one, and otherwise the **job's actor** ([0046](../decisions/0046-primary-tenant.md) A13). No load or follower names upstream's editors yet (upstream revision records, §2.6, are not built), so every such record is attested by the job's actor, with the job's ID beside it. That actor is the account of the primary tenant the job was run or queued as (`--subsidiary`), or the instance, `instance:{farm code}`, for a job an operator runs from the shell or queues without naming one: a mirror sync is an instance job, whose actor is the instance ([05](05-providers-and-ingest.md) §3.3);
- a farm account, for its own records in `actors/{farm}`, `accounts/{farm}` and `log/{farm}`, and for what members of global groups write ([0028](../decisions/0028-tenancy-policy.md) §2–3, [0040](../decisions/0040-instance-prerogatives.md) §4);
- the instance, `instance:{farm code}`, with an authority record, for what `instance create` and the provisioner write ([08](08-tenants-and-instances.md) §7.2, §7.4; [0046](../decisions/0046-primary-tenant.md) A10), and for what an operator's act on a tenant writes here, such as a login `password set` creates ([08](08-tenants-and-instances.md) §8.4);
- the instance with no authority record, for what an operator does from the command line in instance partitions, the `instance/act` authority records of [08](08-tenants-and-instances.md) §8.4 among them: the shell has no account to act as ([0046](../decisions/0046-primary-tenant.md) A15);
- a tenant's actor, for three records it writes about itself: the `scatter:v0/keyed-surrogate` mappings its edits commit to the instance `log` ([04](04-entities-and-identifiers.md) §3.4), its own login and binding records in `logins` ([07](07-actors-and-accounts.md) §2.8), which an invited account attests when it accepts its invitation and a new tenant's owner when it is given a password or a login, and the acceptance of the primary role, which an owner of the tenant offered it files in the instance `log` ([08](08-tenants-and-instances.md) §7.5) ([0046](../decisions/0046-primary-tenant.md) A15). The append holds the external bindings to it: an actor other than the operator may bind an identity only to a login that holds its own account, or to one that holds no account yet, which is a login being made in the same unit of work (a new account's, or one an approver makes for a requested account). Which accounts a login holds is read in the appending transaction, so a binding written earlier in it counts; a `local:` key is matched on whichever tenant holds it, since the key does not say which. A login record itself is not checked: it grants nothing until something is bound to it ([0046](../decisions/0046-primary-tenant.md) A17);
- an actor of the primary tenant, for everything else.

An attestation that names no actor is a founding record's, or an upstream author's whom the source hid, which names the job beside it; the second is admitted only in a tenant's partitions and the upstream instance partitions above, never in the instance's own ([0046](../decisions/0046-primary-tenant.md) A17).

**A tenant's entity source is the counterpart.** Its load and its follower write into the tenant's `source/{name}` partition, so they run as one of that tenant's accounts, which `--subsidiary` names and without which the run is refused before it writes: the operator cannot attest there without an authority record ([08](08-tenants-and-instances.md) §8.1). A load or follower queued for the tenant runs as the account it was queued under ([0046](../decisions/0046-primary-tenant.md) A14). Each write path chooses its actor by these rules, and **the append checks them** ([0046](../decisions/0046-primary-tenant.md) A15, A16). Every append in `scatter-log-postgres`'s append family is passed a policy, which judges the record against its partition's tenant and name before anything is written; a refusal fails the append with the reason, and the unit of work with it. The rules of this section and of [08](08-tenants-and-instances.md) §8.1 are that policy, `triplespace-projections`' `attestors`, so `scatter-log-postgres` still knows nothing of tenants; a `PgLog` given none checks nothing, which is for that crate's own tests. The policy knows a tenant's issuer from the leaf of its founding record, so a tenant's records are judged from the first one `tenant create` writes, before its registry entry is projected, and the farm and the primary tenant from `view.registry`; it keeps what it read and reads it again before it refuses anything. Within these rules an instance attestation needs its authority and its signature to be present: the signature is verified where the write path makes it, not again at append. Farm accounts may attest in any instance partition, and in an upstream partition (`mirror/*`, `files/*`, `actors/{provider}`, `log/{provider}`) any actor may, beside the job that wrote the record. A restore (`append_slots`) brings back records a log already accepted and is not judged.

It is the instance counterpart of [0040](../decisions/0040-instance-prerogatives.md) §1's rule for a tenant's partitions. Nothing the instance holds on its own behalf is written into the primary tenant's partitions, so a transfer of the primary tenant moves no records and splits no history.

Two kinds of record go to the instance `log` accordingly:

- **Mirror sync job records** ([0011](../decisions/0011-logs.md) §6.3) are appended to the **instance `log`**, keyed by job ID, as the records of jobs that write instance acts are ([0040](../decisions/0040-instance-prerogatives.md) §4). A mirror sync is an instance action. Tenant bulk jobs stay in the tenant's `log`.
- **OAuth consumer events** (`oauth/propose`, `oauth/update`, `oauth/approve`, `oauth/reject`, `oauth/disable`; [0025](../decisions/0025-oauth-server.md) §5) are to be appended to the **instance `log`**, not the primary tenant's `log` or `log/{farm}`; no OAuth consumer event is written yet ([0046](../decisions/0046-primary-tenant.md) A17).

The instance `log` stays `internal` as a whole ([0039](../decisions/0039-files-and-media.md) §10): no export policy per payload type, and no public dump of it ([0046](../decisions/0046-primary-tenant.md) A9). Its public records (job records, consumer events, the public reasons of authority records) are served at the farm base by the same projections as a tenant's log: `Special:Log`, `list=logevents` and the job pages ([0010](../decisions/0010-site-ui.md) §9). The primary tenant itself, the farm slug and the transfer are in [08](08-tenants-and-instances.md).

## 2. Records

*Sources: [0005](../decisions/0005-crate-organization.md) §4.3; [0006](../decisions/0006-log-integrity-and-erasure.md) §3; [0012](../decisions/0012-api-requirements.md) §2.1; [0015](../decisions/0015-record-format-and-partition-registry.md) §1, §2, §4; [0058](../decisions/0058-packed-record-storage.md) §1.*

### 2.1 A record is a header and a body

*Sources: [0005](../decisions/0005-crate-organization.md) §4.3; [0006](../decisions/0006-log-integrity-and-erasure.md) §3.*

`scatter-log` stores records as a **header** and a **body**.

- **The header** is small, is never erased, and is what the Merkle tree commits to (§2.2). It must not contain personal data.
- **The body** holds everything that might have to be erased: a list of salted **parts**, each erasable on its own; the commitment is the root over their leaves (§2.3).

Who attests a change is kept apart from what the change is. Everything above `scatter-log` reads payloads and never depends on the attestation format.

### 2.2 The header

*Sources: [0006](../decisions/0006-log-integrity-and-erasure.md) §3; [0015](../decisions/0015-record-format-and-partition-registry.md) §2; [0097](../decisions/0097-versioning-and-skins.md) §4.*

The header is a CBOR array, in this order:

| # | Field | Type | Meaning |
|---|---|---|---|
| 0 | Format version | uint | Version of this layout |
| 1 | Partition | uint | 64 random bits, drawn when the partition is created and never changed ([0018](../decisions/0018-tenants.md) §2); 0 for the instance `config` partition (§1.2) |
| 2 | Offset | uint | Position in the partition, starting at 0, with no gaps |
| 3 | Appended at | uint | Microseconds since the Unix epoch, UTC |
| 4 | Payload type | text | For example, `scatter:v0/changeset` |
| 5 | Key | text or null | The entity or subject ID used for compaction and indexing. It must be an identifier, never content. It is an actor key only in the `actors` partitions, where the actor is the record's subject; the actor responsible for a record is in the attestation part (§2.3), never in the header |
| 6 | Body commitment | bstr (32) | `H(0x02 ‖ leaf_0 ‖ … ‖ leaf_{n−1})`, the root over the body's parts |
| 7 | Revision ID | uint or null | The global revision ID of [0012](../decisions/0012-api-requirements.md) §2.1 (§2.5) |
| 8 | Log ID | uint or null | The global log ID of [0012](../decisions/0012-api-requirements.md) §2.1 (§2.5) |
| 9 | Page ID | uint or null | The page ID of the record's key ([0008](../decisions/0008-namespaces-and-document-pages.md) §4, [0013](../decisions/0013-postgres-storage.md) §6) |

Fields 7–9 are assigned in the appending transaction, before the leaf hash is computed, so they are inside the Merkle tree (§2.5).

**Versions** ([0097](../decisions/0097-versioning-and-skins.md) §4). Every reader reads every record ever written: no record is rewritten, so reading what older writers wrote is a requirement on every release, not a property a change may give up. A record format's version describes forward compatibility, whether an older binary can read what a newer one writes. **The format version (field 0) is the header layout's major**: every field is positional and committed, so any change to the header is a new format version. **A payload type's tag carries its major**, `scatter:v0/changeset` being major 0: a change older readers can safely ignore keeps the tag, and one they cannot interpret takes a new one, `scatter:v1/changeset`, both read from then on. **A new major ships first behind a switch, off by default**, in a minor release that reads it and can write it, so that the minor can still be rolled back; the release that writes it by default is a product major ([22](22-crates-and-stack.md) §3.5). Every payload type is at major 0 until the product reaches 1.0. A reader refuses a record at a major it does not read, rather than skipping it as an unknown type: a release rolled back past a new major would otherwise build its projections without what the newer one wrote, and say nothing. The check is made when the header is decoded, for every tag of the form `scatter:v{major}/{name}` against the highest major the release reads for that name, 0 unless `scatter-log` lists another (0097 A19). The switch is built with the first new major. The stored form (§2.7) is never a version.

### 2.3 The body is a tree of erasable parts

*Sources: [0005](../decisions/0005-crate-organization.md) §4.3; [0006](../decisions/0006-log-integrity-and-erasure.md) §3; [0015](../decisions/0015-record-format-and-partition-registry.md) §1.*

**A body is a list of parts.** Every Triplespace payload type has at least these three, in this order, and a type may add more after them; a record may leave off a trailing part its type makes optional. What each type's parts hold is listed in [payloads.md](../api/payloads.md) §9, its writers and readers agree on it, and the store accepts any body of 3 to 256 parts ([0006](../decisions/0006-log-integrity-and-erasure.md) A43):

| # | Part | Holds | MediaWiki's RevisionDelete bit |
|---|---|---|---|
| 0 | **Content** | The payload: a change set, a page operation, an actor record, a log event, an upstream revision (§2.6), a configuration record ([0015](../decisions/0015-record-format-and-partition-registry.md) §3); a claim for Scatterbase | text |
| 1 | **Comment** | The edit summary or comment, as one string. Its parsed form ([0001](../decisions/0001-revision-metadata-rdf.md) §6) is a projection | comment |
| 2 | **Attestation** | Who is responsible, and how: the actor key, the job, the change tags ([0030](../decisions/0030-edit-filters.md) §5), an optional `evidence` field holding a signed remote activity ([0022](../decisions/0022-federation.md) §8), an optional client `signature` (§2.4), and the values the server fills in (§2.4) | user |

**The actor key lives here and nowhere else in the record.** The header never carries it: field 5 is an actor key only for records of the `actors` partitions, whose subject is the actor. `view.activity`'s issuer index therefore filters on the tenant's issuer code read from this part ([03](03-storage-caches-and-search.md) §4.5). The spelling of actor keys is [0079](../decisions/0079-derived-issuer-codes.md) ([07](07-actors-and-accounts.md) §1.1).

The content is also, by payload type, a membership, a block, an ACL ([0023](../decisions/0023-moderation.md) §3), a filter or a filter hit ([0030](../decisions/0030-edit-filters.md) §5). The comment is not in the change-set payload. A payload type with no comment, such as an actor record, carries a null in that part; the slot still exists, so every record has the same shape.

**A part a type adds holds text,** and falls under the content's RevisionDelete bit: hiding a revision's text hides the content part and every part after the attestation, and an erasure names an added part by its name, such as `text` ([0015](../decisions/0015-record-format-and-partition-registry.md) A71).

Payload types that add parts or fix their keys:

- `scatter:v0/page` adds a fourth part, `text`, the page's complete text after the operation, so that an old revision's text can be hidden or erased without touching the operation; a move has none, nor an adopted revision whose source withheld it ([payloads.md](../api/payloads.md) §9.1);
- the thread type adds a fourth part, the post text ([0019](../decisions/0019-discussions.md) §4);
- `scatter:v0/mirrored-page`, in `pages/{repo}`, adds two, `wikitext` and `html` ([0053](../decisions/0053-mirrored-pages.md) §5);
- `scatter:v0/upload`, in `pages`, has the three standard parts; its content part holds the SHA-256 of bytes kept outside the log, so erasing that part is what allows the bytes to be destroyed ([0039](../decisions/0039-files-and-media.md) §2);
- `scatter:v0/task`, in `pages`, has the three standard parts and is keyed to a sprint's page ID; its content part names the rule and subject claimed ([0061](../decisions/0061-sprints-and-tasks.md) §5);
- `scatter:v0/derivation`, in `derived/{source}`, has four parts, the fourth being **evidence**, the page text the statements came from, so that it can be erased on its own; it is keyed by page ID and extractor ([0071](../decisions/0071-derived-statements-from-mirrored-pages.md) §3);
- `scatter:v0/upstream-revision` has an optional fourth text part (§2.6).

**Each part is salted and hashed on its own.** Part *i* is stored as the CBOR array `[salt, bytes]`, where the salt is 16 random bytes. Its leaf is `H(0x04 ‖ i ‖ salt ‖ bytes)`, with *i* as one byte. The body commitment in the header is the root over the leaves in order:

```
commitment = H(0x02 ‖ leaf_0 ‖ leaf_1 ‖ … ‖ leaf_{n-1})
```

Tag `0x02` is the body commitment; `0x04` never appears in the header tree (§3.3).

**The salt keeps erased content from being confirmed.** Without it, anyone holding a header could test a guess at a short erased part, such as a username or a date of birth, by hashing the guess and comparing it with the commitment. Once a part's salt is erased with it, that test is no longer possible; 128 random bits are enough, and there are three salts per record.

**Deduplication uses the content hash** (`0x03`), which is computed over the content part's bytes alone, without its salt. It lives in indexes such as the version cursor, which are projections, never in the header. Erasing a record removes its content hash from those indexes too (§5).

**Scatterbase** declares its own part list for its claim payload type: the claim, the attribution, the client signature, the server signature and, later, prior-use acknowledgments. The root rule is the same, so the same `verify` checks both products.

### 2.4 The attestation

*Sources: [0005](../decisions/0005-crate-organization.md) §4.3; [0006](../decisions/0006-log-integrity-and-erasure.md) §3, A37, A52; [0015](../decisions/0015-record-format-and-partition-registry.md) §1; [0079](../decisions/0079-derived-issuer-codes.md) §4; [0083](../decisions/0083-write-path-in-three-tiers.md) §6.*

**The attestation is in the body because it can identify people.** In Triplespace it is a CBOR map holding the actor and the job ([0002](../decisions/0002-source-graphs-and-mass-ingest.md) §8.3), the change tags ([0030](../decisions/0030-edit-filters.md) §5), a client `signature`, and, for a post that arrived from the fediverse, the signed remote activity as `evidence` ([0022](../decisions/0022-federation.md) §8); the instance key is the only signer of checkpoints and manifests, and an actor may additionally sign its own record. In Scatterbase it holds the attribution and the client and server signatures, and it can later hold prior-use acknowledgments. Nothing below the claim level reads it.

**Server-filled values never enter a client-signed part.** A value the server mints into a record while appending it, such as a thread's talk-page ID and suffixed title ([0019](../decisions/0019-discussions.md) §2; [14](14-discussions.md)) or a sync job's `n` ([0053](../decisions/0053-mirrored-pages.md) §5; [13](13-mirrored-pages.md)), is carried in the attestation map, so that the content and comment parts stay the bytes the client submitted and a client signature over them verifies. The same holds for a decision the write path makes from the state of another partition at append time, autopatrol from the actor's memberships ([09](09-security-and-moderation.md) §6.4) or the operator of a transfer ([07](07-actors-and-accounts.md) §4.4): the decision is written into the attestation map, and the projection reads it there rather than reconstructing "as of" across partitions, which a vanish could make unreconstructible ([0083](../decisions/0083-write-path-in-three-tiers.md) §6).

**Client signatures.** The attestation map may carry a **`signature`** field: `{key: <key ID>, alg: "ed25519", sig: <64 bytes>}`, a signature by the *actor's own key* over `H(0x05 ‖ H(0x03 ‖ content) ‖ H(0x03 ‖ comment))`, where `0x03` is the content hash and `0x05` is a domain tag that never appears in the header tree (§3.3). The preimage is the canonical bytes of the two parts before the server salts them, so a client that produces canonical CBOR can sign what it submits and a verifier holding the record can check it; erasing either part makes the signature unverifiable. **Keys are actor records:** a `scatter:v0/key` record in the tenant `actors` partition, keyed by the actor, whose content holds the key ID (the Base32z hash of the public key), algorithm, public key and validity; a later record rotates or revokes it. The server verifies a submitted signature against the actor's current key before appending and refuses a mismatch with `ts-bad-signature`; `verify` (§8, level 2) checks every present signature against the key records in the bundle. Which actors may hold keys, and how they sign, is [0024](../decisions/0024-subsidiary-accounts.md) §4: subsidiaries. The instance key (§4.3) still signs every checkpoint; a client signature is in addition, never instead. Scatterbase's client and server signatures are the same field shape in its own part layout.

**The instance attestation.** The attestation part has a second form, the **instance attestation**, for records the instance writes into a tenant on its own authority: `actor` (`instance:{farm code}`), `authority` (an instance record's partition, offset and leaf hash), `job`, `binding`, and a `signature` by the instance key. Only the server writes it; a submitted record carrying one is refused with `ts-prerogative`. Its signature preimage is tag `0x06` (§3.3); the authority records are in [08](08-tenants-and-instances.md).

**The founding attestation.** The attestation part has a third form, carried by exactly one record per `config` partition: the record at offset 0, the `key:` record that opens the partition's key chain (§4.3). It names **no actor**; its `signature` is by the key the record itself registers, so the record is self-certifying; and for a tenant's `config` it carries the `authority` `(instance config, 0)`, the instance's own founding record. The tenant's issuer code, or the instance's farm code, is derived from the record's leaf afterwards ([08](08-tenants-and-instances.md) §1.2), so nothing that depends on the code can exist before it. Every record after it that `instance create` writes into the instance `config`, from `graph:config` at offset 1 to the primary tenant's `tenant:` record and the first `primary` record, is attested by `instance:{farm code}` with the founding record as authority ([08](08-tenants-and-instances.md) §7.2; [0046](../decisions/0046-primary-tenant.md) A12). A single-tenant instance therefore needs no authority record of its own and no `ts-prerogative` path to exist before its first entity is written. Verifying a `config` partition checks that offset 0 is that record: a `key:` record under the founding attestation, signed by the key it registers, citing no authority on the instance and `(instance config, 0)` on a tenant; the cited leaf, in another partition, is left to a check across partitions ([0006](../decisions/0006-log-integrity-and-erasure.md) A37).

**Right to vanish** ([0007](../decisions/0007-actor-identity.md) §4) and **unlinking** ([0007](../decisions/0007-actor-identity.md) §7) erase whole records. A demand to cut the tie between a record and an account erases the attestation part only.

**What is built** ([0006](../decisions/0006-log-integrity-and-erasure.md) A52). The write path's attestation map holds the actor, the job, the change tags, the `hidden` marker and the values the appending transaction mints; the instance and founding attestations are written and verified, and every append checks its attestor (§1.4). The rest of this section is the design, not built yet:

- **`evidence`** comes with federation ([0022](../decisions/0022-federation.md) §8).
- **Client signatures.** Built for entity writes ([07](07-actors-and-accounts.md) §5.4; [0024](../decisions/0024-subsidiary-accounts.md) A31): an operator registers and revokes a subsidiary's keys, which are `scatter:v0/key` records projected to `view.signing_key`; the Wikibase write modules take `ts-signature`, and the append verifies it against the content and comment it is about to write, stores it in the attestation, and refuses with `ts-bad-signature` otherwise. Not built: a signature on a page edit, whose text part the preimage does not cover, or on any other write; a signed write that creates an entity under a minted ID; and `triplespace verify`, which loads no actor keys and reports how many client signatures it left unchecked (§8.3), as no bundle carries its signers' keys apart from the `actors` partition (§8.1).
- **Autopatrol** comes with patrolling, none of which is built ([09](09-security-and-moderation.md) §6.4), and **a transfer's operator** with transfers ([07](07-actors-and-accounts.md) §4.4): no record carries either decision yet, and `view.activity` leaves `patrolled` and `operator` unset.
- **`ts-prerogative`** is never raised, because no API accepts a submitted attestation: the server builds every attestation it appends.

### 2.5 Global IDs live in the header

*Sources: [0006](../decisions/0006-log-integrity-and-erasure.md) A35; [0012](../decisions/0012-api-requirements.md) §2.1; [0015](../decisions/0015-record-format-and-partition-registry.md) §2, A68, A70, A75, A76; [0083](../decisions/0083-write-path-in-three-tiers.md) §4; [0084](../decisions/0084-wikibase-writes-against-the-resolved-view.md) §5.*

MediaWiki clients depend on numeric IDs from one sequence per wiki. These include `revid`, `parentid`, `oldid`, `baserevid`, `lastrevid`, `logid`, and `fromrev` and `torev` in `action=compare`. Diff URLs, `prop=revisions`, `list=recentchanges`, `list=logevents`, edit conflicts and the core REST history routes depend on them.

The IDs are Postgres sequences, one set per tenant, taken in the appending transaction and written into the record's hashed header, fields 7–9 ([0013](../decisions/0013-postgres-storage.md) §6, [0018](../decisions/0018-tenants.md) §2). They meet these requirements:

- **One sequence for revisions and one for log events, per tenant,** since MediaWiki clients expect one sequence per wiki. Each spans every partition that holds the tenant's revisions or events: `local`, `pages`, `log` and `actors`. A revision ID is assigned to every record in `local` and `pages`; a log ID to **every** record in `local`, `pages`, the tenant `log` and the tenant `actors` partitions at append, whether or not the log-event catalogue ([0011](../decisions/0011-logs.md) §6.1; [16](16-logs-feeds-and-notifications.md)) projects that record as an event, so that the rule is a function of the partition and never of what a later projection chooses to show. A record appended before the write path did this keeps the header it has, with a log ID or without one: the ID is in the hashed header, so adding one would rewrite the log, and since every log ID of a tenant is drawn from the one sequence, later records take numbers above every one already issued. Nothing may assume a log ID on a record of these partitions older than that ([0012](../decisions/0012-api-requirements.md) A91). The log store assigns it to a draft that brings none, and a restore assigns nothing; a client sees a log ID only on a log event, as MediaWiki gives an edit `rc_logid` 0, and a block may number the records that are not events in another order than one record at a time would ([0006](../decisions/0006-log-integrity-and-erasure.md) A35).
- **Every ID a client sees is below 2^53,** so that it survives a JavaScript `Number` and every JSON parser; the provider ranges below are sized to keep it so.
- **IDs are assigned when a record is appended, and stored in its header.** An ID that came from replay order would change whenever projections were rebuilt in a different interleaving. In the header, an inclusion proof covers the ID, and an export bundle needs no sidecar.
- **The sequence increases with append order.** Gaps are acceptable. The one exception is an adoption's history: an adopted revision carries the source wiki's own revision ID in field 7, below the floor the job set, in place of a number from the sequence, and the records come in the source's order within each page ([0035](../decisions/0035-adopting-a-wikibase.md) §3, §4; [05](05-providers-and-ingest.md) §7.3, §7.4).
- **Mirror records get a provider-ranged revision ID,** computed by the writer with no allocation, so that `lastrevid`, `baserevid` and `schema:version` are defined for an entity with no local revision. They are still not revisions of this wiki: `prop=revisions` and `list=recentchanges` list local revisions only ([0012](../decisions/0012-api-requirements.md) §4).
- **Erasure does not free an ID.** An erased record keeps its ID, as its header survives (§5.3).

**Provider-ranged revision IDs.** `lastrevid`, `baserevid` and `schema:version` are integers in the contracts (`baserevid` in the Action API; `schema:version "26"^^xsd:integer` in [wikibase-compat.md §5.2](../api/wikibase-compat.md)), so the provider cannot be a letter prefix as it is in entity IDs. It is a number prefix instead. The revision-ID space is partitioned by **provider number**:

```
revid = provider_number << 40  |  n
```

Provider number 0 is the instance itself, so local revision IDs are the plain sequence. Each registry provider has a number **below 2^12** in the registry ([0015](../decisions/0015-record-format-and-partition-registry.md) §5), which refuses any other. Numbers from **2^12 to 2^13 − 2** are never allocated in the registry: each tenant assigns them to its entity sources, and they are unique on their tenant only, which suffices because revision and page IDs are per tenant and no other tenant reads a source's records ([0078](../decisions/0078-entity-sources.md) §4). **2^13 − 1, 8191, is neither's**: it is the range of the page IDs the instance mints (below). With the number below 2^13 and *n* below 2^40, every ranged ID is below 2^53, and the writer refuses a number that would break it ([0015](../decisions/0015-record-format-and-partition-registry.md) A73): it forms every ranged ID with `scatter_log::record::global_id`, whose provider bound is 2^13 − 1, the registry's own ([0015](../decisions/0015-record-format-and-partition-registry.md) A76). For a provider that publishes revision IDs, *n* is the upstream revision ID; for one that does not, such as OpenAlex, *n* is the record's offset in the mirror partition. Forty bits hold a thousand billion upstream revisions, and the split is the same on every instance, so the ID is computed by the writer, needs no allocation, and never changes on rebuild. It works across tenants without a new rule: Librarybase's revision 900 is `900` at home and `LB_number << 40 | 900` when another tenant reads it ([0018](../decisions/0018-tenants.md) §2, §5). A `put` therefore carries its revision ID in field 7 like any other record.

What this gives the compatibility surfaces:

- **`lastrevid`** of an entity is the revision ID of its newest **local** record when the key has one, and otherwise the ranged ID of its newest mirror record. It is the `local_revid` column of `view.entity` ([03](03-storage-caches-and-search.md) §4.2), monotonic per entity within the local sequence, and jumps to a ranged value only for an entity with no local history. `prop=revisions` and the history view still show mirror records in their place; `lastrevid` is what a client bases a write on, and a client bases a write on local state ([0084](../decisions/0084-wikibase-writes-against-the-resolved-view.md) §5).
- **`baserevid`** is decoded to a partition and offset, and the base check of §7 is per source graph: a base in the local partition is checked against the local partition's newest record for the key; a base in a mirror partition asserts only that the key still has no local record. A base that names a state compaction has since replaced is an `editconflict`.
- **`schema:version`** on the document node emits the same integer. **`oldid=N`** and `Special:Diff/N` with a mirror revision ID resolve to that observed state and its sync diff ([0012](../decisions/0012-api-requirements.md) §7); with a local revision ID they read that revision's state from `view.entity_revision`, one row per local revision, never a replay of the key's records ([0083](../decisions/0083-write-path-in-three-tiers.md) §4; [03](03-storage-caches-and-search.md)). `prop=revisions` and `list=recentchanges` still list local revisions only, as [0012](../decisions/0012-api-requirements.md) §4 requires.
- The UI and the REST `revid` field show the decoded form as well: "Wikidata revision 2148573921".

**Log IDs.** Upstream log events keep their upstream log ID in their content and get no local one, since `list=logevents` selects a provider explicitly ([0012](../decisions/0012-api-requirements.md) §4, `leprovider`).

**Page IDs are carried forward.** A local page ID is taken from the tenant's own sequence the first time a key is written in a tenant partition — or supplied by an adoption job, which carries the source wiki's page ID and has set the sequence past it ([0035](../decisions/0035-adopting-a-wikibase.md) §4) — and every later record for that key, in every partition, repeats it in field 9. It is never derived from replay order, and an entity's first record is not relied on to recover it, since compaction may have removed that record. Bootstrap writers ([0013](../decisions/0013-postgres-storage.md) §9) of a tenant partition take page IDs in blocks from the coordinator, as they take offsets.

**Mirrored entities and repository pages have provider-ranged page IDs.** A mirrored entity's page ID is `provider_number << 40 | upstream page ID` where the provider publishes one, and `provider_number << 40 | mirror offset` otherwise, computed by the writer with no allocation; the upstream page ID is carried in the mirror record's content part, beside the upstream revision ID, so that field 9 can be recomputed from the record alone ([0015](../decisions/0015-record-format-and-partition-registry.md) A64), and a follower's deletion or redirect carries the page ID its change row names (A66); whether a provider publishes page IDs is declared on its registry entry (`page_ids`), so that one provider's range never mixes the two (A66): where it does not, the mirror offset is the offset of the key's first record, which the writer takes from the partition's size under the load lock, and a provider without revision IDs gives each record the revision ID of its own offset the same way (A68). **A type whose upstream IDs are numbers computes its keys' page IDs instead**, so that every instance gives an entity the same one whatever order it loaded in: a type of such a provider may declare a `page_id_slot`, 0 to 7, and a key of it has the page number `2^39 | slot << 36 | its upstream number`, while a page number taken from an offset must be below 2^39, so the two halves of the range never meet: the writer refuses a record whose page would need a larger offset ([0015](../decisions/0015-record-format-and-partition-registry.md) A75), though a revision ID taken from an offset has all 40 bits. OpenAlex's eight numeric types, OpenStreetMap's nodes, ways and relations and GDELT's events have slots; OpenAlex keywords, GDELT's other types and MusicBrainz's UUIDs take offsets. A number of 2^36 or more, or one written with a leading zero, which would compute another number's page, is refused for the record, never given an offset in its place (A69). **A page ID the instance mints is in its own range.** A key a mirror writes first (a keyed subject keeps its key's page ID across upstream items, A65) and a record no upstream gives a page ID take `8191 << 40 | n`, with `n` from `log."instance.page_id"`: 8191 is never assigned to a provider, and its range stays below 2^53, so such a page ID never meets a tenant's own, below 2^40, on a tenant that overlays the entity (A70). A local assertion about a mirrored entity repeats the ranged ID in its own field 9. A page a page repository serves has `provider_number << 40 | upstream page ID` the same way, derived and never minted, so that a foreign page has a stable `pageid` on every tenant without any write; in `mirror` mode the `pages/{repo}` records carry it in field 9 and the ranged upstream revision ID in field 7 ([0052](../decisions/0052-page-repositories-and-title-inheritance.md) §6, [0053](../decisions/0053-mirrored-pages.md) §5). The range below 2^40 is the tenant's own sequence, so a ranged ID never collides with a local one, and `view.entity`'s unique key on the page ID is `(tenant, page_id)` ([03](03-storage-caches-and-search.md) §4.2).

**Why in the header.** An inclusion proof is about the leaf: with the ID inside it, a permalink or `Special:Diff/N` is something a third party can verify. In Postgres, `revid`, `logid` and `page_id` are denormalized from `header`, like the other header columns, and the segment file format has no sidecar; the tenant's page-ID sequence is `log.page_id` ([03](03-storage-caches-and-search.md) §2.3). An erased record keeps all three IDs, as its header survives.

### 2.6 Upstream revision records

*Sources: [0015](../decisions/0015-record-format-and-partition-registry.md) §4.*

An upstream revision that the instance learns about from a backfill ([0002](../decisions/0002-source-graphs-and-mass-ingest.md) §5), from a history dump, or from the live stream is recorded as an **upstream revision record**.

| | |
|---|---|
| Partition | The provider log, `log/{provider}` ([0011](../decisions/0011-logs.md) §2). It is `full`, `hashed` and internal, keyed by target with upstream IDs, and is where upstream redaction runs (§5.4) |
| Payload type | `scatter:v0/upstream-revision`, one of the types [0011](../decisions/0011-logs.md) §3 admits in a log graph |
| Header key | The entity's prefixed ID, or its surrogate for a keyed type, as [0011](../decisions/0011-logs.md) §3 |
| Content part | Upstream revision ID and parent ID; upstream timestamp; size and SHA-1; content model; change tags; minor and bot flags; and, where the revision was also observed as a state, the `(partition, offset)` of that `put` |
| Comment part | The upstream edit summary |
| Attestation part | The upstream actor key ([0007](../decisions/0007-actor-identity.md) §1), or a hidden marker ([0007](../decisions/0007-actor-identity.md) §5), and the job that brought the record in |
| Text part (optional, fourth) | For a **page** revision seeded by a fork, the revision's wikitext, kept apart so that hiding or erasing the content touches nothing else; such records live in the tenant's `log` partition keyed by the fork's page ID ([0054](../decisions/0054-forking-a-mirrored-page.md) §3) |

A revision is identified by its upstream revision ID. Re-reading one the instance already holds changes nothing, as for log events ([0011](../decisions/0011-logs.md) §4). Where the same revision was already observed as a state, enriching that revision's existing node ([0002](../decisions/0002-source-graphs-and-mass-ingest.md) §8.3) is a join on (provider, upstream revision ID).

**Content is a `put`.** When a backfill brings the content of an upstream revision, not only its metadata, the content is written as a `put` in the mirror partition carrying the upstream revision ID ([0002](../decisions/0002-source-graphs-and-mass-ingest.md) §8.2), the same shape a sync writes. No new content record exists. Such `put`s are written only for entities exempt from compaction: retained entities and `full` mirrors.

**Content by default, from the API or a dump.** A `retain` backfill fetches **every upstream revision's content** as well as its metadata, so a rescued entity's whole history is diffable and exportable here and survives upstream deletion whole; `retain --history metadata` narrows it to `upstream-revision` records alone. The backfill job takes a **source**: `api`, the provider's revision API ([mediawiki-compat.md](../api/mediawiki-compat.md) §2.8, under the `upstream` rate class), which is the default and suits a modest set; or `dump:{path}`, a provider history dump the operator has on hand, which is what a mass rescue of Wikidata or another very large dataset uses. A bulk `retain` whose set exceeds `retention.api_max_entities` (`site`, default 10,000) is refused for `api` unless forced, so a million-entity rescue is not attempted one request at a time. Either source writes the same records; a `dump` job records the dump's identity as its source version ([0002](../decisions/0002-source-graphs-and-mass-ingest.md) §8.3), and revisions newer than the dump are fetched from the API to close the gap. The automatic retention of properties ([0002](../decisions/0002-source-graphs-and-mass-ingest.md) §6) uses the API, since a property's history is small.

**Serving.** One table, kept apart from `view.activity` because it grows with backfilled history rather than local activity. Its key leads with the tenant, since a fork's seeded history is the forking tenant's and two tenants may fork one article, and its `entity_id` also holds a fork's page subject ([0054](../decisions/0054-forking-a-mirrored-page.md) §3; [13](13-mirrored-pages.md) §3.4):

```sql
CREATE TABLE view.upstream_revision (
  tenant text NOT NULL, provider text NOT NULL, upstream_revid bigint NOT NULL,
  entity_id text NOT NULL, parent_revid bigint, time timestamptz NOT NULL,
  actor_key text, comment text, tags text[] NOT NULL DEFAULT '{}',
  minor boolean, bot boolean, size integer, sha1 text, visibility smallint NOT NULL DEFAULT 0,
  observed_partition bigint, observed_offset bigint,
  partition bigint NOT NULL, "offset" bigint NOT NULL,          -- bigint since 0018 §2
  PRIMARY KEY (tenant, provider, upstream_revid)
);
CREATE INDEX upstream_revision_entity ON view.upstream_revision (tenant, entity_id, time DESC);
```

[0012](../decisions/0012-api-requirements.md) §6's "served from the log instead" reads from it; those rows are `upstream-edit` activity rows with `record` present. The live fetch runs only for the interval the table does not cover.

**IRIs.** The revision node of any state that carries an upstream revision ID, observed or backfilled, is the upstream revision:

| Revision | IRI |
|---|---|
| Upstream revision, observed or backfilled | `{article path}Special:Redirect/revision/{revid}` on the provider's wiki, for example `https://www.wikidata.org/wiki/Special:Redirect/revision/123`. This parallels `Special:Redirect/user/{id}` ([0007](../decisions/0007-actor-identity.md) §2) and `Special:Redirect/logid/{id}` ([0011](../decisions/0011-logs.md) §8) |
| Local revision | `{base}/revision/{revid}` ([0001](../decisions/0001-revision-metadata-rdf.md) §1), which §2.5 makes well-defined |
| Observed state from a provider with no revision IDs, such as OpenAlex | `{base}/record/{partition}/{offset}`, the record IRI of [0011](../decisions/0011-logs.md) §8 |

An upstream revision node is `prov:specializationOf` the **upstream** document node, `https://www.wikidata.org/wiki/Special:EntityData/Q123`.

### 2.7 Logical form and stored form

*Sources: [0058](../decisions/0058-packed-record-storage.md) §1, A4.*

A record's **logical form** is what [0015](../decisions/0015-record-format-and-partition-registry.md) §1 and [payloads.md](../api/payloads.md) define: the header and the body of salted parts, in canonical CBOR. Everything that hashes, signs, proves, exports or crosses a wire uses the logical form: leaves, commitments, content hashes, checkpoints, inclusion proofs, bundles, the `segments` backend, `LogStore::read` and `scan`, and every API.

A record's **stored form** is how `scatter-log-postgres` keeps the body in `log.record`. It is physical: the body is rebuilt from it byte for byte, and nothing outside the store can tell which form a row uses. Changing the stored form is never a format version. A partition may hold rows in several stored forms at once, and `repack` converts rows between them. The stored forms themselves, fragments and dictionaries, are in [03](03-storage-caches-and-search.md). Only the `plain` form is built: every row holds its body as canonical CBOR, which Postgres compresses with `lz4`. Packed forms and `repack` are not built yet ([0058](../decisions/0058-packed-record-storage.md) A4).

**Every read checks the commitment.** When a stored body is rebuilt, the store recomputes each present part's leaf and the commitment, and compares the result with the commitment in the row's header (field 6, which the `commitment` column copies). This costs one SHA-256 pass over a few kilobytes, a few microseconds. A mismatch is refused as a record error and never served. A packing bug, a damaged dictionary or a wrongly deleted fragment would therefore fail loudly on the first read, never silently. A `plain` row is checked the same way, and that check is what is built ([0058](../decisions/0058-packed-record-storage.md) A4).

## 3. Encoding and hashing

*Sources: [0006](../decisions/0006-log-integrity-and-erasure.md) §2.*

### 3.1 Canonical CBOR

*Sources: [0006](../decisions/0006-log-integrity-and-erasure.md) §2, A47, A60.*

Record headers, record bodies and payloads are stored in the **core deterministic encoding of CBOR** ([RFC 8949](https://www.rfc-editor.org/rfc/rfc8949) §4.2.1). The encoding rules are:

- the shortest form for every integer and length;
- definite lengths only;
- map keys sorted by their encoded bytes, with no duplicates;
- every float in the shortest width that round-trips (half, single or double), with NaN as `f97e00`;
- no tags, no `undefined`, and no simple values but `false`, `true` and `null`;
- arrays and maps nested at most 128 deep.

These are [payloads.md](../api/payloads.md) §1's rules, and its test vectors check them. Whether a number is an integer or a float is the payload schema's, not the encoding's: a schema writes an integer where it means one, and a float the encoder is given stays a float, `1.0` as `f93c00` ([0006](../decisions/0006-log-integrity-and-erasure.md) A60). A packed body's fragment reference is to be a tag ([03](03-storage-caches-and-search.md) §3.3), which it can be only because the encoding has none: it is never part of a canonical item, and the logical bytes are rebuilt before anything is decoded or hashed. Packed partitions are not built ([0006](../decisions/0006-log-integrity-and-erasure.md) A60).

The stored bytes are the preimage, so no separate canonicalization step exists. The decoder is strict: it re-encodes every item it reads and rejects the item if the bytes differ. A payload that decodes but is not canonical is therefore a verification failure, not a variant.

**Nesting is bounded.** The codec recurses once per level, so without a bound a few kilobytes of nested arrays from an import or the ingest API would exhaust a worker thread's stack and abort the process. An item that opens an array or map inside 128 containers is rejected, by the decoder and by the encoder alike, at the level that crosses the limit: the encoder refuses what the decoder would refuse, so no stored record exceeds it and the bound is part of the format rather than a setting of the instance. The value is serde_json's recursion limit, so JSON that reaches the codec through its parser already meets it, and no Wikibase structure comes within a tenth of it. It is `MAX_DEPTH` in `scatter-log`'s `cbor` module.

The NDJSON wire format of [0002](../decisions/0002-source-graphs-and-mass-ingest.md) §8.7 is unchanged. Ingest converts it to CBOR before appending. Values that JSON carries as strings, such as Wikibase quantity amounts, stay strings.

### 3.2 The JSON → CBOR mapping and the hash guard

*Sources: [0006](../decisions/0006-log-integrity-and-erasure.md) §2, A48, A49, A60.*

**The JSON → CBOR mapping is structural.** The CBOR of a change set, entity state or page operation is the JSON's structure and nothing else: every JSON string is a CBOR text string (quantity amounts and bounds, time values, coordinate decimals all stay the strings Wikibase gives them), JSON numbers are CBOR integers or floats exactly as JSON typed them, objects are maps with text keys, arrays are arrays, `true`/`false`/`null` are the CBOR simple values. No CBOR tags are used for Wikibase data. Two derivable fields are **dropped** at ingest and recomputed on output: the `hash` on snaks and references, and `numeric-id` beside `id` on entity values. `scatter-wikibase-model` implements Wikibase's own hash computation so that a recomputed reference hash equals Wikidata's for mirrored data, which is what [0003](../decisions/0003-statement-ui.md) §5 and [0004](../decisions/0004-identity-clusters-and-equivalence.md) §8 compare by. The test is a round trip: canonical JSON ([wikibase-compat.md](../api/wikibase-compat.md) §3) → CBOR → canonical JSON reproduces the bytes for every entity file in `docs/samples/wikibase-1.43` and `docs/samples/wikidata`, through the codec the write path uses (`scatter-ingest`'s `cbor_samples` test); `scatter-wikibase-model`'s own round trip checks the model and the hash guard on the same files. Because the content hash `0x03` and a client signature (§2.4) are computed over these bytes, this mapping is part of the record format.

**The hash guard.** Dropping `hash` at ingest is safe only while the recomputation matches Wikibase's own, and nothing in a dump says whether it does. The hashes are not decoration: the RDF names reference nodes by the reference hash (`ref:{hash}`, [wikibase-compat.md](../api/wikibase-compat.md) §5.1) and value nodes by an `md5` of the serialized value (`v:{hash}`) that the JSON never carries, and the Action API takes snak and reference hashes as handles (`wbsetreference`, `wbremovereferences`, `wbremovequalifiers`). A faithful implementation is therefore required for local data and for RDF whatever happens to the JSON field; the guard is a check that it *is* faithful, made on every mirrored entity rather than only on the snapshots. **At ingest, every snak and reference hash is recomputed and compared with the one upstream sent.** When they are equal, the field is dropped as above. When they differ, **upstream's hash is kept in place**: the `hash` key stays in the CBOR map of that snak or reference, so the mapping is still structural, the content hash `0x03` covers it, and no schema changes. On output a present `hash` is emitted as stored and an absent one is recomputed, so what the instance serves equals what upstream served whether or not the implementation is right. Every mismatch is counted by value type in the job's finish record ([0011](../decisions/0011-logs.md) §6.3), shown on the job page and in `GET /jobs/{id}` ([0012](../decisions/0012-api-requirements.md) §5), and summed over every job of the instance that recorded counts, its tenants' included, and a failed job's too, since the records it wrote stand ([0006](../decisions/0006-log-integrity-and-erasure.md) A60), as `hash_mismatches` in `siprop=triplespace` ([0012](../decisions/0012-api-requirements.md) §4) and `GET /version` ([18](18-api.md) §3), each beside `hash_mismatches_by_type`; a nonzero count means the emulation has drifted from Wikibase's `serialize()` or upstream has changed its algorithm, and the breakdown says which value types. The `site` setting `ingest.hash_mismatch` is `keep`, the default, or `fail`, for an instance that would rather stop than store: the first mismatch fails the job, and nothing of the unit of work it falls in is written, while the units before it stay. A registry provider's sync, which is the instance's job, follows the instance's value; an entity source's sync and an adoption follow their tenant's ([0006](../decisions/0006-log-integrity-and-erasure.md) A48). A follower reads it with each batch. A kept hash is never used to decide equality: statement fusion ([0004](../decisions/0004-identity-clusters-and-equivalence.md) §8) and "identical references share a node" compare recomputed hashes, so a drift shows up as a count, never as a silently split node. Adopted entities ([0035](../decisions/0035-adopting-a-wikibase.md) §3) pass through the same guard, since the source wiki's hashes come from the same code: an adopted revision keeps a hash only where the recomputation differs, and its mismatches count once, when it is written, not again when a resumed adoption finds it present.

### 3.3 Hashing and domain tags

*Sources: [0006](../decisions/0006-log-integrity-and-erasure.md) §2; [0081](../decisions/0081-recovery-keys-and-continuations.md) §2; [0121](../decisions/0121-one-encoding-of-z-base-32-and-key-ids.md) §1.*

Every hash is **SHA-256**. This matches Scatterbase's claim IDs and content-addressed blobs, and it makes the Merkle tree exactly the RFC 6962 tree, so existing transparency-log tooling can check it. Each use prefixes its input with a one-byte domain tag, so no hash can be mistaken for another kind:

| Tag | Use |
|---|---|
| `0x00` | Merkle leaf: the hash of a record header (§2.2) |
| `0x01` | Merkle interior node: the hash of two child hashes |
| `0x02` | Body commitment (§2.3) |
| `0x03` | Content hash of a part alone, for deduplication and version cursors ([0002](../decisions/0002-source-graphs-and-mass-ingest.md) §8.4) |
| `0x04` | Leaf of one body part (§2.3) |
| `0x05` | Preimage of a client signature over the content and comment parts (§2.4) |
| `0x06` | Preimage of an instance attestation's signature: `H(0x06 ‖ H(0x03 ‖ content) ‖ H(0x03 ‖ comment) ‖ authority)`, signed by the instance key ([0040](../decisions/0040-instance-prerogatives.md) §3) |
| `0x07` | Preimage of a recovery signature: `H(0x07 ‖ code ‖ entry)`, the tenant's issuer code and the canonical CBOR of a `recovery-key`, `continuation` or `continuation-cancel` entry without its `signatures` field, signed by a recovery key ([0081](../decisions/0081-recovery-keys-and-continuations.md) §2; [08](08-tenants-and-instances.md) §6.8). Not built yet: it comes with recovery keys |

Tags `0x00` and `0x01` are the leaf and node prefixes of RFC 6962, so the Merkle tree (§4.1) is the RFC 6962 tree unchanged. Tags `0x02` to `0x07` are Triplespace's own and never appear inside the tree.

The hash function is fixed for a partition when the partition is created, and is named in its `graph:` record in `config` (§1.2). Changing it means starting a new partition.

**Text forms.** Checkpoints carry hashes in base64, as C2SP requires (§4.2). IRIs and identifiers carry them in Base32z, matching Scatterbase. A key ID is the Base32z of a public key's SHA-256, for an instance key (§4.3) and an actor's key (§2.4) alike. Both are encoded in one place, the crate `scatter-zbase32`, which every crate that writes them takes them from, so each has one encoding ([0121](../decisions/0121-one-encoding-of-z-base-32-and-key-ids.md) §1). A hash written into another format's own field takes that format's form: a C2SP note's four-byte key hash is hex, as C2SP verifier keys write it, and a job's finish record names its heads' roots in hex (§4.2).

## 4. The Merkle tree, segments, checkpoints and keys

*Sources: [0005](../decisions/0005-crate-organization.md) §4.2; [0006](../decisions/0006-log-integrity-and-erasure.md) §5, §6.*

### 4.1 The Merkle tree and segments

*Sources: [0005](../decisions/0005-crate-organization.md) §4.2; [0006](../decisions/0006-log-integrity-and-erasure.md) §5, A56.*

- **The tree is the RFC 6962 Merkle tree** (as updated by [RFC 9162](https://www.rfc-editor.org/rfc/rfc9162) §2.1), with SHA-256 as the hash. Leaves are `H(0x00 ‖ header)`. Inclusion proofs and consistency proofs follow the RFC.
- **Segments hold 2^k records,** except the last one. The exponent k is fixed for each partition when it is created, in its `graph:` record (§1.2); the default is 16, segments of 65,536 records ([0006](../decisions/0006-log-integrity-and-erasure.md) A34). Every partition is created with the default, `scatter_log::tree::DEFAULT_SEGMENT_K`; nothing chooses another yet ([0006](../decisions/0006-log-integrity-and-erasure.md) A56). A full segment is then a complete subtree of the partition's tree. In Postgres a segment is the offset range `[n·2^k, (n+1)·2^k)`, sealed when every offset in it has been appended and its manifest written; the file backend writes one file per segment ([0013](../decisions/0013-postgres-storage.md) §1).
- **Bulk ingest prepares in parallel and folds the tree in order.** In bootstrap mode ([0002](../decisions/0002-source-graphs-and-mass-ingest.md) §8.6; [05](05-providers-and-ingest.md) §3.8), the work of each record that does not depend on its place in the log (the hash check, the canonical encoding, the body's commitment) runs on worker threads. A leaf hashes the header, which carries the record's offset and page ID, so one coordinator gives each block its offsets, computes its leaves and folds them into the partition's frontier in memory, handing the nodes they complete to the block's transaction. That fold is a header's encoding and about two hashes per record, and on the full Wikidata dump it was not what limited a load: the threads preparing records were ([0013](../decisions/0013-postgres-storage.md) A82; [0006](../decisions/0006-log-integrity-and-erasure.md) A42). If it ever is, segments can be hashed in parallel, each a complete subtree whose root the partition's tree folds in.
- **Several processes append.** An appending transaction reads the tree's right edge under the partition's append lock ([03](03-storage-caches-and-search.md) §2.1) and persists only the complete subtrees its append closes, so two API replicas and a bulk job writing one partition never disagree about a node; the right edge itself is recomputed from the persisted nodes by whoever appends next. Each append costs one leaf hash plus O(log n) node hashes in the worst case.
- **In a `hashed` partition,** each segment's tree stands alone. Its root is what the segment manifest signs; the partition has no checkpoint (§1.2).
- **A compacted offset keeps its leaf.** Compaction (§6) removes the record but leaves its 32-byte leaf hash in its place, so the tree over every offset still folds, offsets are never reused, and a reader can tell a hole from a gap. In Postgres the leaf is already in `log.merkle_node`; the file backend stores it as the slot ([payloads.md](../api/payloads.md) §10).

### 4.2 Checkpoints

*Sources: [0006](../decisions/0006-log-integrity-and-erasure.md) §6, A33, A36, A51, A55, A57; [0081](../decisions/0081-recovery-keys-and-continuations.md) §5, §6.*

**Format.** Checkpoints use the [C2SP tlog-checkpoint](https://c2sp.org/tlog-checkpoint) format, signed as a [C2SP signed note](https://c2sp.org/signed-note):

- **Origin line,** without a scheme: `{tenant host}/log/{partition name}` for a tenant's partition ([0018](../decisions/0018-tenants.md) §2), where the host is the tenant's host when the partition was created or when the tenant arrived on this instance by a move or a continuation (neither is built yet, [0006](../decisions/0006-log-integrity-and-erasure.md) A57), and an `alias` does not change it, so that a witness sees one log per origin ([0081](../decisions/0081-recovery-keys-and-continuations.md) §5), and `{farm host}/instance/log/{partition name}` for an instance partition, so that the two cannot collide when the farm base is a tenant's base ([0046](../decisions/0046-primary-tenant.md) §7). For segment manifests in a `hashed` partition, the origin followed by `/segment/{n}`.
- **Tree size**, in decimal.
- **Root hash**, in base64.
- **No extension lines.** C2SP recommends against them because monitors cannot audit them.
- **Signature:** the instance's Ed25519 key.

**When checkpoints are written**, for a `logged` partition:

- after the end of every job, whose finish record names the head of each partition it wrote, unsigned: its size and root, and for a `hashed` partition the number and root of its last sealed segment, which the signer's checkpoint or manifest then covers, since a job never signs ([0002](../decisions/0002-source-graphs-and-mass-ingest.md) §8.3; [0006](../decisions/0006-log-integrity-and-erasure.md) A36);
- after every `atomic` batch;
- in steady state, at least every N records or T seconds, whichever comes first, and only when the partition has grown. N and T are instance configuration, by default 4,096 records and 60 seconds ([0006](../decisions/0006-log-integrity-and-erasure.md) A34).

Records appended after the latest checkpoint are durable but not yet signed. A `hashed` partition has no checkpoints, and the log store refuses one for it: a job that ends there records the manifest of the last sealed segment and an unsigned head offset, and the records of the open segment are uncommitted until the segment is sealed and its manifest signed (§1.2).

**Who signs.** Checkpoints and segment manifests are to be signed by the projection worker, under an advisory lock per partition, and it is the only process that holds the instance key; an API replica or a bulk job appends and never signs. The signing worker reads the persisted tree (§4.1), so a checkpoint covers only complete subtrees that every appender has closed. **It is to sign every job's heads when the job finishes**, besides its cadence: a job's finish record names the heads it left, unsigned, and the worker checkpoints each `logged` head and signs each sealed segment's manifest it names, so that every job head is covered by a signature within moments of the job's end; a signature cannot be in the finish record itself, which would have to cover a tree that holds it ([0006](../decisions/0006-log-integrity-and-erasure.md) A36). **The worker, its cadence, its signing at a job's end and the N and T settings are not built** ([0006](../decisions/0006-log-integrity-and-erasure.md) A55). Until they are, `triplespace checkpoint` signs: the head of every `logged` partition that has grown since its latest checkpoint and the manifest of every full segment of a `hashed` one, with the instance key, which it refuses unless the key is the chain's current one, each partition under the worker's advisory lock, `hashtextextended('checkpoint:{partition}', 0)`. An operator runs it by hand, by cron, and before an export ([0006](../decisions/0006-log-integrity-and-erasure.md) A28). **A partition's origin is recorded when the partition is created**, in its registry row, derived from the tenant's base at that time, or the farm's, and every checkpoint and manifest is signed under it, so a tenant aliased later still signs under the host its log began at; a row created before the column existed takes its first checkpoint's or manifest's origin, then the current host ([0006](../decisions/0006-log-integrity-and-erasure.md) A29, A33).

Checkpoints are stored beside their partition. They are not log records, since a checkpoint cannot be a leaf of the tree it signs. Every checkpoint is kept, so consistency between any two of them can be proved: a store keeps the first checkpoint of each tree size and the first manifest of each segment, takes the same root again as a no-op, and refuses another root, which only a fork could have signed, rather than replace the first ([0006](../decisions/0006-log-integrity-and-erasure.md) A55). A segment manifest is keyed `(partition, segment)`, one per sealed segment and never re-signed: it carries no list of manifests it replaces and no sealing time in its key, since compaction leaves a sealed segment's tree unchanged (§6).

**Checkpoints are served** at `{base}/.well-known/tlog/{partition}/checkpoint`, with historical checkpoints and manifests beside it, and the key chain at `/.well-known/tlog/keys` ([0022](../decisions/0022-federation.md) §1). The key chain a base serves is its tenant's own, the `key:` records of the tenant's `config` partition (§4.3), and a tenant's bundles and exports carry the same; the instance's chain, in partition 0, goes only with a bundle of the whole instance ([0006](../decisions/0006-log-integrity-and-erasure.md) A51). Witness cosignatures are to be served as additional signature lines on the checkpoint (§4.3); witnessing is not built yet, so a checkpoint carries the instance's signature alone.

### 4.3 Keys and witnesses

*Sources: [0006](../decisions/0006-log-integrity-and-erasure.md) §6, A54; [0018](../decisions/0018-tenants.md) A43; [0081](../decisions/0081-recovery-keys-and-continuations.md) §1, §3, §6.*

- The instance's first public key is registered in the first record of the configuration partition, the `config` partition of [0015](../decisions/0015-record-format-and-partition-registry.md) §3, under the founding attestation (§2.4): no actor, signed by the key it registers. This is the same shape as Scatterbase's server-key registration claim. Each tenant's `config` partition carries its own copy of the key chain ([0018](../decisions/0018-tenants.md) §2), opened by a founding record of the same form whose authority is the instance's. A chain opens only with such a record: one that names an actor, is unsigned, or is signed by another key is refused ([0006](../decisions/0006-log-integrity-and-erasure.md) A54).
- **Rotation** is a configuration record naming the new key, signed by the old key inside its attestation. Checkpoints identify their key by the signed-note key ID. `triplespace key rotate --new-key-file {path}` rotates the instance key: it writes the new key to the file, then, in one transaction, appends the `key:` record to the instance `config` under the instance attestation, signed by the current key, and a copy to every tenant's `config` with that record as authority ([08](08-tenants-and-instances.md) §2.4, §8.6), and refuses unless the key file holds the chain's current key. The operator then points `TRIPLESPACE_KEY_FILE` at the new file; `triplespace checkpoint` signs only with the current key, and checkpoints signed before the rotation still verify under the old one, which stays in the chain. `verify` checks a rotation's signature against the key current just before it ([0006](../decisions/0006-log-integrity-and-erasure.md) A54). Moving a tenant to another instance is one such rotation: the record names the new instance's key and the tenant's final checkpoint ([0018](../decisions/0018-tenants.md) §10). A move the old instance does not sign is a **continuation** instead, authorized by the tenant's **recovery keys**, keys its community holds and no host sees ([08](08-tenants-and-instances.md) §6.8; [0081](../decisions/0081-recovery-keys-and-continuations.md) §1, §3).
- Recovering from a compromised instance key is out of scope. It belongs to the identity work that Scatterbase and Triplespace share. A tenant with recovery keys can, however, continue to a new key on the same instance ([0081](../decisions/0081-recovery-keys-and-continuations.md) §3).

**Witnesses are optional, and the key chain is what they are for** ([0081](../decisions/0081-recovery-keys-and-continuations.md) §6). The tenant `site` setting `integrity.witnesses` lists witnesses that implement [C2SP tlog-witness](https://c2sp.org/tlog-witness), each with its endpoint and verifier key. The instance submits every checkpoint of the tenant's `config` partition to each, with the consistency proof from the witness's last-seen size, stores each cosignature beside the checkpoint and serves it as an additional signature line. Other partitions are submitted only if `integrity.witness_partitions` lists them; the default is `config` alone, which holds the founding record, the key chain, the recovery-key records and every continuation. Because the tree is RFC 6962 with SHA-256, any such witness works unchanged. A witness refuses a checkpoint inconsistent with one it has cosigned, so a host cannot show two key chains for one origin, and a continuation's delay runs on witnessed time.

**An instance can be a witness.** With the instance setting `witness.enabled`, `triplespace-server` serves the tlog-witness API at the farm base for the origins and keys its operator lists, keeping its last cosigned size and root per origin in durable state that is never rolled back. Federation partners may witness each other's key chains ([0022](../decisions/0022-federation.md) §1).

## 5. Erasure

*Sources: [0006](../decisions/0006-log-integrity-and-erasure.md) §7; [0012](../decisions/0012-api-requirements.md) §2.1; [0013](../decisions/0013-postgres-storage.md) §3; [0015](../decisions/0015-record-format-and-partition-registry.md) §1, §2, §4; [0058](../decisions/0058-packed-record-storage.md) §6.*

### 5.1 The `erase` record

*Sources: [0006](../decisions/0006-log-integrity-and-erasure.md) §7, A38, A39, A53, A58; [0015](../decisions/0015-record-format-and-partition-registry.md) §1.*

**Erasure is a record.** An `erase` record is appended to the same partition as its targets. It names its targets in one of two ways:

- a list of offsets;
- a key, meaning every record in the partition with that key, for erasing a whole entity.

It also names the **parts** it erases in a `parts` field, any subset of the payload type's parts (`content`, `comment` and `attestation`, plus any the type adds) and all of them by default, a reason class and a reference to the authority for the erasure. The reason classes are `legal`, `privacy`, `upstream` (§5.4) and `operational`, and those the `site` setting `erasure.reasons` adds ([0016](../decisions/0016-permissions-and-access-control.md) §6; [0006](../decisions/0006-log-integrity-and-erasure.md) A53); a class that is neither is refused with `ts-erase-reason`. Its own attestation records who erased. **Who** may erase is the `ts-erase` permission ([0016](../decisions/0016-permissions-and-access-control.md) §2; [09](09-security-and-moderation.md)).

**Asking for one.** `POST /record/{partition}/{offset}/erase` erases one revision of a tenant's `local` or `pages` partition, with `ts-erase`; the body names `reason`, `authority`, optionally `parts` and a public `comment`, which the `erase` record's comment part holds. A page record's `content` part is its operation, the create, edit or move that sets its title and model, and is refused (`ts-erase-structural`): erasing it would take the page or its title with it. Its text is erased as its `text` part, and with no parts named a page record loses `text`, `comment` and `attestation`, written out in the `erase` record. The text of a page's latest revision is refused (`ts-erase-current`), as MediaWiki refuses to delete a current revision: the page is edited first. Other partitions and payload types come later.

**By subject.** `POST /entity/{id}/erase` erases every change set of an entity in the tenant's `local` partition, and `POST /page/{id}/erase` every revision of a page in its `pages` partition; a talk page and a page's moderation log events are erasures of their own, and a subject the caller may not read is absent. With no parts named, every part of every revision goes, a page's `content` included, and the subject is gone (§5.3); `parts` may otherwise name only `comment` and `attestation`, which leave it standing. An entity's `erase` record names its key; a page's first record carries no key, so its revisions are found by page ID and named by offset, with the page ID in the `erase` record's header. The `erase` record itself carries no key, whatever it names, since an edit's base offset is checked against the newest record under its key ([0006](../decisions/0006-log-integrity-and-erasure.md) §8). A keyed entity is not erased by subject yet. A key target is written only by an erasure by subject; the route that erases by offset refuses one rather than erase nothing ([0006](../decisions/0006-log-integrity-and-erasure.md) A53).

**What a refusal answers** ([0006](../decisions/0006-log-integrity-and-erasure.md) A58). Each route answers a refusal with its code: `ts-erase-partition` (400) for a partition other than `local` or `pages`; `ts-no-record` (404) for an offset that holds no record, or whose record was compacted; `ts-erase-not-revision` (400) for a record that is not a revision, such as an `erase` record; `ts-erase-structural` (400) and `ts-erase-current` (409), above; `ts-erase-part` (400) for a part the payload type lacks, an empty list, or `parts` that is not a list of names; `ts-erase-reason` (400) for an unknown reason class; and, by subject, `ts-erase-no-revisions` (404) for an entity or page that is not here, or has no revisions in the tenant's partitions, `ts-erase-keyed` (400) for a keyed entity, and `ts-erase-subject-parts` (400) for `parts` other than `comment` and `attestation`. A caller without `ts-erase` is refused as for any right.

### 5.2 Effect on storage

*Sources: [0006](../decisions/0006-log-integrity-and-erasure.md) §7, A53; [0013](../decisions/0013-postgres-storage.md) §3; [0058](../decisions/0058-packed-record-storage.md) §6.*

- Each erased part's `[salt, bytes]` is replaced by `[null, leaf]`, so the root, the header and every checkpoint still verify. In Postgres the target's row is rewritten in the same transaction that appends the `erase` record, and the row is marked:

```sql
UPDATE log.record SET body = $rewritten_body, erased = erased | $parts_mask, erased_by = $erase_offset
 WHERE partition = $p AND "offset" = $target;
```

  one row at a time, since each body is rewritten from its own bytes; erasing by key, which is the erasure of an entity by subject (§5.1), selects the targets with the `(key, "offset")` index first. The header, the commitment and the leaf survive.

- In a `packed` partition, where repeated subtrees are stored once per dedup domain, the remaining parts stay packed and the erased parts' fragment references become candidates in `ops.fragment_candidate`. There are no reference counts: a fragment becomes garbage only when the rows that used it are compacted away or erased. The erasure worker runs a candidate sweep before the `VACUUM` it runs after an `erase` (below), deleting the fragments only the erased parts used, so bytes used only by the erased record are gone within the same job. A fragment the erased record **shared** with other rows is still held by them, legitimately, unless they too are gone; for reason class `legal` the worker therefore runs a full sweep of the dedup domain as well, and vacuums the domain's fragment table afterwards, so no fragment survives that only erased parts used. How candidate and full sweeps run is in [03](03-storage-caches-and-search.md).
- Headers are kept, so the Merkle tree and every existing checkpoint still verify.

**Erased bytes linger until vacuumed.** MVCC keeps the old tuple until `VACUUM` reclaims it, and the WAL archive keeps it for the archive's retention. The erasure worker is to run `VACUUM` on the affected child table after an `erase`; it is not built yet, so the table's autovacuum reclaims them instead ([0006](../decisions/0006-log-integrity-and-erasure.md) A53). The instance's runbook sets a WAL retention window that bounds how long erased bytes can survive in archives; an instance under a legal deadline runs `VACUUM FULL` or `pg_repack` on that child table, which rewrites it.

### 5.3 Effect on projections, and what remains

*Sources: [0006](../decisions/0006-log-integrity-and-erasure.md) §7, A38, A39; [0012](../decisions/0012-api-requirements.md) §2.1; [0015](../decisions/0015-record-format-and-partition-registry.md) §1, §2.*

Projections replay the `erase` record and remove everything derived from the erased parts: resolved and source-graph triples, metadata-graph revision nodes, content hashes in the version cursor, and search entries. Rebuilding from the log excludes erased bodies automatically. What each erasure removes:

| Part erased | Effect | Action API flags ([0012](../decisions/0012-api-requirements.md) §4) |
|---|---|---|
| Content (a page record's `text`) | The change, page text, event parameters or record body are gone | `texthidden`, `erased` |
| Comment | The summary disappears from history, recent changes, diffs and the metadata graph | `commenthidden`, `erased` |
| Attestation | The actor and job are removed. The record stays in the entity's history and keeps its IDs (§2.5), attributed to no one | `userhidden`, `erased` |

Hiding ([0001](../decisions/0001-revision-metadata-rdf.md) §4) is a projection-level flag with the same three bits, and the content stays in the log. Erasure of a part is the irreversible form of hiding that part.

**What remains after erasure:** each target's header. That is its partition, offset, time appended, payload type, key, body commitment and its revision, log and page IDs; erasure does not free an ID. The commitment is salted (§2.3), so the erased content cannot be confirmed from it. That something was recorded about key K at time t remains visible.

**This follows MediaWiki's precedent.** Revision deletion and suppression keep the revision's row (its ID, page and timestamp) and hide its content, summary or username. Erasure keeps the same kind of trace, and goes further in one respect. MediaWiki keeps an unsalted SHA-1 of deleted text in its database, which could confirm a guess at that text. An erased record's commitment is salted, so it cannot.

**Later records.** Change sets are deltas, so erasing a record can leave later records that refer to what it created. Replay skips a change set whose content is erased and folds the remaining ones: every later state of the entity in that partition is re-folded without it, and its graph state, composition and RDF follow. To remove an entity entirely, erase by key.

**Who re-derives.** The writer brings the targets' views to what a rebuild derives from the erased log, in the unit of work that appends the `erase` record: the activity rows, a page's stored text, an entity's states and its version cursor, set back to the newest change set left, with that one's content hash. A subject erased whole is gone: a page's row, redirect, search text, links, categories and stored texts go, redirects to it no longer resolve, and its title may be created again under a new page ID; an entity is folded to nothing and its resolved rows follow. The `erase` record's own projections are its `erase/erase` activity row and the notifications it removes, so a rebuild from the log needs nothing more. An erased activity row keeps its target; its visibility carries an erased bit for each part (16 content, 32 comment, 64 attestation) beside MediaWiki's hidden bits, and the Action API's `erased` flag follows them. The purges an erasure starts are [03](03-storage-caches-and-search.md) §9.6's.

### 5.4 Mirror partitions and upstream redaction

*Sources: [0006](../decisions/0006-log-integrity-and-erasure.md) §7; [0015](../decisions/0015-record-format-and-partition-registry.md) §4.*

Upstream tombstones followed by compaction still erase mirrored data ([0002](../decisions/0002-source-graphs-and-mass-ingest.md) §5). `erase` is also allowed in a mirror partition, for a takedown that cannot wait for the next compaction; the erase route does not reach a mirror partition yet (§5.1). Compaction later drops the header too, but for the record that claims the key's highest revision ID, whose header stays with its parts erased (§6).

**Redaction is partial erasure.** When upstream hides part of a revision or a log event, the sync job erases that part with reason class `upstream`: a hidden comment erases the comment part of the `scatter:v0/upstream-revision` record (§2.6), a hidden user erases that record's attestation part, and hidden content erases the content part of the observed `put`. A `put`'s own comment and attestation are the sync job's, not upstream's, so they are never redacted; and upstream cannot hide its current revision's content, so a `put` is redacted only where a `full`-history mirror keeps an older one ([0006](../decisions/0006-log-integrity-and-erasure.md) A44). No redacted copy is written before erasing. The visibility bits a projection reports are derived from which parts are erased with reason `upstream`. Outright suppression, where an event or revision vanishes from upstream's public record, still erases all three parts.

### 5.5 Copies outside the instance, files and Scatterbase

*Sources: [0006](../decisions/0006-log-integrity-and-erasure.md) §7.*

**Copies outside the instance.** The `erase` record travels on the feed like any other record. Mirrors and exports taken before the erasure can comply only if they process it. Backups must be handled operationally in the same way. Neither can be enforced from the log. Inside the instance, erased bytes survive until vacuumed, and in WAL archives for their retention window (§5.2).

**Files.** An upload record holds the SHA-256 of its file's bytes, which live in a blob store outside the log. Erasing its content part removes that reference, and the bytes are destroyed when no unerased record in their storage scope references them. An operator's **expunge** erases every reference to a hash in every tenant and destroys the bytes at once ([0039](../decisions/0039-files-and-media.md) §8–10; [12](12-files-and-media.md)).

**Scatterbase.** Erasing a signed claim's body makes its signatures unverifiable, while its leaf remains. Whether a claim may be erased is Scatterbase policy. Its decision record routes destructible data to the `mutable` graph.

## 6. Compaction

*Sources: [0005](../decisions/0005-crate-organization.md) §4.2; [0006](../decisions/0006-log-integrity-and-erasure.md) §4, §5, §7; [0013](../decisions/0013-postgres-storage.md) §3, A120; [0058](../decisions/0058-packed-record-storage.md) §6.*

Compaction applies to a partition with the `latest` history policy (§1.2) and removes every record for a key except the newest, and except the record carrying the key's highest revision ID where that is an older one: a deletion or a redirect written without a revision ID would otherwise take with it the revisions the key has claimed, which a mirror's sync reads so as never to claim one twice ([0092](../decisions/0092-following-recent-changes.md) §2; [0013](../decisions/0013-postgres-storage.md) A96). In Postgres it is a batched delete by the keys of the records in a range of offsets:

```sql
DELETE FROM log.record_mirror_wikidata r
 USING (SELECT key, max("offset") AS keep,
               (array_agg("offset" ORDER BY revid DESC, "offset" DESC)
                  FILTER (WHERE revid IS NOT NULL))[1] AS claim
        FROM log.record_mirror_wikidata
        WHERE key = ANY($keys) GROUP BY key) k
 WHERE r.key = k.key AND r."offset" < k.keep AND r."offset" IS DISTINCT FROM k.claim;
```

The keys are those of the records at offsets `from..to`, less any key any tenant retains, since a provider's mirror is the instance's and every tenant reads it, taken 10,000 offsets to a transaction under the partition's append lock; a `full` partition is left alone. A registry provider's follower compacts its mirror by the keys it wrote in a day as the day's job closes ([05](05-providers-and-ingest.md) §5.7), and `triplespace compact --provider {slug} [--from {offset}] [--to {offset}] [--window {n}]` compacts a range by hand, `--window` setting the offsets to a transaction, 10,000 by default ([0013](../decisions/0013-postgres-storage.md) A120). Running either again over the same range removes nothing more. The space the removed rows held is reused by the partition's later rows once the table is vacuumed; the files do not shrink.

Offsets are never reused, so a compacted partition has holes. That is the model [0002](../decisions/0002-source-graphs-and-mass-ingest.md) §2 borrowed from Kafka. A compacted offset keeps its leaf (§4.1); the header is dropped with the record. A tombstoned entity that is not retained loses every record for its key, including the tombstone once its retention policy has been applied, but for the one that claims the key's highest revision ID: that record stays with its content, comment and attestation parts erased (§5), so its header still carries the revision ID the sync reads and nothing of the entity's data remains ([0013](../decisions/0013-postgres-storage.md) A112). Compaction erases those parts in the pass that compacts the key, in the same unit of work, and writes no `erase` record for it: compaction is the cause, as it is of the records it removes. A key is tombstoned here when its newest record is a `tombstone` operation; a tombstone that carries a revision ID is itself the record that claims the highest, so it is the only record kept and there is nothing to erase. A key whose newest record is a redirect, upstream having merged the entity into another, is treated the same: the older record that claims its highest revision ID stays with those parts erased (A113, A114). Removing the tombstone itself is not built. In a `packed` partition the deleted rows' fragment references become candidates for the next candidate sweep, and fragments they shared with other rows wait for a full sweep ([03](03-storage-caches-and-search.md)).

Because a compacted offset keeps its leaf, a sealed segment's tree and its manifest are unchanged by compaction; no manifest is re-signed, and a manifest is one row per `(partition, segment)` with nothing to supersede (§4.2).

Retained mirror entities are exempt from compaction (§1.2).

## 7. Edit conflicts per entity

*Sources: [0006](../decisions/0006-log-integrity-and-erasure.md) §8, A59; [0015](../decisions/0015-record-format-and-partition-registry.md) §2; [0083](../decisions/0083-write-path-in-three-tiers.md) §1; [0084](../decisions/0084-wikibase-writes-against-the-resolved-view.md) §5.*

A change set in the local graph may carry a **base**: the offset of the latest record for that key that the client saw, which `baserevid` decodes to (§2.5). The check is a step of the appending transaction, made against the local graph alone ([0083](../decisions/0083-write-path-in-three-tiers.md) §1). It locks the partition against other appends before it reads the key's newest record, so a record that another unit of work has appended and not yet committed is waited for and then seen; a write that loses that race is a conflict ([0006](../decisions/0006-log-integrity-and-erasure.md) A45).

- **The check is per source graph.** A base in the local partition is checked against the local partition's newest record for the key. A base in a mirror partition asserts only that the key still has **no local record**, which the appending transaction checks as it checks any base; a mirror advancing is never a conflict, because nothing a local assertion depends on changed. The one operation whose meaning depends on mirrored state, an `override` naming a mirrored statement, is checked by whether that statement still exists in the graph's current state, not by a revision number: as the record is appended, a graph of the statement's entity, mirrored or projected ([06](06-statements-and-properties.md) §7.6), must hold it, whatever revision that graph is at, and an `override` of a statement none holds is refused ([0006](../decisions/0006-log-integrity-and-erasure.md) A45).
- **A stale local base is patched where it can be.** When a newer local record exists but the change set touches no statement UUID, term, alias or sitelink that a later local record touched, the write is accepted and the response carries the warning `wikibase-conflict-patched`, as Wikibase does; otherwise the Action API reports `editconflict`, naming the current `lastrevid`, and a REST write that carries a base answers HTTP 409 ([0006](../decisions/0006-log-integrity-and-erasure.md) A40). No REST entity write takes a base yet; a REST thread write does, and a stale one answers 409 `editconflict` without a patch ([0006](../decisions/0006-log-integrity-and-erasure.md) A59). Statement modules on disjoint GUIDs therefore never conflict. A label, a description and the aliases are each touched per language, a reference or qualifier as part of its statement, and an operation other than an `add`, `remove` or `override`, or one that replaces the entity whole, touches everything. A patched write goes ahead on the latest local record, the state its operations were computed against. Where what a later record touched cannot be told, because a later record's content is erased, or a compaction has replaced the base, which cannot happen in the `local` partition while its history is `full` ([0006](../decisions/0006-log-integrity-and-erasure.md) A59), the write is an `editconflict`, and so is one whose base a record appended after the patch was worked out has made stale, which the appending transaction's own base check catches (A41).
- A base is **required** for replacing a local entity wholesale ([0002](../decisions/0002-source-graphs-and-mass-ingest.md) §8.2): a `create-or-add` with `overwrite` whose match key finds an entity carries `baserevid`, the revision it replaces, decoded and checked as any base is, and one without is refused ([0002](../decisions/0002-source-graphs-and-mass-ingest.md) A50). `clear` in `wbeditentity` is no wholesale replace: it removes every local assertion one by one ([18](18-api.md) §2), and takes a base only as any module does.
- A base is **optional** for everything else, as `baserevid` is in Wikibase. Bulk jobs that merge by default do not send one.

The check needs an index from each key to its latest local offset, which is the version cursor, and the local graph's current state, which is `view.graph_state` ([0083](../decisions/0083-write-path-in-three-tiers.md) §4; [03](03-storage-caches-and-search.md)). The diff of a `wb*` write against the resolved view, and what each module becomes, are in [18](18-api.md).

Scatterbase's prior-use acknowledgments are the same check applied to each term instead of each entity. They are not implemented here. They can be carried in the attestation and checked by Scatterbase's own acceptance code.

## 8. Verification and export

*Sources: [0006](../decisions/0006-log-integrity-and-erasure.md) §9.*

### 8.1 What a bundle holds

*Sources: [0006](../decisions/0006-log-integrity-and-erasure.md) §9.1; [0015](../decisions/0015-record-format-and-partition-registry.md) §1; [0058](../decisions/0058-packed-record-storage.md) §1; [0103](../decisions/0103-export-transfer-and-backup.md) A15.*

**An export bundle** holds, for each exported partition:

- its segments, with headers and bodies;
- every checkpoint and segment manifest;
- the configuration records that register and rotate keys, and the `graph:` record that names the partition, its hash function, `k` and its policies (§1.2);
- for each exported partition that holds client-signed records, the `scatter:v0/key` records of the `actors` partition for every actor whose signatures appear (§2.4).

It needs nothing else to verify. Bundles are written in the logical form (§2.7), whichever backend is live.

**What is built** ([0103](../decisions/0103-export-transfer-and-backup.md) A15). Every bundle holds the first three. The `graph:` records travel in the `config` partition that holds them: a tenant's export and backup include its `config`, whose policy is `public`, and a backup of the instance includes every `config`. No bundle yet carries actors' `scatter:v0/key` records apart from their partition, since no record is client-signed yet (§2.4): a backup holds the `actors` partition whole, and an export, which leaves it out, will carry its signers' keys once client signatures are written.

### 8.2 Scopes

*Sources: [0006](../decisions/0006-log-integrity-and-erasure.md) §9.2, A32; [0103](../decisions/0103-export-transfer-and-backup.md) §1, A15, A16.*

**A bundle has a scope**, which decides what it holds ([0103](../decisions/0103-export-transfer-and-backup.md) §1):

- an **export** publishes: a public bundle, a dump, the update stream, outbound federation. It holds only what the export policies of [02](02-graphs-rdf-and-query.md) §1.1 allow, in its visible form: every part an anonymous reader may not read, hidden, suppressed or restricted, is carried as its commitment, as an erased part is, so every proof still verifies; and a record about a target a confidential restriction hides is carried as its leaf alone, header included, as a compacted record is, since its header would name a target that is answered as absent ([09](09-security-and-moderation.md) §5.4; [0103](../decisions/0103-export-transfer-and-backup.md) A1). Both are listed in the bundle's `withheld.cbor`, so that `verify` accounts for them; anything missing that the list does not name still fails ([0006](../decisions/0006-log-integrity-and-erasure.md) A30);
- a **transfer** hands one tenant from one operator to another ([0018](../decisions/0018-tenants.md) §10; [08](08-tenants-and-instances.md) §6.2): every partition of the tenant but its `private` ones, every present part in full, with the move's extracts, sealed whole to the receiving instance;
- a **backup** is the operator's own copy of its instance, from which it may also be rehosted ([08](08-tenants-and-instances.md) §6.7): every partition, `private` ones included, held under the custody rules of [20](20-web-tier.md) §5.3. It is the binary's own, so that rehosting needs no Postgres tools ([0103](../decisions/0103-export-transfer-and-backup.md) A2). Beside the partitions it holds the partition registry's rows, the `private` schema **encrypted to a key** the operator names, the `ops` state that no rebuild recovers, the rejects files and the file blobs. A restore loads the log, rebuilds every projection from it, and re-gives the roles and grants; a backup written under an older schema is migrated forward as it is restored. A **snapshot** backup is the alternative form: every table copied from one snapshot, `private` encrypted as in the bundle, restored as it was without a rebuild, faster to restore but not a bundle `verify` can check.

**What a backup does with each `ops` table** is a class the table's comment carries and `triplespace_db::ops` checks against the live schema, as `private` tables carry their portability ([0103](../decisions/0103-export-transfer-and-backup.md) A4); `triplespace_db::ops::OPS_TABLES` lists every table with its class and the reason for it ([0103](../decisions/0103-export-transfer-and-backup.md) A15). A table is **carried** as it is, for state a rebuild cannot recover: queued work (`job_queue`, `entity_fetch`), followers' positions (`repo_cursor`), and the epochs that cache keys and cursors include (`visibility_epoch`, `tenant_epoch`, `cache_epoch`); **sealed**, carried but encrypted with `private`, for operational state that holds personal data (`delivery`, whose rows are outgoing messages with their addresses); or **left** out, for what the restore's migrations and rebuild fill or a restored instance starts empty (`migration`, the projections' positions and queues, `purge`). A job running at the backup's instant has a stale claim once restored and runs again, as after a runner's crash. A restore advances every tenant's `visibility_epoch` to the restore's time in microseconds, so that no cache key a restored instance makes is one the old instance may have used after the backup.

**A backup's `private` is sealed to the backup key set** ([0103](../decisions/0103-export-transfer-and-backup.md) A3). In either form, each backup encrypts `private` under a data key of its own, splits that key into one share for each key of the instance's **backup key set**, so that any `k` of the shares rebuild it, and seals each share to its key; the backup carries the sealed shares and names the set. The set is a record of the instance `config`, holding the keys' public halves and `k`, registered or replaced by the instance's `owner` or, on an instance with no owner account, by its operator through the command line. `k` is 1 unless the operator raises it, so that any one key restores a backup however many the set holds. A key's private half never reaches the instance: keys are generated off it, and a restore asks `k` holders each to unseal their share, then combines the shares. A new set applies to the backups made after it; an older backup keeps the set it was made under, and sealing it to a new set is an operator's act, done by hand with `k` of the old keys, never by the instance.

**How the set is built** ([0103](../decisions/0103-export-transfer-and-backup.md) A5, A6). A key is an X25519 key pair: `triplespace backup-key generate` writes the secret half to a file only its owner may read, `backup-secret:…`, and prints the public half, `backup-key:…`, whose ID is the first eight bytes of its SHA-256 in hex. The set is the instance `config` record `backup-keys:set`, `{"keys": [...], "threshold": k}`; a backup names the record's offset. The instance's `owner` registers or replaces it with `PUT /backup-keys` at the farm base, which needs `ts-backup-keys`, an instance right no group but `owner` holds; `GET /backup-keys` shows it. `triplespace backup-key register` registers it as the operator, and refuses while the instance has an owner account. Each share is sealed to its key by an ephemeral X25519 agreement, HKDF-SHA256 salted with both public keys, and XChaCha20-Poly1305, its associated data naming the backup and the key, so that a share moved to another backup or holder does not open. With `k` above 1 the data key is split by Shamir's scheme over GF(256) (`vsss-rs`); with `k` 1 each share is the data key. `triplespace backup-key unseal` turns a holder's sealed share into a share file, `backup-share:…`, offline; `reseal` rebuilds the data key from `k` share files and seals it to another set, keeping the backup's own context.

Bundles also take `--blobs include|list|omit` ([0039](../decisions/0039-files-and-media.md) §14); a transfer takes `include`.

**What is built.** `triplespace export --scope backup --out {dir}` writes every partition, or with `--tenant` one tenant's, verbatim from one `REPEATABLE READ` snapshot, with every checkpoint and manifest, the instance's `key:` records, and each partition's registry row (tenant, graph IRI, history, integrity, export policy, hash) in `bundle.cbor`, for a restore to register it as it was. File bytes are not included and `--blobs` is not taken yet: the blob store exists, but no record names a blob until upload records are built (§5.5; [0103](../decisions/0103-export-transfer-and-backup.md) A14). Nor are rejects files: a job writes them to the path its `--rejects` names, which no store records, so the operator copies any worth keeping by hand ([0103](../decisions/0103-export-transfer-and-backup.md) A15). The snapshot form is not built. A backup of the whole instance also writes its **sealed sections** from the same snapshot ([0103](../decisions/0103-export-transfer-and-backup.md) A7, A8): `sealed/key.cbor`, its data key sealed to the backup key set in force; one file per table of `private` and per `ops` table classed `sealed`, the table's binary `COPY` encrypted in chunks of 1 MiB, each chunk's associated data naming the backup, the table, the chunk's index and whether it is the last, so that no file opens in another backup or under another name and none can be reordered or cut short; and `sealed/manifest.cbor`, naming the set's record, each table's file and columns, and every migration the database had applied, for a restore to load each table into the schema it came from and migrate it forward. Before sealing, every `private` and `ops` table's class is checked against the live schema, so that none is left out unclassified. With no backup key set registered, a backup refuses, unless `--without-private` asks for one without its sealed sections; a backup of one tenant needs it, since `private` holds every tenant's rows together; and `bundle.cbor`'s `sealed` says which a backup is. A backup of the whole instance also writes its **carried sections**, `carried/` ([0103](../decisions/0103-export-transfer-and-backup.md) A9): the binary `COPY` of each `ops` table classed `carried`, in the clear, each file's length and SHA-256 ([0103](../decisions/0103-export-transfer-and-backup.md) A13), the value of every sequence in `log`, which numbers each tenant's revisions, log events, pages, users, minted entities and surrogates, and the migrations the database had applied ([0103](../decisions/0103-export-transfer-and-backup.md) A11).

**`triplespace restore --bundle {dir} --share {file}…`** brings a whole instance's backup back into an empty database, one never migrated, with no Postgres tools ([0103](../decisions/0103-export-transfer-and-backup.md) A9, A12). It refuses a bundle that is not a backup, a backup that did not finish, whose `bundle.cbor` lacks `sealed`, and one whose manifests name a table or file no backup writes ([0103](../decisions/0103-export-transfer-and-backup.md) A16). Opening the bundle holds each partition's files to the size and root `bundle.cbor` states for it, so that a bundle that lost a segment file, or a partition, is refused ([0103](../decisions/0103-export-transfer-and-backup.md) A13). It reads every carried and sealed table file through before it touches the database, holding each carried file to its digest. It checks the bundle and opens its sealed sections with the shares given (or leaves them, with `--without-private`); reads the farm from the backup's own instance `config`; migrates the database, which makes the schemas, roles and grants; registers each partition from its registry row and appends every slot verbatim, compacted and erased ones included, in blocks of up to 8,192 slots and 32 MiB by `COPY` ([0103](../decisions/0103-export-transfer-and-backup.md) A16), each slot first checked for its place and against its commitment, with its checkpoints and segment manifests, each verified under the bundle's key chain and against the tree the slots fold to, a partition that does not match being refused ([0103](../decisions/0103-export-transfer-and-backup.md) A10); makes the `log` sequences at the values carried; rebuilds every projection; then replaces what the rebuild wrote in the carried and sealed tables with the backup's rows, since the backup is their record (an inbox's read marks, a queued job); sets every sequence of `ops` and `private` past the rows loaded, and `private.login_id` past every login the log holds, which matters where the sealed sections were left out; advances every tenant's `visibility_epoch` to the restore's time, giving a row to a tenant the backup held none for; and migrates once more, giving every partition its grants. **A backup written under an older schema is migrated forward by the migrations themselves** ([0103](../decisions/0103-export-transfer-and-backup.md) A11). Both manifests record every migration the database had applied, with its checksum. The restore applies exactly those, in its own binary's order, loads the carried and sealed tables into the schema they came from, and applies the rest over them, as a live database of that age would have had them applied; it sets the rows that leaves aside in a schema of its own, `ts_restore`, and empties the tables, loads the log and rebuilds as in any restore, and puts the rows back in place of what the rebuild wrote. A backup that names a migration the binary lacks is a newer binary's and is refused, as is one whose recorded checksum differs, both before anything is made, so that the database stays empty for another try ([0103](../decisions/0103-export-transfer-and-backup.md) A16). A later migration runs before the log is loaded, so it can convert a `private` or `ops` table only from that table's own rows. A backup that records no migrations is taken to be of the binary's own schema, and refused if a table's columns differ. A backup of one tenant has no carried sections and is not restored this way. `--scope export --tenant {slug}` writes the visible form of the tenant's `public` partitions, deciding each record from its activity row by the one statement of the row rules the feed's query and the export reader share, the SQL, which a database test runs both ways over the same rows ([0006](../decisions/0006-log-integrity-and-erasure.md) A31, A32); a tenant an anonymous reader may not read has no export, and the transfer scope is refused until built ([0006](../decisions/0006-log-integrity-and-erasure.md) A28, A29).

### 8.3 `verify`

*Sources: [0006](../decisions/0006-log-integrity-and-erasure.md) §9.3; [0015](../decisions/0015-record-format-and-partition-registry.md) §1; [0081](../decisions/0081-recovery-keys-and-continuations.md) §8.*

**`verify` checks three levels:**

1. **Structure.** Strict CBOR decoding, leaf hashes, the root at every checkpoint, checkpoint signatures, consistency proofs between successive checkpoints, and gapless offsets. For a tenant, level 1 also reports its **chain of custody** ([08](08-tenants-and-instances.md) §6.8): the tenant's origins in order, each with its key and the record linking it to the next (a signed rotation, a `recovered` continuation with whether its delay has passed and whether it was cancelled, or an `unauthorized` one); each partition's tail ranges attested only by the host that appended them; the witness cosignatures on each `config` checkpoint; and any fork. A `recovery-key` record without valid recovery signatures is reported and ignored.
2. **Bodies.** Every present part against its leaf and the commitment: a present part hashes to a leaf that reproduces the commitment; a missing part carries its leaf and is named by an `erase` record, and the verifier reports it as erased, naming the erasing offset; a missing part with no `erase` record, or anything else, is a failure. Every blob a present upload record names, at depth `presence` or `full`; a missing object with no `erase` accounting for it is a failure ([0039](../decisions/0039-files-and-media.md) §14). Every present client signature against the key records in the bundle (§2.4). Every instance attestation's signature against the key chain, with the key current when the record was appended ([0040](../decisions/0040-instance-prerogatives.md) §8).
3. **Projections** (optional and expensive). Rebuild projections from the log and compare them with the stored ones.

**What is built.** `triplespace verify {dir}` checks levels 1 and 2 (`--level structure|bodies`, `bodies` by default), counts what the bundle withheld beside what was erased, prints one line per partition with its problems, and exits non-zero on any; a body that no longer matches its header already fails as the bundle is opened. Level 1 does not yet report the chain of custody, and level 2 does not yet check blobs or client signatures: it counts and reports the client signatures it left unchecked, since it loads no actor keys (§2.4; [0006](../decisions/0006-log-integrity-and-erasure.md) A52). Level 3 needs a database and is not built ([0006](../decisions/0006-log-integrity-and-erasure.md) A28, A29).

### 8.4 Inclusion proofs

*Sources: [0006](../decisions/0006-log-integrity-and-erasure.md) §9.4.*

**Inclusion proofs** are available for any record against any later checkpoint. With one, a third party can check that a particular revision is in the log without holding the whole log. They are served by the record and proof routes ([17](17-federation-and-publication.md) §1.1) and carried by the `records` export ([21](21-special-pages.md) §4.4).

### 8.5 The authority extract

*Sources: [0006](../decisions/0006-log-integrity-and-erasure.md) §9.5.*

**Bundles carry an authority extract:** the authority records the tenant's instance attestations cite, with inclusion proofs and with the operator's attestation part withheld ([0040](../decisions/0040-instance-prerogatives.md) §8).
