# 0103. Export, transfer and backup

- **Status:** Proposed
- **Date:** 2026-11-07
- **Updated:** 2027-01-01 (A25)
- **Author:** James Hare / Claude Opus
- **Uses:** [0039](0039-files-and-media.md), [0081](0081-recovery-keys-and-continuations.md)

## Context

Every graph has an export policy (0005 §4.1): `public`, published to external stores; `internal`, served by the API but never exported; `private`, never projected, placed on a feed or exported (0007 §8). The policies were written with publication in mind, and the documents then used "export" for every copy of the data that leaves the live database, which made them say more than intended:

- Moving a tenant (0018 §10) carries its `log` and `actors` partitions, which are `internal`, "as an export bundle", while export bundles follow each graph's export policy (0006 §9). Read literally, a move could not carry the tenant's own log.
- The move bundle holds hidden, suppressed and restricted parts in full, but only the private extract was sealed to the receiving instance (0027 §4); the bundle itself travelled however the operators chose.
- Rehosting an instance carries `private` (0018 §10), which "never exported" seemed to forbid.
- The full dump (0013 §8), served at `{base}/dumps/` (0022 §1), carries the `metadata` graph, which was `internal`, and was described as the instance's own export "for backups"; 0023 §7 called it "a full dump made by the instance for itself".

Building the dumps (SCA-301) and discussing how to relaunch an instance or a tenant elsewhere brought these together. The `metadata` graph was kept out of external stores to keep the external contract simple (0001's Consequences), not because it is sensitive: what it holds, revision metadata and log events, the API already shows, and Wikimedia publishes the same in its stub-meta-history dumps.

### Direction

James's direction, from the design discussion of 2026-11-07:

- **"I agree with naming the bundle scopes explicitly."**
- **"I am fine with keeping the grace period for trusted-move tenants in case the tenant has to move back."**
- **"Your described behavior of restricted content on tenants moved to new instances sounds correct; you need to verify you are who you say you are to get access to your old privileges."**
- **"I guess then the differentiation is between export and *backup*"**
- On reclassifying `metadata` as exportable: **"Yes, full dump only"**.
- Asked how a move the old operator does not sign should treat restricted content, James chose that a **`recovered` continuation carries the tenant's restricted content and an `unauthorized` one only the export scope**, with suppressed and confidential parts never travelling this way and restricted content held until the recovery delay has passed.
- Asked, James chose the name **transfer** for the middle scope, to **seal the whole transfer bundle** to the receiving instance's key, and to **state the rule** that no export carries a surrogate's raw value.

## Decision

### 1. Three scopes: export, transfer and backup (amends 0006 §9)

*Current text: [01](../architecture/01-log-and-records.md) §8.2.*

### 2. Export policies say which scopes carry a partition (amends 0005 §4.1; amends 0007 §8; amends 0056 §6)

*Current text: [02](../architecture/02-graphs-rdf-and-query.md) §1.1; [07](../architecture/07-actors-and-accounts.md) §1.6; [09](../architecture/09-security-and-moderation.md) §5.4.*

### 3. A transfer is sealed whole (amends 0018 §10; amends 0027 §4)

*Current text: [07](../architecture/07-actors-and-accounts.md) §8.5; [08](../architecture/08-tenants-and-instances.md) §6.2.*

### 4. Backups and rehosting carry everything (extends 0018 §10; amends 0023 §7)

*Current text: [08](../architecture/08-tenants-and-instances.md) §6.7; [09](../architecture/09-security-and-moderation.md) §6.5.*

### 5. The metadata graph is exportable, in the full dump only (amends 0001 §2; amends 0013 §8; amends 0011 §2)

*Current text: [02](../architecture/02-graphs-rdf-and-query.md) §1.5, §4.1; [16](../architecture/16-logs-feeds-and-notifications.md) §1.2.*

### 6. No export carries a surrogate's raw value (extends 0007 §5)

*Current text: [07](../architecture/07-actors-and-accounts.md) §1.4.*

### 7. A transfer without the old operator (amends 0018 §10; amends 0027 §4; uses 0081 §3, §4)

*Current text: [07](../architecture/07-actors-and-accounts.md) §8.5; [08](../architecture/08-tenants-and-instances.md) §6.3.*

## Alternatives considered

- **Keep "export" for every copy and add exceptions** ("never exported, except by a move or a backup"). It is what the documents had drifted into, and each exception had to be restated wherever a policy was.
- **Make the full dump a backup or transfer artifact**, unpublished, so that `metadata` could stay `internal`. The full dump is the only public RDF of an instance's history, and nothing in `metadata` needed hiding once visibility is applied.
- **Seal only the private extract**, as before. The partitions carry what the instance shows no anonymous reader, so the bundle is as sensitive as `private`.
- **Call the middle scope "move"**, after "moving a tenant". "Transfer" names what kind of copy it is, beside export and backup, rather than the act.

## Consequences

- **"Never exported" means what it says.** A rehost or a backup is not an export, so no export policy limits it; its limits are the custody rules of 20 §5.3.
- **A tenant's restricted content travels in full and stays restricted.** The ACLs, groups and memberships travel with it; logins do not, so a member regains access only by reclaiming the account (08 §6.4), and until then only the new instance's operators read it by prerogative.
- **The old instance keeps the moved tenant's partitions read-only for the grace period** (08 §6.6), so the tenant can move back; until then the old operator still holds restricted content, under backup custody.
- **The full dump publishes revision metadata and log events** in their visible form: names an account later vanishes from remain in dumps already downloaded, as they do in Wikimedia's dumps; the update stream carries the erasure to consumers that follow it (02 §6.3).
- **A community can leave a vanished or hostile host with its own restricted content**, if its recovery-key holders sign; a leaked backup without them yields only what an anonymous reader could already see, and the continuation says `unauthorized` to every reader. Nothing here stops a leak itself: an instance backup holds every tenant and `private`, and only encryption at rest and the custody rules of 20 §5.3 protect it.
- **A raw upstream IP, or any surrogate's raw value, is in no RDF, dump, stream or federated copy.** The MediaWiki XML export writes it where the page's history shows it (A23), and transfers and backups carry it, since they carry the `actors` partition.

## Open questions

- **Q1. A transfer without the old operator.** *Settled by §7.*
- **Q2. The key `private` is encrypted to.** *Settled by A3.*

## References

- [docs/registry/graphs.toml](../registry/graphs.toml): the export policy of every graph.
- Wikimedia's XML dumps, which publish revision metadata with user names (`stub-meta-history`).

## Amendment log

### A1. A confidential target's records are exported as leaves alone

- **Date:** 2026-11-07
- **Source:** Direct: James, design discussion of 2026-11-07
- **Change:** amends §1
- **Summary:** §1 carried every part an anonymous reader may not read as its commitment, the header kept. A record's header names its key, payload type, time and revision, so for a target a confidential restriction hides, which is answered as a target that does not exist (0056 §5), the header itself would show that it exists. Asked, James chose that such a record is exported as its leaf alone, header included, as a compacted record is: the tree still folds and every other proof verifies, but nothing says what the offset held. Restricted and hidden targets keep their headers with their parts withheld. Chapter text: 01 §8.

Replaced text: 01 §8.

### A2. A backup is the binary's own, with `private` encrypted

- **Date:** 2026-11-12
- **Source:** Direct: James, design discussion of 2026-11-12
- **Change:** extends §1; amends §4
- **Summary:** Rehosting was "a Postgres restore plus the rejects files and the `private` schema", which needs Postgres's tools and a role set-up by hand (0013 A97). James decided, choosing among a snapshot copy, the log bundle and a hybrid: (1) **the backup is the log bundle by default**: it carries, beside every partition, the partition registry's rows, the `private` schema, the `ops` state no rebuild recovers, the rejects files and the file blobs, and a restore loads the log and rebuilds every projection; (2) **a snapshot backup is offered as well**: every table copied from one snapshot and restored without a rebuild, faster but not verifiable; (3) **`private` is encrypted to a key**, in either form (which key is Q2); (4) **a restore migrates forward** a backup written under an older schema; (5) the rejects files and blobs travel in the backup. A Postgres restore remains a way to rehost.

Replaced text: 08 §6.7.

### A3. The backup key set

- **Date:** 2026-11-12
- **Source:** Direct: James, design discussion of 2026-11-12
- **Change:** extends §1, §4
- **Summary:** A2 left open which key a backup's `private` is encrypted to (Q2). James decided, among the instance key, a recovery key of 0081 and a key of its own: (1) **a dedicated backup key set**, which may hold several keys: each backup's data key is split into a share per key, any `k` of which rebuild it, each share sealed to its key, so that making a backup needs only the public halves and restoring one needs `k` holders, none of whom reveals a private key; (2) the set is registered or replaced by the instance's `owner`, or, where the instance has no owner account, by its operator through the command line; (3) **`k` defaults to 1**: any one key restores, however many the set holds, and the operator may raise it; (4) a new set applies to later backups only; an older backup keeps its set, and re-sealing it to a new one is a direct act of an operator with the old keys, which the instance cannot do itself.

### A4. What a backup does with each `ops` table

- **Date:** 2026-11-12
- **Source:** Direct: Claude, while building the `ops` classification (SCA-355), 2026-11-12; confirmed by James, 2026-11-12, with (5) added
- **Change:** extends §1
- **Summary:** A2 carries "the `ops` state that no rebuild recovers" without naming it. The calls made: (1) **three classes**, each `ops` table's comment, `backup: carried | sealed | left`, checked against `triplespace_db::ops::OPS_TABLES` as `private` tables' portability is, so that no `ops` table exists unclassified; (2) **`delivery` is sealed**, carried but encrypted with `private` under A3's key set: its rows are outgoing messages complete with their addresses and bodies, verification codes among them; (3) **carried**: `job_queue`, uploads included, a job running at the backup's instant running again after a restore as after a runner's crash; `forwarder_key`; `repo_cursor`, a hint the version cursor could rebuild, carried as small and saving polling from the start; and `visibility_epoch`, part of every cache key; (4) **left**: `migration`, which the restore's migrations write; `projection_state` and `projection_work`, which the rebuild fills; and `purge`, purges for caches a restored instance does not have; (5) **a restore advances every tenant's `visibility_epoch`** to the restore's time in microseconds (James, in confirming): the old instance may have raised the epoch after the backup and cached entries under the very values the backup holds, as under any value from before, so neither carrying the value nor starting at 0 keeps a restored instance from meeting them; no epoch the old instance counted to can reach the restore's time, and later bumps count on from it.

### A5. How a share is sealed and the key split

- **Date:** 2026-11-12
- **Source:** Direct: James, design discussion of 2026-11-12
- **Change:** extends §1, §4
- **Summary:** For A3's set, James chose, among X25519 with HKDF and XChaCha20-Poly1305, the `age` format and HPKE: **each share is sealed by an ephemeral X25519 agreement with the holder's key, HKDF-SHA256, and XChaCha20-Poly1305**, the AEAD already sealing `private`'s secrets at rest; and, between Shamir's scheme written here and a crate, **the `vsss-rs` crate** for splitting the data key when `k` is above 1. The owner's route to register the set comes with the command line's, not after it.

### A6. The record, the right, the formats

- **Date:** 2026-11-12
- **Source:** Direct: Claude, while building the backup key set (SCA-362), 2026-11-12; confirmed by James, 2026-11-12
- **Change:** extends §1, §4
- **Summary:** The calls made building A3 and A5: (1) **`ts-backup-keys`**, a new instance right, `ungranted` like `ts-keys`, so that `owner` alone holds it, guards `PUT /backup-keys` at the farm base; `GET` needs only reading; (2) the set is the instance `config` record `backup-keys:set`, `{"keys", "threshold"}`, `threshold` 1 when absent, one set at a time, and a backup names the record's offset; (3) `triplespace backup-key register` **refuses whenever the instance has an owner account** (a member of the primary tenant's `owner` group), reading A3's "where the instance has no owner account" literally, though the operator could write the record by other means; (4) the text forms `backup-key:`, `backup-secret:` and `backup-share:`, base64url without padding; a key's ID the first eight bytes of its SHA-256; the HKDF salt both public keys, its info and the AEAD's associated data `scatter-backup-share-v1`, the backup's context and the key ID, so that a share moved to another backup or holder does not open; (5) with `k` 1 the data key is not split, since `vsss-rs` needs a threshold of at least 2, and each share is the data key itself; (6) `x25519-dalek` 2, which shares `curve25519-dalek` 4 with `ed25519-dalek`, and a `rand_core` 0.10 adapter over `getrandom`, rather than a second `getrandom`; (7) the sealed key is a CBOR value of its own, which `unseal` reads and `reseal` rewrites in place; where a backup carries it is SCA-354's.

### A7. A backup without a key set

- **Date:** 2026-11-12
- **Source:** Direct: James, design discussion of 2026-11-12
- **Change:** extends §1, §4
- **Summary:** A backup seals `private` and the sealed `ops` tables to the backup key set (A3, A4). James decided, among refusing always, warning and leaving them out, and refusing unless told: **a backup with no key set registered refuses, unless `--without-private` asks for one without its sealed sections**, and the bundle records which it is, so that nobody gets a backup without `private` by accident.

### A8. The sealed sections

- **Date:** 2026-11-12
- **Source:** Direct: Claude, while building the sealed sections (SCA-354), 2026-11-12; confirmed by James, 2026-11-12
- **Change:** extends §1, §4
- **Summary:** The calls made: (1) a backup's sealed sections are `sealed/` in the bundle: `key.cbor`, the data key sealed to the set; one file per table, the table's binary `COPY` of its columns but generated ones, from the backup's own snapshot; and `manifest.cbor`, naming the set's record by offset, each table's file and columns (name, type, identity), and every migration the database had applied with its checksum, which a restore needs to load each table into the schema it came from and migrate it forward (SCA-358); (2) each file is encrypted in chunks of 1 MiB, each chunk's associated data the backup's context (`backup:{farm}:{created}`), the table's name, the chunk's index and whether it is the last, so that a file opens neither in another backup nor under another name, and its chunks can be neither reordered, dropped nor cut short; (3) no digest of a table's plaintext is stored, since one would let a guess at its contents be confirmed; the AEAD authenticates the bytes; (4) every `private` and `ops` table's class is checked against the live schema before sealing, and a backup with an unclassified table fails rather than leaving it out; (5) **a backup of one tenant carries no `private`** and needs `--without-private`: `private` holds every tenant's rows together, and a tenant's own share of it is a transfer's private extract (§3); (6) `bundle.cbor`'s `sealed` is `true` for a backup with its sealed sections, `false` for one without, and absent from an export; (7) the carried `ops` tables are not yet written: they come with the restore (SCA-357), as A4 has it.

### A9. The carried sections and the restore

- **Date:** 2026-11-12
- **Source:** Direct: Claude, while building `triplespace restore` (SCA-357), 2026-11-12; confirmed by James, 2026-11-12
- **Change:** extends §1, §4
- **Summary:** The calls made: (1) a backup of the whole instance writes `carried/`: each `ops` table classed `carried`, its binary `COPY` in the clear, and the value of every sequence in `log`, read in the backup's snapshot, since without them a restore would hand out revision, page, user and entity IDs restored records already hold; the sequences of `ops` and `private` are not carried, since each numbers a column of a table the backup holds and a restore sets it from that column; a backup of one tenant has no carried sections; (2) the restore reads the farm from the backup's own instance `config` (its `farm` record), since the projections need it before there is a registry to read it from; (3) **the order**: migrate; register each partition from its registry row and append every slot verbatim, one unit of work a partition, with its checkpoints and manifests; make the `log` sequences; rebuild every projection; then empty and load the carried and sealed tables, since the backup and not the replay is their record (a replay recomputes an inbox and loses its read marks); set the `ops` and `private` sequences past their rows; advance every `visibility_epoch` (A4); and migrate again for the partitions' grants; (4) the database must be empty, and a table whose columns differ from the database's is refused, so that a backup written under another schema is caught until SCA-358 migrates one forward; (5) `--without-private` restores a sealed backup without its sealed sections, accounts then unable to log in; (6) slots are appended one statement each, which is correct but slow for a large instance; a bulk path is later work.

### A10. The restore loads slots in blocks and checks the chain

- **Date:** 2026-11-12
- **Source:** Direct: Claude, while building the restore's bulk append (SCA-363), 2026-11-12; unconfirmed
- **Change:** extends §1, §4
- **Summary:** A9 (6) left the restore appending one statement a slot. The calls made: (1) **the restore loads each partition in blocks**, at most 8,192 slots and 32 MiB each, one read of the bundle's segment file and one binary `COPY` of the records and one of the tree nodes a block, inside the partition's one unit of work, as bootstrap mode's writer loads (0013 §9); the order of A9 (3) is unchanged, and the partition's table keeps its indexes during the load, since building them afterwards would be a change to how a partition is registered, not to the restore; (2) every slot is checked before its block is written, as the one-statement append checks it: its partition, its offset next in sequence, and its body against the commitment in its header; no database trigger or constraint did more for the one-statement path, so `COPY` passes none by; (3) **the restore checks each partition's checkpoints and segment manifests against the records as they load**, which A9's restore did not: each is verified under the bundle's key chain for its origin, each checkpoint's root must be the tree's at its size, each manifest's the root of its segment's leaves, the segment full, and none may lie past the records; a partition that fails is refused and its unit of work rolled back; (4) the restore does not run all of `verify`: consistency proofs between checkpoints follow from every root matching the one tree, and record signatures and erasure accounting stay `verify`'s, which an operator runs on a bundle before trusting it; (5) a partition refused leaves the partitions before it loaded, so the database is no longer empty and the restore is run again on a fresh one.

### A11. A backup of an older schema is migrated forward

- **Date:** 2026-11-12
- **Source:** Direct: Claude, while building the restore of an older backup (SCA-358), 2026-11-12; unconfirmed
- **Change:** extends §1, §4
- **Summary:** A2 (4) has a restore migrate forward a backup written under an older schema, and A9 (4) refused one until this was built. The calls made: (1) **the carried sections record the migrations too**, `migrations` in `carried/manifest.cbor`, each with its checksum as the sealed manifest records them (A8), so that a backup without sealed sections says what schema its tables are of; a backup from before this entry is read from its sealed manifest, which is in the clear, and one with neither is taken to be of the restoring binary's schema, refused as before if a table's columns differ; (2) **the restore applies exactly the migrations the backup records**, in the restoring binary's order, loads the carried and sealed tables there, then applies the rest, so that the migrations convert the tables as they would have converted the live database's and the restore converts nothing itself; (3) the rows the migrations leave are **set aside** in a schema of the restore's own, `ts_restore`, and the tables emptied, so that the log's load and the rebuild run as in any restore; after the rebuild they are put back in place of what the replay wrote and the schema is dropped; the tables set aside are the restoring schema's carried and sealed ones, not the backup's, since a migration may add, drop or move one (as `0037` moved `forwarder_key` from `private` to `ops`); (4) the remaining order is A9 (3)'s; (5) **a backup that names a migration the binary lacks is refused** as a newer binary's, and one whose recorded checksum differs from the binary's migration is refused as a changed migration is at any start; (6) a later migration runs with the `log` and `view` schemas empty: one that converted a `private` or `ops` table from the log or a projection, and not from the table's own rows, would not find them in a restore, and no migration does; (7) with `--without-private` only the carried tables are loaded and migrated, and the sealed tables are left as the migrations and the rebuild make them. The test keeps a backup made at migration `0038_ops_backup_classes` as a fixture, and runs a migration no binary has over it.

### A12. What a restore refuses before it starts

- **Date:** 2026-11-12
- **Source:** Direct: Claude, after a review of the backup and restore (SCA-363, SCA-358), 2026-11-12; unconfirmed
- **Change:** extends §1, §4
- **Summary:** The calls made: (1) **an empty database is one never migrated**: the restore refuses a database that has any of the schemas `log`, `ops`, `view`, `private` or `ts_restore`, where A9 (4) refused only one with partitions; a restore that stopped after migrating would otherwise be run again over its own schema, and for an older backup (A11) take the backup's tables for ones the later migrations had already converted; the database is dropped and made again after a restore that did not finish; (2) **a backup whose `bundle.cbor` has no `sealed` is refused** as one that did not finish: `sealed` is written last (A8 (6)), and a backup that stopped before it, for want of a key set or otherwise, was restored as one without `private`, silently; (3) **a manifest names only what a backup writes**: a carried table is in `ops`, a sealed one in `private` or `ops`, none is `ops.migration`, and a file is a plain name in its section, since the restore empties and loads what a manifest names as the database's owner; (4) **A4 (5)'s advance reaches every tenant**: the restore gives every tenant of the registry a `visibility_epoch` row at the restore's time, where it had moved only the rows the backup held, and a row is made at a tenant's first bump, which the old instance may have reached after the backup.

### A13. A bundle says what it holds, and no table is held whole

- **Date:** 2026-11-13
- **Source:** Direct: Claude, fixing what a review of the backup and restore found, 2026-11-13; unconfirmed
- **Change:** extends §1, §4
- **Summary:** The calls made: (1) **`bundle.cbor` states each partition's size and root** as the bundle holds it, `size` and `root` beside its name, and opening a bundle holds the files to them, for `verify` and a restore alike: a bundle that lost a partition's last segment file, the end of one, or the partition's whole directory was otherwise a shorter log that read whole, unless a checkpoint happened to lie past the cut; a bundle from before this entry states neither and opens as before; (2) **the carried sections state each table file's length and SHA-256**, `digests` in `carried/manifest.cbor`: the carried tables are in the clear, and nothing else said a file was whole; the sealed files need none, their last chunk saying that it is the last (A8 (2)); (3) **no table is held whole**: a backup writes each carried and sealed table as its `COPY` arrives, sealing a chunk at a time, and syncs the file; a restore reads and loads each a piece at a time, in one unit of work for all of them; before, each table was held in memory two or three times over and sent to the database as one message, which fails near 1 GiB, and `job_queue` carries uploads; the sealed format is unchanged; (4) **a restore reads every carried and sealed file through before it touches the database**, so that a file cut short or changed, or shares that do not open the backup, are found then and not after the log is loaded and the projections rebuilt; (5) **a restore moves `private.login_id` past every login the log holds**: the sequence was set from `private.login`, which a restore without the sealed sections leaves empty, so that the next login was minted as 1 and its record keyed `login:1`, a key the restored `logins` partition already held; (6) a backup records the migrations the database's own `ops.migration` holds, with the checksums it holds them under, not the list the backing-up binary has (0033 A31), so that a backup of a database a newer binary migrated says so, and an older binary refuses to restore it (A11 (5)) before making anything in the database.

### A14. Blobs wait for upload records, not for the blob store

- **Date:** 2026-12-12
- **Source:** Direct: James, design discussion of 2026-12-12
- **Change:** corrects §1
- **Summary:** A bundle leaves file bytes out, and `--blobs include|list|omit` is not taken, until upload records exist: the blob store (`scatter-blob`) is built, but `scatter-files`, whose upload records name the blobs a bundle would carry, is not. 01 §8.2's account of what is built said file bytes waited for the blob store, and named no state for `--blobs`; an architecture review found the export command has no `--blobs` flag. Chapter text: 01 §8.2.

Replaced text: 01 §8.2 ("file bytes are not included until the blob store exists").

### A15. What a bundle holds, as built: graph records, actor keys, rejects files, the snapshot form, the `ops` list

- **Date:** 2026-12-15
- **Source:** Direct: James, design discussion of 2026-12-15
- **Change:** corrects §1, A4
- **Summary:** 01 §8.1 and §8.2 now say what a bundle holds as built. The `graph:` records travel in the `config` partition, which every tenant's export and backup includes; actors' `scatter:v0/key` records are carried only within the `actors` partition, by a backup, since no record is client-signed yet; rejects files are not carried, since a job writes them to an operator's path that nothing records; the snapshot form is not built; and the list of `ops` tables is `triplespace_db::ops::OPS_TABLES`, the chapter naming tables by kind rather than keeping its own list, which had missed five (`entity_fetch`, `tenant_epoch`, `cache_epoch`, `composition_failure`, `purge_hook`). An architecture review found the gaps; one of its findings, that an export carries no `graph:` record, was wrong, and a test now holds that it does. Chapter text: 01 §8.1, §8.2.

Replaced text: 01 §8.2 (the list of `ops` tables by class).

### A16. A restore refuses a changed migration before it makes anything

- **Date:** 2026-12-15
- **Source:** Direct: James, design discussion of 2026-12-15
- **Change:** extends A10, A11, A12
- **Summary:** A restore checks every migration a backup records against the binary's, both that the binary has it and that its SQL hashes as recorded, before it makes anything, so that a refused backup leaves the database empty for another try; the checksum was checked only as each migration came to be applied, after the earlier ones had been, and a restore refused for it left a database that a second restore would refuse as not empty. A test now covers the changed checksum. 01 §8.2 also names what the restore did unlisted: it refuses a bundle that is not a backup, and a block of the load holds at most 32 MiB beside its 8,192 slots. An architecture review found the gaps; the restore's ordering was Claude's call. Chapter text: 01 §8.2.

Replaced text: none.

### A17. A tenant's backup carries the tenant's key chain; a restore starts every stream's epoch anew

- **Date:** 2026-12-17
- **Source:** Direct: James, design discussion of 2026-12-17
- **Change:** corrects A9, A10
- **Summary:** 01 §8.2 said a backup carries the instance's `key:` records; one taken with `--tenant` carries that tenant's own chain, read from its `config`, and the chapter now says so. It also now names a step a restore already took: it starts a new epoch for every tenant's change streams, since the rebuild leaves no deltas (03 §4.11). A second architecture review found both. Chapter text: 01 §8.2.

Replaced text: 01 §8.2 ("the instance's `key:` records").

### A18. Sealing to a key is hybrid

- **Date:** 2026-12-19
- **Source:** 0124 §1, §2, §3
- **Change:** amends §4; extends §3
- **Summary:** A backup key is a sealing key of the hybrid kind, X25519 with ML-KEM-768, and a share is sealed to it under both; a set resists a quantum computer when fewer than `k` of its keys are classical, and a new set that does not is refused unless the owner waives it. A transfer is sealed to a hybrid key in the same way as a backup's sealed sections. The reason is that a sealed copy taken today opens once X25519 falls. Keys and sets that exist stay valid, and A5's construction stays as the classical kind. Chapter text: 01 §8.2, §8.6; 07 §8.5; 08 §6.2.

Replaced text: 01 §8.2.

### A19. An export is held to the log's root, and a restore freezes what was frozen

- **Date:** 2026-12-27
- **Source:** Direct: Claude, while building the fixes of the review of chapter 01, 2026-12-27; unconfirmed
- **Change:** extends §1; extends A10
- **Summary:** (1) An export of any scope compares, for each partition, the size and root its records fold to with those the log's own tree gives, and fails where they differ, before `bundle.cbor` is written. A header damaged in the database went into a backup whose own checks passed, because they compare the bundle with itself and no checkpoint covered the record yet: the backup was lost without a word, and a restore would have made the damage the log. It fails rather than warns, so that the operator hears of it while an older backup is still at hand; the cost is that a damaged instance makes no whole backup until the partition is repaired, and `pg_dump` is what copies it meanwhile. (2) A restore freezes again every tenant whose `tenant:` record says `frozen` or `deleted`. The trigger that refuses its writes is attached by the provisioner and is in no backup, so a restored instance took writes for a tenant its log said was frozen, which for one frozen to be moved would fork its log. Chapter text: 01 §8.2.

Replaced text: none.

### A20. An export can hold client signatures it carries no keys for

- **Date:** 2026-12-27
- **Source:** Direct: James, on the review of chapter 01, 2026-12-27
- **Change:** corrects A15
- **Summary:** 01 §8.1 gave as the reason no bundle carries actors' `scatter:v0/key` records apart from the `actors` partition that no record is client-signed yet. Entity writes can be (0024 A31; 01 §2.4), so an export, which leaves that partition out, can hold a signature that cannot be checked from the export alone, and the chapter now says so. A backup holds the partition whole. That an export is to carry its signers' keys is unchanged, and still not built. Chapter text: 01 §8.1.

Replaced text: 01 §8.1 ("since no record is client-signed yet").

### A21. A bundle holds a partition's checkpoints in one file

- **Date:** 2026-12-27
- **Source:** Direct: James, design discussion of 2026-12-27
- **Change:** extends §1
- **Summary:** A bundle keeps each partition's checkpoints in one file, `checkpoints.seg`, and its segment manifests in another, `manifests.seg`, where it had a file for each, and `bundle.cbor` says format 2. Since the server signs by itself (0006 A74), a partition written without pause gains 525,600 checkpoints a year. For one such year, a bundle of 525,612 files took 2.1 GB on a disk with 4 KiB blocks for 162 MB of content; it is now 13 files and 166 MB. Two other ways were set aside. Leaving older checkpoints out would save about 100 MB a year and lose the signed history from a restored backup, against 0006 A55, which keeps every one. Signing less often would leave new records unsigned for longer to suit a file layout. The format number is raised although the change could have passed as an addition: a release that knows only format 1 would have opened the bundle, found no checkpoints, and reported nothing wrong. Bundles of format 1 are still read, so every backup made before stays good. Chapter text: 01 §8.1.

Replaced text: none.

### A22. A bundle says how often each partition was signed

- **Date:** 2026-12-27
- **Source:** Direct: Claude, while building A21, 2026-12-27; unconfirmed
- **Change:** extends §1, §4
- **Summary:** `bundle.cbor` states how many checkpoints and how many segment manifests each partition has, beside the size and root of A13, and opening a bundle holds the files to them, for `verify` and a restore alike. One lost file now loses a partition's whole signed history, and what is left verifies as a log that was never signed; nothing noticed a lost checkpoint before either, but then one file lost one. A number and not a digest, since each note is signed and the notes are in order, so only an absence can go unseen. Format 2 requires the numbers, and format 1 has none. Chapter text: 01 §8.1, §8.2.

Replaced text: none.

### A23. The MediaWiki XML export names an author as the page's history does

- **Date:** 2026-12-30
- **Source:** Direct: James, 2026-12-30, on the export's names of imported authors
- **Change:** amends §6
- **Summary:** The MediaWiki XML export writes the name of an imported author, and the IP address of an upstream edit made with no account, as the page's history shows them, unless a restriction in effect hides them. §6 said that no export carries a surrogate's raw value, and 07 §1.4 gave the reason for RDF, dumps, the update stream and federation without naming this format, while the export has written the names since it was built. James, asked whether that was a leak: "As far as I can tell this is the correct behavior. The exception being if there's an applicable restriction in effect." The history is public and already gives the same names, so the export tells nobody more, and a wiki that leaves for MediaWiki needs them for its attribution (0130 §1). A restriction holds for the export as for the history, and for whoever asks: a hidden user or a hidden name gives a contributor marked deleted, and an erased one the surrogate's key. The other formats go on naming a surrogate by its IRI alone. Nothing in the code changes. Chapter text: 07 §1.4.

Replaced text: 07 §1.4, "No export carries a surrogate's raw value"; Consequences, that a raw value never leaves the instance in an export.

### A24. A backup is on the disk when it says it is whole, and is not restored short of records unasked

- **Date:** 2026-12-31
- **Source:** Direct: Claude, while building the checks for lost records and incomplete backups, 2026-12-31; unconfirmed
- **Change:** extends §1, §4
- **Summary:** An export forces everything it wrote to disk before it says that it is done, fails where the log has lost records, and a restore refuses a backup that lacks them unless given `--accept-lost`. (1) Each part of a backup had forced out its own files or had not: `keys.seg`, `carried/manifest.cbor`, every `partition.cbor` and the directory that names them never were, though `sealed` said that the backup was whole. One last step now goes over the whole directory, for either scope, and `sealed` is written after it. An export and one tenant's backup had no such word, and one stopped near its end passed `verify`: `bundle.cbor` now says `finished`, false until that step, in every scope. (2) An export of a log with lost records (0006 A82) is written to its end, since it may be the last copy anyone makes, and then names what is lost and exits non-zero. Stopping at the first one was not chosen: it would leave the operator of a damaged log with no backup. For the same reason a log whose `farm` record is lost is backed up under the farm the views still name. One tenant whose `config` partition is gone has no bundle of its own, since the bundle's key chain was in it; a backup of the whole instance holds the rest. (3) The restore's refusal comes before the database is touched, and costs one more pass over the bundle's `full` partitions. With `--accept-lost` it loads the lost records' leaves, as it did before, and says what is missing. (4) `sealed/manifest.cbor` states each sealed file's length and SHA-256, as `carried/manifest.cbor` has since A13, so that a damaged one is found without the shares. `sealed/key.cbor` states a digest of itself, in the file and not beside it, so that a reseal replaces both as one. Both formats stay 1: an older release passes over the new keys and restores the backup, and a backup without them is taken by both `verify` and the restore. `verify` says where a digest is wanting, as after a reseal by an older release. (5) `verify` and the restore ask the same code whether a backup is complete. A backup from before registry rows were written (A2) therefore fails `verify`, since no restore takes it, and one tenant's backup passes, with a line saying that no restore takes that either. (6) `bundle.cbor` states the SHA-256 of both manifests and of `blobs.txt`, and whether the files' bytes were put in. Nothing in a carried section says which backup it is of, so another backup's was restored without a word. Where the list or `blobs/` is missing, `verify` fails, unless `--blob-dir` names another store for the bytes; a restore notes it and goes on, since the log is whole and the bytes may be elsewhere, and `restore-blobs` refuses. The format of `bundle.cbor` stays 2, since a release that does not know the keys passes over them. (7) A backup without the instance's own `config` is refused before the database is touched, and fails `verify`. (8) A carried file with no digest, from before A13, is held to the end mark every binary `COPY` has. Chapter text: 01 §8.2, §8.3; 08 §6.7; 12 §9.

Replaced text: none.

### A25. The numbers others remember go on from the restore's time, and a stream that was on is filled

- **Date:** 2027-01-01
- **Source:** Direct: Claude, while building what a restore leaves wrong in the numbers that others remember, 2027-01-01; unconfirmed
- **Change:** amends §1, §4
- **Summary:** A restore has every update stream that was on filled again, and sets every number that is kept outside the database to the clock. (1) **The fill is queued.** A4 and A17 began a new epoch, but nothing asked for the fill that ends it, so a restored wiki had no update stream until its setting was turned off and on. The restore now does what the end of a load does (0032 A18), and migration `0108_streams_restored` does it for an instance restored before. (2) **Each number is the time in microseconds, or one past the backup's where the clock is behind**, as the L0 epoch's is: the streams' (0032 A29), the cache epoch (0119 A18) and the visibility epochs, which were set to the clock even where that took one back. Adding one to what the backup holds was not enough, since the instance it was taken of adds one too. (3) **So are the IDs of purges and of notifications.** `purge` is left out of a backup, so its IDs began at 1 again, and a script that polls `GET /purges` from the last ID it saw was told of no hiding or erasure until they had passed it. The sequences start at the clock before the log is replayed, so that the script also gets what the replay queues. The sequences of `delivery` and `projection_work` start there too, by the same statement, though nothing outside keeps one. (4) **Left as they are:** `export_epoch`, which only the log's finish records remember, and the log's own numbers, which a restore to a point gives again to other records; 01 §8.2 says so. (5) **Nothing is built for a copy that Postgres makes**, which runs no restore; 08 §6.7 says what holds there. Chapter text: 01 §8.2; 02 §6.2; 03 §4.11, §9.6; 08 §6.7.

Replaced text: 01 §8.2; 03 §4.11.
