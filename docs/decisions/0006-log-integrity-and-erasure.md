# 0006. Log integrity and erasure

- **Status:** Proposed
- **Date:** 2026-09-25
- **Updated:** 2027-01-02 (A86)
- **Author:** James Hare / Claude Opus

## Context

[0005](0005-crate-organization.md) leaves four things for this ADR to specify:

- the canonical encoding that hashes and signatures are computed over (0005 §3, rule 4);
- the integrity policy each log partition carries (0005 §4.2);
- the integrity fields of a record (0005 §4.3);
- how integrity interacts with compaction.

The design has to meet five requirements, which pull against each other:

1. **Tamper evidence.** Anyone holding an export and the instance's public key can check, on another machine, that the local graph's history has not been altered or reordered. This is also the exit test for Scatterbase's first kernel milestone.
2. **Compaction.** Mirror partitions keep only the latest record per entity, and an upstream tombstone erases mirrored data ([0002](0002-source-graphs-and-mass-ingest.md) §2, §5).
3. **Erasure from the local graph.** A legal takedown can require data to leave the log itself. [0000](0000-init.md), [0001](0001-revision-metadata-rdf.md) §4 and [0002](0002-source-graphs-and-mass-ingest.md) all leave this open.
4. **Bulk ingest throughput.** Loads of hundreds of millions of records write segments in parallel ([0002](0002-source-graphs-and-mass-ingest.md) §8.6). Integrity cannot add a sequential step for each record.
5. **Reuse.** Scatterbase's signed claim partition has to fit the same record format without Triplespace implementing Scatterbase's claim rules.

Three terms are used precisely below:

| Term | Meaning | Where it is defined |
|---|---|---|
| **Hide** | Content stays in the log but is not exported and is shown only to administrators | [0001](0001-revision-metadata-rdf.md) §4 |
| **Strike** | A new record retracts earlier assertions; history keeps both | [0002](0002-source-graphs-and-mass-ingest.md) §8.2 (`remove`, `override`) |
| **Erase** | The content is destroyed; a verifiable trace that it existed remains | This ADR (§7) |

## Decision

### 1. Scope: the log, not the claim

*Current text: [01](../architecture/01-log-and-records.md) §1.1.*

### 2. Encoding and hashing

*Current text: [01](../architecture/01-log-and-records.md) §1.2, §3.1, §3.2, §3.3.*

### 3. A record is a header and a body

*Current text: [01](../architecture/01-log-and-records.md) §1.2, §2.1, §2.2, §2.3, §2.4.*

### 4. Integrity policies

*Current text: [01](../architecture/01-log-and-records.md) §1.2, §6.*

### 5. The Merkle tree and segments

*Current text: [01](../architecture/01-log-and-records.md) §4.1, §6.*

### 6. Checkpoints and keys

*Current text: [01](../architecture/01-log-and-records.md) §4.2, §4.3.*

### 7. Erasure

*Current text: [01](../architecture/01-log-and-records.md) §5.1, §5.2, §5.3, §5.4, §5.5, §6.*

### 8. Edit conflicts per entity

*Current text: [01](../architecture/01-log-and-records.md) §7.*

### 9. Verification and export

*Current text: [01](../architecture/01-log-and-records.md) §8.*

#### 9.1 What a bundle holds

*Current text: [01](../architecture/01-log-and-records.md) §8.1.*

#### 9.2 Scopes

*Current text: [01](../architecture/01-log-and-records.md) §8.2.*

#### 9.3 `verify`

*Current text: [01](../architecture/01-log-and-records.md) §8.3.*

#### 9.4 Inclusion proofs

*Current text: [01](../architecture/01-log-and-records.md) §8.4.*

#### 9.5 The authority extract

*Current text: [01](../architecture/01-log-and-records.md) §8.5.*

### 10. Crates

*Current text: [22](../architecture/22-crates-and-stack.md) §2.1.*

## Consequences

- **The local graph's history can be verified offline** from an export and a public key. Scatterbase's first milestone gets the same check without implementing claim rules.
- **Erasure no longer conflicts with the append-only log.** It leaves an auditable gap instead of a broken chain.
- **Erasure leaves some metadata.** An entity key, a time and a payload type survive. This is the trace MediaWiki's revision deletion and suppression leave (§7), so erasure is no weaker than the practice Wikimedia projects already follow.
- **Mirrors get weaker guarantees than the local graph.** Integrity holds within each segment, but completeness against upstream cannot be proved, by design.
- ~~**Storage must allow deleting one body inside a sealed segment.** This narrows the storage engine choice still open in [0000](0000-init.md).~~ *Holds, per part; the engine is Postgres, where erasure rewrites one row (A2; 0000 Q6).*
- **Each record costs on the order of a hundred extra bytes:** the header, the salt and the commitment. For a mirror of about 100 million entities under `latest`, that is on the order of 10 GB.
- **One hash function runs through both products.** Scatterbase's claim IDs, its blobs and this log all use SHA-256. Independent verifiers need only standard tools, such as `sha256sum` or Python's `hashlib`.
- **Hashing is not the fastest available.** BLAKE3 would be faster on large payloads. Most hashing in the log is over small inputs (headers and 65-byte tree nodes), where hardware-accelerated SHA-256 is competitive, and [0002](0002-source-graphs-and-mass-ingest.md) §8.6 expects parsing, not hashing, to limit ingest.
- ~~**CBOR becomes the storage format.** The JSON wire formats stay. The mapping from Wikibase JSON to CBOR has to be specified and tested against `docs/api/snapshots`.~~ *Specified: structural, and tested by a round trip over `docs/api/snapshots` (A7).*
- **Payload types are versioned contracts.** A change to a payload schema needs a new payload type or version, because old records must still decode strictly.
- **An `erase` record has two forms under one payload type,** an exception to the rule above: the reason class and the authority are in a part of their own, or in the content of a record written before there was one. The number of parts tells the two apart, and every reader of the type reads both (A80, A81).

## Open questions

- **Q1. Witnessing.** *Settled by [0081](0081-recovery-keys-and-continuations.md) §6.*
- **Q2. Timestamp anchoring.** *Settled by [0123](0123-anchors-and-beacons.md) §1.*
- **Q3. Where checkpoints are served,.** *Settled by [0022](0022-federation.md) §1.*
- **Q4. Defaults.** *Settled by A34.*
- **Q5. Reason classes.** *Settled by [0016](0016-permissions-and-access-control.md) §6.*
- **Q6. Key compromise.** Revocation and recovery, shared with Scatterbase's identity work.
- **Q7. The Wikibase JSON to CBOR mapping.** *Settled by A7.*
- **Q8. Prior-use acknowledgments for each term.** Whether they eventually move from the attestation into a log-level check shared by both products.
- **Q9. An authority that itself holds personal data.** Nothing erases an `erase` record's `basis` (A81), so a name typed into the authority reference, where a ticket number was meant, stays in the log for good. It is shown to holders of `ts-viewerasures` alone, and every backup and transfer carries it. Whether a basis may be erased by a later `erase` record, what then says why both were made, and whether the routes should instead refuse an authority that is no reference.
- **Q10. The basis is outside what is signed.** The instance's signature (08 §8.3) and an actor's (01 §2.4) are over the content and the comment, so on an `erase` record they vouch for what was erased and not for why. While the two were in the content, the signature covered them. No `erase` record is signed today; those of an expunge and of a reclamation are to be (08 §8.6). Whether the preimage gains the parts a type adds, which a page's `text` needs as well before a page edit can be signed.
- **Q11. A loss that was accepted.** Nothing in the log says that a lost record is known to be lost (A83). After a restore with `--accept-lost`, every later backup of the instance is written and exits non-zero, `triplespace rebuild` needs the flag each time, no dump is written of a tenant whose `local` partition has lost a record, and the orphan sweep deletes no file of one whose `pages` has (A86). Whether an operator may sign a record that names the lost offsets and why, as an `erase` record does for a part, which `verify`, an export, a dump and a rebuild then accept.

## References

- [RFC 6962 — Certificate Transparency](https://www.rfc-editor.org/rfc/rfc6962), §2.1 (Merkle hash trees)
- [RFC 9162 — Certificate Transparency Version 2.0](https://www.rfc-editor.org/rfc/rfc9162), §2.1
- [RFC 8949 — CBOR](https://www.rfc-editor.org/rfc/rfc8949), §4.2 (deterministically encoded CBOR)
- [MediaWiki revision deletion](https://www.mediawiki.org/wiki/Manual:RevisionDelete)
- [C2SP tlog-checkpoint](https://c2sp.org/tlog-checkpoint), [C2SP signed-note](https://c2sp.org/signed-note), [C2SP tlog-witness](https://c2sp.org/tlog-witness)
- Scatterbase `docs/claim-envelopes.md` (claim hash and signature preimages)

## Amendment log

### A1. The upstream reason class

- **Date:** 2026-09-26
- **Source:** 0011 §5
- **Change:** extends §7
- **Summary:** `upstream` joins the reason classes: it marks an erasure that follows upstream hiding something.

### A2. The log in Postgres

- **Date:** 2026-09-26
- **Source:** 0013 §1, §3
- **Change:** extends §5; amends §7
- **Summary:** A segment becomes an offset range in Postgres. Erasure rewrites the target row in the appending transaction; erased bytes linger until `VACUUM` and in WAL archives, which the runbook bounds. Compaction is a batched delete.

Replaced text: §7 of this ADR.

### A3. Erasable parts and header IDs

- **Date:** 2026-09-26
- **Source:** 0015 §1–3
- **Change:** amends §2, §3, §7, §9; extends §6, §8
- **Summary:** The body is a fixed list of erasable **parts** (content, comment, attestation, and any a payload type adds), each stored as `[salt, bytes]` with a 16-byte salt and its own leaf `H(0x04 ‖ i ‖ salt ‖ bytes)`; the commitment in header field 6 is `H(0x02 ‖ leaf_0 ‖ … ‖ leaf_{n-1})`, and erasure (§7) replaces a part with `[null, leaf]`. Three header fields follow field 6: the global revision ID, log ID and page ID. 0018 §2 makes the partition field 64 random bits. The content hash `0x03` covers the content part alone. Erasure and verification work per part. The configuration partition is `config`. A `baserevid` on a foreign entity is checked across source partitions.

Replaced text: §2 of this ADR; §3 of this ADR; §7 of this ADR; §9 of this ADR.

### A4. Who may erase

- **Date:** 2026-09-26
- **Source:** 0016 §2, §6
- **Change:** amends §7
- **Summary:** Erasing needs `ts-erase`. The reason classes are `legal`, `privacy`, `upstream` and `operational`, extensible in `site` configuration; that a record was erased is public, its class and authority are visible to `ts-viewerasures`. This settled Q5.

Replaced text: §7 of this ADR.

### A5. Client signatures

- **Date:** 2026-09-27
- **Source:** 0015 §1, its amendment of 2026-09-27
- **Change:** extends §1, §2
- **Summary:** The attestation part may carry a `signature` by the actor's own key over `H(0x05 ‖ H(0x03 ‖ content) ‖ H(0x03 ‖ comment))`; `0x05` is a new domain tag. The §1 table had been edited in place to say so.

### A6. Tenants: partitions, origin lines and moves

- **Date:** 2026-09-27
- **Source:** 0018 §2, §10
- **Change:** amends §3, §6; extends §9
- **Summary:** Partition IDs are 64 random bits. Origin lines use the tenant's host. Each tenant's `config` carries the key chain. Moving a tenant is a key rotation naming the new instance's key and the final checkpoint, with the bundle carrying two extracts.

Replaced text: §3 of this ADR; §6 of this ADR.

### A7. The JSON → CBOR mapping

- **Date:** 2026-09-27
- **Source:** Direct: James, decisions of 2026-09-27
- **Change:** extends §2
- **Summary:** The CBOR of a change set, entity state or page operation is the JSON's structure and nothing else: every JSON string is a CBOR text string (quantity amounts and bounds, time values, coordinate decimals all stay the strings Wikibase gives them), JSON numbers are CBOR integers or floats exactly as JSON typed them, objects are maps with text keys, arrays are arrays, `true`/`false`/`null` are the CBOR simple values. No CBOR tags are used for Wikibase data. Two derivable fields are **dropped** at ingest and recomputed on output: the `hash` on snaks and references, and `numeric-id` beside `id` on entity values. `scatter-wikibase-model` implements Wikibase's own hash computation so that a recomputed reference hash equals Wikidata's for mirrored data, which is what 0003 §5 and 0004 §8 compare by. The test is a round trip: canonical JSON ([wikibase-compat.md](../api/wikibase-compat.md) §3) → CBOR → canonical JSON reproduces the bytes for every file in `docs/api/snapshots`. Because the content hash `0x03` and, since 0015 §1 as amended, a client signature are computed over these bytes, this mapping is part of the record format. This settled Q7.

### A8. Where checkpoints are served

- **Date:** 2026-09-27
- **Source:** 0022 §1
- **Change:** extends §6
- **Summary:** `{base}/.well-known/tlog/{partition}/checkpoint`, historical checkpoints and manifests beside it, and the key chain at `/.well-known/tlog/keys`. This settled Q3.

### A9. The hash guard

- **Date:** 2026-09-28
- **Source:** Direct: James, decision of 2026-09-28
- **Change:** extends §2
- **Summary:** Dropping `hash` at ingest is safe only while the recomputation matches Wikibase's own, and nothing in a dump says whether it does. The hashes are not decoration: the RDF names reference nodes by the reference hash (`ref:{hash}`, [wikibase-compat.md](../api/wikibase-compat.md) §5.1) and value nodes by an `md5` of the serialized value (`v:{hash}`) that the JSON never carries, and the Action API takes snak and reference hashes as handles (`wbsetreference`, `wbremovereferences`, `wbremovequalifiers`). A faithful implementation is therefore required for local data and for RDF whatever happens to the JSON field; what this amendment adds is a check that it *is* faithful, made on every mirrored entity rather than only on the snapshots. **At ingest, every snak and reference hash is recomputed and compared with the one upstream sent.** When they are equal, the field is dropped as above. When they differ, **upstream's hash is kept in place**: the `hash` key stays in the CBOR map of that snak or reference, so the mapping is still structural, the content hash `0x03` covers it, and no schema changes. On output a present `hash` is emitted as stored and an absent one is recomputed, so what the instance serves equals what upstream served whether or not the implementation is right. Every mismatch is counted by value type in the job's finish record (0011 §6.3), shown on the job page and in `GET /jobs/{id}` (0012 §5), and summed instance-wide as `hash_mismatches` in `siprop=triplespace` (0012 §4); a nonzero count means the emulation has drifted from Wikibase's `serialize()` or upstream has changed its algorithm, and the breakdown says which value types. The `site` setting `ingest.hash_mismatch` is `keep`, the default, or `fail`, which aborts the job at the first mismatch for an instance that would rather stop than store. A kept hash is never used to decide equality: statement fusion (0004 §8) and "identical references share a node" compare recomputed hashes, so a drift shows up as a count, never as a silently split node. Adopted entities (0035 §3) pass through the same guard, since the source wiki's hashes come from the same code.

### A10. Files

- **Date:** 2026-09-30
- **Source:** 0039 §8–10, §14
- **Change:** extends §7, §9
- **Summary:** As noted under each section before the migration:
  - §7: An upload record holds the SHA-256 of its file's bytes, which live in a blob store outside the log. Erasing its content part removes that reference, and the bytes are destroyed when no unerased record in their storage scope references them. An operator's **expunge** erases every reference to a hash in every tenant and destroys the bytes at once.
  - §9: Verification gains a blob check at two depths, `presence` and `full`, and export bundles gain `--blobs include|list|omit`. A missing object with no `erase` accounting for it is a failure, as a missing body is.

### A11. Instance attestations

- **Date:** 2026-09-30
- **Source:** 0040 §3, §8
- **Change:** extends §2, §9
- **Summary:** As noted under each section before the migration:
  - §2: Tag `0x06` prefixes the preimage of an instance attestation's signature: `H(0x06 ‖ H(0x03 ‖ content) ‖ H(0x03 ‖ comment) ‖ authority)`, signed by the instance key. Like `0x04` and `0x05` it never appears in the header tree.
  - §9: Level 2 also checks every instance attestation's signature against the key chain, with the key current when the record was appended. Bundles carry an **authority extract**: the authority records the tenant's instance attestations cite, with inclusion proofs and with the operator's attestation part withheld.

### A12. Instance origin lines

- **Date:** 2026-09-30
- **Source:** 0046 §7
- **Change:** amends §6
- **Summary:** An instance partition's origin line is `{farm host}/instance/log/{partition name}`, so that it cannot collide with a tenant's when the farm base is a tenant's base; a tenant partition's is `{tenant host}/log/{partition name}` (0018 §2).

Replaced text: the tenant-host origin line of A6, for instance partitions.

### A13. Converted to the 0050 format

- **Date:** 2026-10-01
- **Source:** 0050 §13
- **Change:** consolidates §1–9
- **Summary:** A1–A12 were folded into the Decision, the open questions were numbered, and two consequences were struck. No decision changed. Before this, A3 (in part), A7, A9, A10, A11 and A12 were blockquotes; A5 had been written into §1 in place; the other entries were recorded only in other ADRs. The file before conversion is commit `0b26a3a`.

### A14. Compacted offsets keep their leaf

- **Date:** 2026-10-02
- **Source:** Direct: James, review of 2026-10-02 (`scatter-log`'s file backend, `docs/api/payloads.md` §10)
- **Change:** amends §4 and §5
- **Summary:** Compaction leaves a record's Merkle leaf in its slot, so the tree over every offset still folds after compaction and the `segments` file format needs no separate frontier. Decided when the file backend was written; the Postgres backend already keeps leaves in `log.merkle_node`. A consequence in §4: a segment manifest is unchanged by compaction, so no manifest lists the segments it replaces.

Replaced text (§4): "When compaction replaces segments, the new segment's manifest lists the segments it replaces." §5 gains its last bullet.

### A15. Packed record storage

- **Date:** 2026-10-04
- **Source:** 0058 §6
- **Change:** extends §7
- **Summary:** In a packed partition, erasing a part also reclaims the fragments only that part used, by a candidate sweep in the erasure job, and a `legal` erasure runs a full sweep of the dedup domain, so shared storage never keeps an erased part alive once no live row holds the same bytes.

### A16. The instance key signs checkpoints and manifests; an actor may sign its record

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** amends §1
- **Summary:** "The instance key is the only signer" becomes: the instance key is the only signer of checkpoints and segment manifests; an actor may additionally sign its own record with the client `signature` of 0015 §1, which §1's table already admits. A signed checkpoint still attests only to order of appending, not to who wrote a record. 0005 §4.3 is amended the same way. (PENDING A2)

Replaced text: §1 of this ADR.

### A17. Bundles carry the key records of client-signed records

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** extends §9
- **Summary:** An export bundle also carries the `scatter:v0/key` records (the `actors` partition, or the key records of every actor whose signatures appear) for each exported partition that holds client-signed records, so that `verify` level 2 can check every client signature with nothing outside the bundle. (PENDING A3)

### A18. Current text relocated to the architecture chapters

- **Date:** 2026-10-09
- **Source:** 0050 §14
- **Change:** relocates §1–§10

### A19. Recovery keys, continuations and witnessed key chains

- **Date:** 2026-10-09
- **Source:** 0081 §1, §2, §3, §5, §6, §8
- **Change:** extends §2, §9; amends §6
- **Summary:** Domain tag `0x07` is the preimage of a recovery signature (§2). A tenant may register recovery keys, held by its community, which authorize a **continuation**: a move the old instance did not sign, cosigning the old instance's final roots in one signature per partition instead of re-signing records (§6). A tenant partition's origin line is fixed at the partition's creation or the tenant's arrival on an instance, and an alias does not change it (§6). Witnesses are for the key chain: a tenant's `integrity.witnesses` cosign its `config` checkpoints by default, and an instance may itself be a witness under `witness.enabled` (§6). `verify` reports a tenant's chain of custody at level 1 (§9).

Replaced text: §6, in 01 §4.2; §6, in 01 §4.3.

### A20. The base check is a step of the appending transaction; attestation carries cross-partition decisions

- **Date:** 2026-10-09
- **Source:** 0083 §1, §6
- **Change:** extends §3, §8
- **Summary:** The base check (§8) is a step of tier 1, the appending transaction, made against the local graph alone, with `view.graph_state` as the local graph's current state; nothing composes inside the transaction. Where the write path decides something from the state of another partition at append time (autopatrol from the actor's memberships, the operator of a transfer), the decision is written into the attestation part of the record and a projection reads it there rather than reconstructing "as of" across partitions, which a vanish could make unreconstructible (§3). 0083's table did not list this ADR; the ledger's G8 names §8 here, and the table was extended. (REVIEW G8, G13)

### A21. `lastrevid`, the per-graph base check and patching

- **Date:** 2026-10-09
- **Source:** 0084 §5
- **Change:** amends §8
- **Summary:** The base check is per source graph. A `baserevid` that decodes to the tenant's local partition is checked against the local partition's newest record for the key; one that decodes to a mirror partition asserts only that the key still has no local record, and a mirror advancing is never a conflict, because nothing a local assertion depends on changed. A stale local base is accepted with the warning `wikibase-conflict-patched` when the change set touches no statement UUID, term, alias or sitelink that a later local record touched; otherwise the write fails with `editconflict`, naming the current `lastrevid`, and HTTP 409 on REST; a base that names a state compaction has since replaced is an `editconflict`. "The check runs against the newest record for the key across the source partitions" is withdrawn, and `lastrevid` is the newest local record's ID when the key has one (0015 §2). Chapter text: 01 §7. (REVIEW G17)

Replaced text: 01 §7.

### A22. The founding attestation

- **Date:** 2026-10-09
- **Source:** Direct: James, design review of 2026-10-09
- **Change:** extends §3, §6
- **Summary:** The attestation part has a third form, carried by exactly one record per `config` partition: the record at offset 0, the `key:` record that opens the partition's key chain. It names no actor; its `signature` is by the key the record itself registers, so the record is self-certifying; and for a tenant's `config` it carries the `authority` `(instance config, 0)`. The ledger names 0015 §1 and §3, 0018 §2, 0040 §3 and 0079 §2 and §4; the chapter folds it at 01 §2.4 and §4.3, whose provenance is §3 and §6 here, and the ledger row was extended. Chapter text: 01 §1.2, §2.2, §2.3, §2.4, §4.2, §4.3. (REVIEW G22)

### A23. Server-filled values never enter a client-signed part

- **Date:** 2026-10-09
- **Source:** Direct: James, design review of 2026-10-09
- **Change:** extends §3
- **Summary:** A value the server mints into a record while appending it, such as a thread's talk-page ID and suffixed title or a sync job's `n`, is carried in the attestation map, so that the content and comment parts stay the bytes the client submitted and a client signature over them verifies. The ledger's verb is `amends`, but the chapter text under §3 (01 §2.4) said nothing this contradicts, so this entry extends; the ledger named §2, which holds the encoding, and was corrected to §3. (REVIEW G23)

### A24. No genesis record; manifests only for `hashed` partitions; a `logid` for every tenant-partition record

- **Date:** 2026-10-09
- **Source:** Direct: James, design review of 2026-10-09
- **Change:** amends §4; extends §5, §6, §9
- **Summary:** Non-`config` partitions have no genesis record: a partition's name, hash function, `k` and policies are its `graph:` record in `config`, which the export bundle carries (§9), and the partition's first record is an ordinary record at offset 0; in `config` itself that record is the founding record (A22). `log.segment_manifest` is keyed `(partition, segment)`, one per sealed segment and never re-signed, with no `replaces` and no `sealed_at` in the key. A `hashed` partition has segment manifests only and no checkpoints: the "checkpoint" a job writes at its end is the manifest of the last sealed segment plus an unsigned head offset, and records in the open segment are uncommitted until the segment is sealed; `log.checkpoint` rows exist for `logged` partitions only. Every record in `local`, `pages`, the tenant `log` and the tenant `actors` partitions takes a `logid` at append whether or not the catalogue projects it as an event (folded at 01 §2.5, under 0015 §2). The chapter section the genesis sentence stood in (01 §1.2) is shared by §2, §3 and §4 here; the policy it states is §4's. (REVIEW G24)

Replaced text: 01 §1.2.

### A25. Several processes append; the projection worker signs

- **Date:** 2026-10-09
- **Source:** Direct: James, design review of 2026-10-09
- **Change:** amends §5; extends §6
- **Summary:** An appending transaction reads the tree's right edge under the partition's append lock and persists only the complete subtrees its append closes, so two API replicas and a bulk job writing one partition never disagree about a node; the right edge is recomputed from the persisted nodes by whoever appends next. Checkpoints and segment manifests are signed by the projection worker under an advisory lock per partition, the only process that holds the instance key; an API replica or a bulk job appends and never signs, and a checkpoint covers only complete subtrees every appender has closed. "Appends in steady state keep the tree's right edge in memory" is withdrawn. The ledger named §6; the fold is at 01 §4.1 (§5 here) and §4.2 (§6), and the ledger row was extended. (REVIEW G25)

Replaced text: 01 §4.1.

### A26. A nesting-depth limit for canonical CBOR

- **Date:** 2026-11-06
- **Source:** Direct: Claude, while building the CBOR depth limit, 2026-11-06; confirmed by James, 2026-12-03
- **Change:** extends §2
- **Summary:** Arrays and maps may nest at most 128 deep. The codec recurses once per level with nothing else to bound it, and fuzzing found that a release build on a 2 MiB thread stack, tokio's default for a worker, aborts the whole process at a few thousand levels, about 3 KB of nested empty-array heads or 200 KB of nested one-pair maps; records reach the decoder from imports and the ingest API, so that was a remote denial of service. An item that opens an array or map inside 128 containers is rejected at the level that crosses the limit, by the encoder and the decoder alike, so no stored record exceeds it and the bound is part of the format rather than a site setting. 128 is serde_json's recursion limit, so JSON that reaches the codec through its parser already meets it; Wikibase's deepest structure is about ten levels. Three calls were made while building and are for James to confirm: that a bound exists at all, its value, and that it is a fixed format constant instead of a waivable setting. Folded at 01 §3.1.

### A27. Bundles have a scope: export, transfer or backup

- **Date:** 2026-11-07
- **Source:** 0103 §1
- **Change:** amends §9
- **Summary:** A bundle followed each graph's export policy by default, and a bundle that moved a tenant carried its extracts too, which left a move unable to carry the tenant's `internal` partitions. A bundle now has one of three scopes: an export, which publishes the visible form of what the export policies allow; a transfer, which hands one tenant to another operator, sealed, with every present part; and a backup, the operator's own copy of everything. Chapter text: 01 §8.

Replaced text: 01 §8.

### A28. `triplespace checkpoint` signs until the worker does; `export` and `verify` on the command line

- **Date:** 2026-11-07
- **Source:** Direct: James, design discussion of 2026-11-07
- **Change:** extends §6, §9
- **Summary:** Building `export` and `verify` showed that nothing signed checkpoints: `log.checkpoint` existed and stayed empty, so a bundle had nothing for `verify` to check its tree against. Asked, James chose a command, `triplespace checkpoint`, that signs every partition's new head and every unsigned full segment with the instance key, run by hand, by cron or before an export, until the projection worker signs on a cadence once §6's N and T are chosen (Q4). Chapter text: 01 §4.2, §8.

### A29. Origins fixed by the first checkpoint; what the commands check

- **Date:** 2026-11-07
- **Source:** Direct: Claude, while building `triplespace checkpoint`, `export` and `verify` (SCA-302), 2026-11-07; confirmed by James, 2026-11-08
- **Change:** extends §6, §9
- **Summary:** Calls made building A28. (1) Nothing recorded a partition's origin line, which must not change with an alias (01 §4.2): a partition's origin is taken from its first checkpoint or manifest and reused; the first is derived from the tenant's current host, or the farm's for an instance partition, so a tenant aliased before its first checkpoint would sign under its new host. Recording the origin at partition creation would be exact. (2) The signer takes `pg_advisory_xact_lock(hashtextextended('checkpoint:{partition}', 0))` per partition, the lock the worker is to take, and refuses a key file that is not the chain's current key, or a missing one, rather than generate a key as the other commands do. (3) A `logged` partition is signed when its head has passed its latest checkpoint; a `hashed` one gets a manifest for each full segment that has none, and no checkpoint. (4) `export --scope backup` takes every partition, or one tenant's with `--tenant`, `private` ones included, in one `REPEATABLE READ` snapshot, with the instance `config`'s `key:` records; file bytes wait for the blob store. (5) `verify` defaults to level 2, passes no actor keys (client signatures unchecked) and no part names beyond the three core parts, prints a line per partition, and exits non-zero on any problem; a body changed in the bundle already fails as the bundle is opened. Chapter text: 01 §4.2, §8.

### A30. A bundle lists what it withholds

- **Date:** 2026-11-07
- **Source:** Direct: James, design discussion of 2026-11-07
- **Change:** extends §9
- **Summary:** An export-scope bundle (0103 §1) leaves out what an anonymous reader may not read, and level 2 counted every missing part without an `erase` record as a failure. Asked, James chose that a bundle carries a withheld list, `withheld.cbor`, naming by partition and offset the parts it left out, or the whole record written as its leaf alone; `verify` accounts for what the list names and reports a `withheld` count, and anything missing that the list does not name still fails. The list says only which parts are absent, which the API's hidden flags already show. The manifest records the bundle's scope. Chapter text: 01 §8.

### A31. How the export scope decides each record

- **Date:** 2026-11-07
- **Source:** Direct: Claude, while building `export --scope export` (SCA-302), 2026-11-07; confirmed by James, 2026-11-08
- **Change:** extends §9
- **Summary:** Calls made building A30 and 0103 A1. (1) The export scope is one tenant's (`--tenant` required) and covers its `public` partitions, leaving out any whose graph a restriction hides. (2) Each record is decided from its activity row, row by row with the rules the feed query applies in SQL, written once more as `Hidden::hides_activity` in `triplespace-projections` and tested against the same cases: a row on a target a confidential restriction hides is written as its leaf alone; a suppression event is withheld whole unless the reader is in the group it names; a row whose entity or page the reader may not read by its chain (deleted, or under a moderation restriction) has every part withheld, its header kept; otherwise the content, comment or attestation part is withheld as the row's visibility bits say, and the attestation of a hidden actor. The two copies of the feed's rules can drift; one shared implementation would remove that. (3) A record with no activity row is exported as it is: configuration records and records the activity projection does not cover. (4) `view.activity.read_groups` is written by nothing yet, so read restrictions are found through the chains instead. Chapter text: 01 §8.

### A32. One statement of the row rules, for the feed and the export reader

- **Date:** 2026-11-08
- **Source:** Direct: James, review of A31 on 2026-11-08
- **Change:** extends §9
- **Summary:** A31 (2) wrote the feed's row rules a second time in Rust for the export scope, and said the two copies could drift. James chose one implementation. The SQL is it: the rules that hide a row by its target, a page's or a namespace's restriction, an entity's, its type's or its graph's, an ACL event's key, a revision-deletion event's record, and a suppression event's group (09 §6.5), are one statement over the activity row alone, which the feed appends to its `WHERE` and the export reader selects as boolean columns for each row it decides; one database test runs the pinned cases both ways and asserts they agree. Unifying them found three places the copies had drifted, now settled by the one text: a row with no target kind (an ACL or protection event) was dropped by the feed whenever anything was hidden, since its `NULL` fell through `NOT (…)`, and is kept, as the Rust copy kept it; a hidden `pages` graph switched off the entity, type, graph and ACL-key rules in the feed, and now replaces only the page and namespace rules; and a hidden entity namespace was found by the entity's type in the feed and by its ID's prefix in Rust, and the type lookup stands. A Rust rule table generating both the SQL and a row evaluator was the alternative, rejected because the rules need lookups the row does not carry, so each rule would still be two hand-written halves. Chapter text: 01 §8.2; 09 §6.5.

### A33. A partition's origin is recorded at creation

- **Date:** 2026-11-08
- **Source:** Direct: James, review of A29 on 2026-11-08
- **Change:** amends §6
- **Summary:** A29 (1) fixed a partition's origin line by its first checkpoint or manifest, derived from the tenant's host at that time, so a tenant aliased before its first checkpoint would sign under its new host, against 01 §4.2. James chose the exact fix: the origin is recorded when the partition is created, as a column of its registry row (`log.partition.origin`), derived from the same base the graph IRI is built from, by the one function the signer also uses for a row with none; every signer and bundle writer reads it from there, and only a row without one falls back to its first checkpoint, then to the current host. Two migrations backfill existing rows: the log schema's from the first checkpoint's or manifest's origin line, and the instance's from each tenant's current base in the registry, the best that can be done; a database migrated before its registry projection is current keeps the row empty and is derived at first signing. A field in the `graph:` config record was the alternative, rejected because it would have changed a hashed record's shape for something only the signer reads. Chapter text: 01 §4.2; 03 §2.1 (`log.partition`).

Replaced text: 01 §4.2.

### A34. Defaults for the segment exponent and the checkpoint cadence

- **Date:** 2026-11-13
- **Source:** Direct: James, design discussion of 2026-11-13
- **Change:** extends §5; amends §6
- **Summary:** James took the three defaults Q4 left open. **k = 16**, segments of 65,536 records: it is what every partition made so far has, a `hashed` partition's open segment is unsigned until it is sealed and a small k keeps that short, and a Wikidata-sized mirror is under two thousand segments. **T = 60 seconds** and **N = 4,096 records** for the steady-state cadence of a `logged` partition: T bounds how long a saved edit waits for a checkpoint that an inclusion proof can cite, and since every checkpoint is kept it also caps a partition at 1,440 a day; N matters only under sustained writing between jobs, which checkpoint at their end. The worker signs only a partition that has grown. Chapter text: 01 §4.1, §4.2. The signing worker itself is not built; `triplespace checkpoint` signs until it is.

Replaced text: 01 §4.2.

### A35. The log ID at append, where a client sees it, and one manifest per segment

- **Date:** 2026-11-21
- **Source:** Direct: Claude, while building A24's log ID rule for SCA-282 on James's go-ahead (2026-11-21, "Yes"); confirmed by James, 2026-11-21
- **Change:** extends §4
- **Summary:** A24 has every record of a tenant's `local`, `pages`, `log` and `actors` partitions take a log ID at append, but only the writers of log events drew one. The calls made: (1) The Postgres log store assigns it as it appends a draft without one, from the tenant's `log_id` sequence, under the append lock; a record that brings its own keeps it, and a restore, which copies records as they were written, assigns nothing. (2) A client sees a log ID only on a log event: the activity feed, `list=recentchanges` and the REST activity routes leave it out of a row with no log type, as MediaWiki gives an edit `rc_logid` 0, so that a client never reads an edit's number as a log entry's. (3) A block appends in another order than one record at a time (a new author's actor record before the block that names it), so the two number records that are not log events differently; a log event's log ID, the records' keys, revision IDs and page IDs are the same either way. (4) A24 keys `log.segment_manifest` by `(partition, segment)` without `replaces`, which the schema had not done: a migration does it, keeping the newest manifest where an earlier store kept several for one segment, since that is the one it served; a second manifest for a segment that has one is not stored, and the first stays. Chapter text: 01 §2.5; 03 §2 already shows the key.

Replaced text: none; 01 §2.5 gains a sentence.

### A36. A job's end names the heads it left, unsigned; checkpoints for `logged` partitions only

- **Date:** 2026-11-21
- **Source:** Direct: James, 2026-11-21, chose "Unsigned head" for what a job's finish record carries; the details below are Claude's, while building it for SCA-282; confirmed by James, 2026-11-21, with (6) added at his direction
- **Change:** amends §6; extends A24
- **Summary:** A24 has a `hashed` partition's job-end "checkpoint" be the manifest of its last sealed segment plus an unsigned head offset, and 01 §4.2 has a `logged` partition checkpointed at the end of every job, but 0013 A57 lets no job sign: the signing worker, and until it signs on a cadence `triplespace checkpoint`, is the only signer. James: a job records the heads it left and signs nothing. The calls made: (1) A job's finish record carries `heads`, one entry for each partition it wrote: the graph name (not the partition ID, which is 64 random bits and no JSON number), the size and the Merkle root in hex, read in the job's own unit of work, and for a `hashed` partition `sealed`, the number and root of its last sealed segment, the root its manifest signs. (2) A job's partitions are its graph's and those its code names besides: an adoption names `pages` and `actors` as well as `local`. (3) The checkpoint or manifest that covers a head is the signer's, later; a verifier links the two by size or by segment number. (4) The log store refuses a checkpoint for a partition that is not `logged`, whoever stores it, a restore included. (5) A root covers salted leaves, so two runs that write the same records name the same sizes and different roots. (6) The signing worker (REVIEW G25) signs every job's heads when the job finishes, as well as on its cadence, so that every head a job names is covered by a signed checkpoint or manifest shortly after; the signature is never in the finish record, which would have to sign a tree holding itself, and no job holds the key (0013 A57). Chapter text: 01 §4.2; 16 §2.2.

Replaced text: 01 §4.2 ("at the end of every job ([0002] §8.3);"); 16 §2.2 ("It also carries the checkpoint written at the end of the job ([01] §4.2).").

### A37. The verifier checks that a `config` partition begins with its founding record

- **Date:** 2026-11-21
- **Source:** Direct: Claude, while finishing REVIEW G22 for SCA-282 on James's go-ahead (2026-11-21, "Commit and work on the next part of SCA-282"); confirmed by James, 2026-11-21
- **Change:** extends §6
- **Summary:** 0015 A52 (REVIEW G22) has offset 0 of every `config` partition carry the founding attestation, signed by the key the record registers, and a tenant's cite the instance's founding record as its authority. The verifier flagged a founding attestation at any other offset, and the key chain checked a signed first key record against the key it registers, but nothing required offset 0 to be a founding record, and a tenant's authority was not read. The calls made: (1) Verifying a `config` partition checks that offset 0 is a `key:` record under a founding attestation; an unsigned key record, or a record of another kind, is a problem (`NotFounded`), and the key chain goes on checking that the signature is by the key the record registers. (2) The instance's founding record cites no authority; a tenant's cites partition 0 at offset 0. (3) The leaf the authority cites is in another partition, which a partition's own verification does not read; it is left to a check across partitions. Chapter text: 01 §2.4.

Replaced text: none; 01 §2.4 gains a sentence.

### A38. Erasing local revisions by offset: the route, the parts, and who re-derives

- **Date:** 2026-12-13
- **Source:** Direct: James, 2026-12-13, chose "REST routes" for how an erasure is asked for and "Local revisions" as the first slice; the details below are Claude's, while building erase records for SCA-466, 2026-12-13; confirmed by James, 2026-12-13
- **Change:** amends §7
- **Summary:** §7 defines the `erase` record, and only the account binding's erasure (0009) wrote one. The calls made: (1) An erasure is asked for with `POST /record/{partition}/{offset}/erase`, one target per request, naming `reason`, `authority`, optional `parts` and an optional public `comment`, with `ts-erase`; by key (`POST /entity/{id}/erase`, `POST /page/{id}/erase`) comes later. (2) It reaches a tenant's `local` (change sets) and `pages` (page revisions) partitions only; files, events, mirrors and other payload types come later. (3) A page record's `content` part is its operation, the create, edit or move that sets its title and model; erasing it would have replay skip the record, so the page or its title would go with it. It is refused (`ts-erase-structural`), and a page's text is erased as its `text` part; with no parts named, a page record loses `text`, `comment` and `attestation`, written out in the `erase` record. (4) The text of a page's latest revision is refused (`ts-erase-current`), as MediaWiki refuses to delete a page's current revision: the page is edited first. (5) A change set's content erased has every later state of its entity in that partition re-folded from the remaining records, the entity's graph state rewritten (or removed if no record remains), and its composition and RDF re-queued. (6) The writer re-derives the targets' views in the unit of work that appends the `erase` record, to what a rebuild derives from the erased log; the `erase` record's own projections are its `erase/erase` activity row and the inbox rows it removes, so a rebuild needs nothing more. (7) An erased activity row keeps its target, read from the header (a keyed entity's excepted), and its visibility gains bits 16, 32 and 64 for an erased content, comment and attestation alongside MediaWiki's hidden bits; the API's `erased` flag follows them. (8) The `erase/erase` row names the targets and parts, not the reason class or authority: there is no `ts-viewerasures` read yet. (9) The reason classes are the four built in; classes added in `site` configuration are not read yet. (10) Of the purge steps (03 §9.6), the generation bump, the purge queue (reason `erase`), the inbox and the RDF queue are reached; the L1, search and packed-storage steps wait on what they purge, and the erasure worker's `VACUUM` is not built. Chapter text: 01 §5.1, §5.3.

Replaced text: 01 §5.3 ("Later records": "Replay skips erased records, and projections apply the remaining ones as best they can.").

### A39. Erasing an entity or a page by subject

- **Date:** 2026-12-13
- **Source:** Direct: James, 2026-12-13, chose "Its revisions only" for what erasing a page takes and "All, or comment/attestation" for the parts an erasure by subject may name; the details below are Claude's, while building erasure by subject for SCA-466, 2026-12-13; confirmed by James, 2026-12-13
- **Change:** amends §7
- **Summary:** A38 erased one revision at a time and left by key for later. The calls made: (1) `POST /entity/{id}/erase` erases every change set of an entity in the tenant's `local` partition (for a foreign entity, the tenant's own revisions of it), and `POST /page/{id}/erase` every revision of a page in its `pages` partition; the page's talk page, and its moderation log events, are erasures of their own. A subject the caller may not read is absent, as on every route; a keyed entity, filed under its surrogate, is refused for now (`ts-erase-keyed`). (2) With no parts named, every part of every revision goes, the page's `content` included, so that the subject is gone, as a rebuild leaves it; a subset may name only `comment` and `attestation`, which leave it standing (`ts-erase-subject-parts` otherwise). A revision without one of the parts, an imported one whose source withheld its text, loses those it has. (3) An entity's change sets are found by its key and the `erase` record names the key; a page's first record carries no key (later ones carry the page ID), so a page's revisions are found by page ID, from its history and its key, each checked against its header, and the `erase` record names them by offset, with the page ID in its header field 9. (4) The `erase` record carries no key, whatever it names: an edit's base offset is checked against the newest record under the key, of any payload type (§8), so a keyed `erase` record would make the next edit of an entity whose comments were erased conflict. A key target means every record under the key before the `erase` record. (5) The `erase/erase` activity row is the entity's, by key, or the page's, by the header's page ID; by offset it stays the first target record's. (6) With everything erased, a page's rows go with it: its row (a reservation, which is moderation's, stays), its redirect, its search text, its links and categories, the refresh job's included, and its stored texts; redirects to it no longer resolve; its title may be created again, under a new page ID, since erasure frees no ID. An entity is folded to nothing, its graph state and version cursor removed, and its resolved rows follow its composition. (7) Re-deriving an entity after its change sets lose their content now also sets its version cursor (`view.entity_source`) back to the newest change set left, with that one's content hash, or removes it: A38's writer left the cursor on the erased record, which a rebuild does not, and kept the erased content's hash, which §7 has erasure remove. Each entity is re-derived once per erasure, and each `Cache-Tag` queued once. Chapter text: 01 §5.1, §5.3; payloads.md §6.

Replaced text: payloads.md §6 ("In any partition, keyed by the erased key when erasing by key, otherwise `null`"; "`{key}` for every record with that key"); 01 §5.1 ("Erasing by key, and other partitions and payload types, come later.").

### A40. A REST write answers 409 only where it carries a base

- **Date:** 2026-12-12
- **Source:** Direct: James, design discussion of 2026-12-12
- **Change:** corrects §8
- **Summary:** A REST write that carries a base answers a refused stale base with HTTP 409; no REST write takes a base yet, so none answers it. A21 said the REST API answers HTTP 409 as if REST entity writes took a base, and an architecture review found no route that could. The rule and the Action API's behaviour are unchanged. Chapter text: 01 §7.

Replaced text: 01 §7 ("and the REST API HTTP 409").

### A41. How a stale base is patched

- **Date:** 2026-12-12
- **Source:** Direct: Claude, while building the patch check of §8 in `triplespace-api-action`, 2026-12-12; unconfirmed
- **Change:** extends §8
- **Summary:** The calls made: (1) The parts a write touches are a statement by GUID (its qualifiers, references and rank with it), the label, the description and the aliases of each language, and a sitelink by site; any operation other than `add`, `remove` and `override`, and an `add` that replaces the entity whole or a `remove` of a link, touches everything. Wikibase's patcher compares values too; this compares only which parts were touched, so it refuses some edits Wikibase would merge. (2) A patched write goes ahead on the latest local record, the state the write module computed its operations against. (3) Where what a later record touched cannot be told, because no record of the key is at the base any more or a later record's content is erased or is not a change set, the write is an `editconflict`. (4) A record appended between the check and the write still fails the append's own base check, and the write is an `editconflict`; it is not retried. (5) `wikibase-conflict-patched` is given in the form Wikibase gives a status warning, a `messages` list under the module's name in `warnings`, with the English text "Your edit was patched into the latest version."; the form and text are from memory of Wikibase's `ApiErrorReporter` and are not checked against a capture. (6) The `entity` a patched write returns is the stored one, not Wikibase's base-plus-change (mediawiki-compat.md's quirk). Chapter text: 01 §7; 18 §1.5; mediawiki-compat.md.

### A42. Bulk ingest folds the tree in order on one coordinator

- **Date:** 2026-12-12
- **Source:** Direct: James, design discussion of 2026-12-12
- **Change:** corrects §5
- **Summary:** A bootstrap load hashes each record's body on worker threads and folds every leaf into the partition's frontier in order on one coordinator, which gives each block its offsets first, since a leaf hashes the header and the header carries the offset and page ID. The text said each segment's leaves and root were computed independently and the partition root folded from segment roots, the only sequential step once per segment; that was never built, and an architecture review found the difference. The fold costs a header's encoding and about two hashes per record, and 0013 A82's runs on the full Wikidata dump found the threads preparing records, not the coordinator, to be the limit, so the text was corrected rather than the code; hashing segments in parallel stays open if the fold ever limits a load. Chapter text: 01 §4.1.

Replaced text: 01 §4.1 ("Bulk ingest hashes in parallel").

### A43. A body is the three standard parts and those its type adds

- **Date:** 2026-12-12
- **Source:** Direct: James, design discussion of 2026-12-12
- **Change:** corrects §3
- **Summary:** A body has the three standard parts and then those its payload type adds, and a record may leave off a trailing part its type makes optional: a page move has no `text`. What each type's parts hold is listed in payloads.md §9; nothing declares part counts to the store, which accepts any body of 3 to 256 parts. The text said a body was a fixed list and that each type declares how many parts it has; an architecture review found neither held. A payload-type registry that declares part lists to the store and names parts per type is left until a second layout of added parts has a writer. Chapter text: 01 §2.3.

Replaced text: 01 §2.3 ("A body is a fixed list of parts. Each payload type declares how many parts it has and what each holds.").

### A44. Which records upstream redaction erases

- **Date:** 2026-12-12
- **Source:** Direct: James, design discussion of 2026-12-12
- **Change:** corrects §7
- **Summary:** Upstream redaction erases a hidden comment or user from the `scatter:v0/upstream-revision` record's comment or attestation part, and hidden content from the content part of an observed `put`; a `put`'s own comment and attestation are the sync job's, so they are never redacted, and since upstream cannot hide its current revision's content, a `put` is redacted only where a `full`-history mirror keeps an older one. The text named the comment and attestation parts without saying of which record, which read as the `put`'s; and it said `erase` was available in a mirror partition, which the erase route does not reach yet (A38). An architecture review found neither redaction nor mirror erasure built; the design is unchanged, and the code now says what is not built. Chapter text: 01 §5.4.

Replaced text: 01 §5.4 ("`erase` is also available in a mirror partition"; "a hidden comment erases the comment part, a hidden user erases the attestation part").

### A45. The base check races nothing, and an override needs its statement

- **Date:** 2026-12-13
- **Source:** Direct: James, design discussion of 2026-12-13
- **Change:** extends §8
- **Summary:** Every part of the base check is made in the appending transaction, after nothing else can append to the partition: a local base, a base in a mirror's range (no local record), and an `override`, which needs the statement it names still held by a graph of its entity. An architecture review found that a mirror base was checked against state read before the transaction, that nothing checked an override's statement, and that two writes with the same local base both passed when neither saw the other's uncommitted record, so 01 §7's claim that the append's own check catches a write that loses the race did not hold. Chapter text: 01 §7.

Replaced text: 01 §7 ("and so is one that loses the race to a record appended after the check, which the append's own base check catches").

### A46. How the base check is held and refused

- **Date:** 2026-12-13
- **Source:** Direct: Claude, while building the base checks of A45, 2026-12-13; unconfirmed
- **Change:** extends §8
- **Summary:** The check takes the partition's row lock, the lock an append takes, before it reads the key's newest record, and only when the write carries a base; a write without one takes it at its append as before. A graph holds an `override`'s statement when the current record of a mirror or source graph of its entity carries it, or a statement projected onto the entity has its ID; the check reads those records, not a revision number. An `override` of a statement none holds is refused as an invalid change set (`modification-failed` in the Action API). Chapter text: 01 §7.

### A47. Canonical CBOR has no tags

- **Date:** 2026-12-13
- **Source:** Direct: James, design discussion of 2026-12-13
- **Change:** corrects §2
- **Summary:** Canonical CBOR allows no tags, no `undefined` and no simple values but `false`, `true` and `null`, and it writes floats in the shortest width that round-trips, with NaN as `f97e00`, as payloads.md §1 and the codec already had it. The chapter said that a payload type's schema could list tags it allowed, which no schema did, and it left out the float and simple-value rules. A packed body's fragment reference relies on there being no tags. An architecture review found it. Chapter text: 01 §3.1.

Replaced text: 01 §3.1 ("only the CBOR tags listed in the payload type's schema").

### A48. The hash guard's fail mode, total and adoption

- **Date:** 2026-12-13
- **Source:** Direct: James, design discussion of 2026-12-13
- **Change:** extends §2
- **Summary:** `ingest.hash_mismatch = fail` fails a job at its first hash mismatch. A registry provider's sync, being the instance's job, follows the instance's value, and an entity source's sync and an adoption follow their tenant's. Mismatches summed over every finished job are served in `siprop=triplespace` and `GET /version`, and an adoption runs the guard as a sync does. §2 named all three, but nothing read the setting, no total reached either surface, and an adoption stored every upstream hash unchecked and counted nothing. An adoption's records written before this keep the hashes they carry. An architecture review found the first two, and the third was found while looking into them. Chapter text: 01 §3.2; 18 §3; settings.toml.

### A49. How the guard's fail mode and total are built

- **Date:** 2026-12-13
- **Source:** Direct: Claude, while building 0006 A48, 2026-12-13; unconfirmed
- **Change:** extends §2
- **Summary:** Whoever starts a job passes the policy in with its job line, outside the line itself (`JobHeader::fail_on_hash_mismatch`), so that `scatter-ingest` reads no setting. In fail mode the unit of work holding the mismatch is rolled back and the job's fail record is written in a unit of its own; earlier units stay, as a sync is not atomic. A follower reads the setting with each batch. The total is served as `hash_mismatches`, a number, beside `hash_mismatches_by_type`, an object by value type, over finished jobs only, so a follower's open job counts once its day closes. An adoption counts a revision's mismatches when it writes it, not when a resume finds it present. A resumed adoption that wrote revisions before A48 finds them stored with hashes the guard now drops, so it reports them as present with other content (`ts-adopt-conflict`); such an adoption is run again from the start. Chapter text: 01 §3.2.

### A50. A `logged` partition is never compacted, and a partition is hashed only as registered

- **Date:** 2026-12-15
- **Source:** Direct: James, design discussion of 2026-12-15
- **Change:** extends §2, §4
- **Summary:** The policies a partition is created with are enforced, not only described. A graph registry row or a partition registered `logged` with history `latest` is refused, and compaction by key (`compact_keys`, which the write path's range compaction calls) refuses a `logged` partition, so "never compacted" holds whatever a registry says; the `LogStore` trait's `compact`, which deletes the offsets it is given, checks no policy. A partition is registered only under `sha-256`, the one hash function this release computes, and a partition whose registry row names another is refused at every read and append in the Postgres store, rather than hashed with the wrong function. James agreed both on Claude's recommendation after an architecture review found neither enforced. Chapter text: 01 §1.2.

Replaced text: none.

### A51. A tenant's base serves the tenant's own key chain; cosignatures are not built

- **Date:** 2026-12-15
- **Source:** Direct: James, design discussion of 2026-12-15
- **Change:** corrects §6
- **Summary:** `/.well-known/tlog/keys` at a tenant's base serves the `key:` records of that tenant's own `config` partition, as 01 §4.3 and 0018 §2 give each tenant a copy of the chain; a tenant's bundles, records exports and dumps carry the same chain, and only a bundle of the whole instance carries the instance's, from partition 0. The code served the instance's chain at every base, which named the same key only because nothing yet rotates it. When rotation is built, each rotation of the instance key is to be appended to every tenant's `config` partition as well, or a tenant's chain would stop at the old key. Witness cosignature lines are not built: the text said a checkpoint was served "with any witness cosignatures", which read as built. James agreed on Claude's recommendation after an architecture review. Chapter text: 01 §4.2.

Replaced text: 01 §4.2 ("with any witness cosignatures as additional signature lines (§4.3)").

### A52. The attestation as built: client signatures, evidence, autopatrol and transfers are not

- **Date:** 2026-12-15
- **Source:** Direct: James, design discussion of 2026-12-15
- **Change:** corrects §3
- **Summary:** The write path's attestation map holds the actor, the job, the change tags, the `hidden` marker and minted values; the instance and founding attestations are written and verified. Not built yet: `evidence` (with federation), client signatures (no API takes one, nothing writes `scatter:v0/key` records, `ts-bad-signature` is never raised), autopatrol (patrolling is not built at all), a transfer's operator (transfers are not built), and `ts-prerogative`, which no path raises because no API accepts a submitted attestation. 01 §2.4 described all of them in the present tense; an architecture review found none built. The design, and 0083 §6's rule that such decisions go in the attestation map, are unchanged. `triplespace verify`, which loads no actor keys, now counts and reports the client signatures it left unchecked rather than skipping them silently. James agreed on Claude's recommendation. Chapter text: 01 §2.4, §8.3; 07 §4.4; 09 §6.4.

Replaced text: none; each chapter gains a paragraph or sentence saying what is not built.

### A53. A site adds reason classes; a key target only by subject; the worker's `VACUUM` is not built

- **Date:** 2026-12-15
- **Source:** Direct: James, design discussion of 2026-12-15
- **Change:** extends §7; corrects §7
- **Summary:** The `site` setting `erasure.reasons`, a list empty by default, adds reason classes to `legal`, `privacy`, `upstream` and `operational`; both erasure paths accept the union and refuse anything else with `ts-erase-reason`. Classes were a fixed list though the text said a site could extend them. An `erase` record names a key only when it erases an entity by subject, which finds the key's records through the `(key, "offset")` index; the route that erases by offset now refuses a key target, which it had accepted and erased nothing for. The erasure worker's `VACUUM` after an `erase` is not built; autovacuum reclaims the old tuples meanwhile, and the text had said the worker ran it. James agreed on Claude's recommendation after an architecture review; the setting's name is Claude's. Chapter text: 01 §5.1, §5.2; 23 (generated).

Replaced text: 01 §5.2 ("The erasure worker runs `VACUUM` on the affected child table after an `erase`").

### A54. Instance key rotation is built; a chain opens only with a signed founding record

- **Date:** 2026-12-15
- **Source:** Direct: James, design discussion of 2026-12-15
- **Change:** extends §6
- **Summary:** `triplespace key rotate` rotates the instance key: it writes the new key to a file, then in one transaction appends the `key:` record naming it to the instance `config`, under the instance attestation with the instance's founding record as authority and signed by the current key, and a binding copy to every tenant's `config` citing that record; it refuses unless the key file holds the chain's current key. `triplespace checkpoint` signs only with the current key, and earlier checkpoints still verify under the keys that signed them. A key chain opens only with a founding record signed by the key it registers: an unsigned first record, one naming an actor, or one signed by another key is refused, where before an unsigned one was accepted. `verify` checks a rotation's instance signature against the key current just before the rotation, not the one it introduces. Rotation was verifiable but nothing wrote one; an architecture review found both gaps, and James agreed on Claude's recommendation. Claude chose the command's name, the instance founding record as the authority of the instance's own rotation record, and one transaction for the record and its copies. A tenant's rotation to another instance's key, as a move makes, comes with moves, which are not built. Chapter text: 01 §4.3; 08 §2.4.

Replaced text: none.

### A55. A checkpoint store keeps the first of each size; the signing worker is marked unbuilt

- **Date:** 2026-12-15
- **Source:** Direct: James, design discussion of 2026-12-15
- **Change:** corrects §6
- **Summary:** A checkpoint store keeps the first checkpoint of each tree size and the first manifest of each segment: the same root again is a no-op, and another root is refused (`CheckpointStoreError::Conflict`), in the Postgres, file and memory stores alike. The Postgres store replaced a checkpoint of the same size, whatever its root, so a second signed head, which only a fork could produce, would have overwritten the first and the evidence of the fork with it; the store's contract said the same, and nothing relied on it, since `triplespace checkpoint` signs only partitions that have grown and a restore writes into an empty database. 01 §4.2 also said the projection worker "signs every job's heads", in the present; it now says the worker, its cadence, its signing at a job's end and the N and T settings are not built. An architecture review found both, and James agreed on Claude's recommendation. Chapter text: 01 §4.2.

Replaced text: 01 §4.2 ("It signs every job's heads when the job finishes"; "Until that worker signs on a cadence").

### A56. Every partition is created with k = 16; nothing chooses another

- **Date:** 2026-12-15
- **Source:** Direct: James, design discussion of 2026-12-15
- **Change:** extends A34
- **Summary:** Every partition is created with the default segment exponent, 16, now one constant, `scatter_log::tree::DEFAULT_SEGMENT_K`, where the command line and the entity-source writer each had their own; nothing chooses another k, and 01 §4.1 says so. Choosing one is left until something needs it. An architecture review found the two constants. Chapter text: 01 §4.1.

Replaced text: none.

### A57. The in-memory backend is named; an origin set by a move or continuation is not built

- **Date:** 2026-12-15
- **Source:** Direct: James, design discussion of 2026-12-15
- **Change:** extends §2, §6
- **Summary:** 01 §1.2 now names the third `LogStore` backend, the in-memory one that backs the tests and the conformance suite and is never an instance's store, beside the file and Postgres backends. 01 §4.2 says that an origin fixed when a tenant arrives by a move or a continuation is not built, since neither is. An architecture review found both. Chapter text: 01 §1.2, §4.2.

Replaced text: none.

### A58. The erase routes' refusal codes are listed

- **Date:** 2026-12-15
- **Source:** Direct: James, design discussion of 2026-12-15
- **Change:** extends §7
- **Summary:** 01 §5.1 now lists every code the erase routes refuse with, and its HTTP status, where it named four of them: `ts-erase-partition`, `ts-no-record`, `ts-erase-not-revision`, `ts-erase-part`, `ts-erase-no-revisions`, `ts-erase-keyed` and `ts-erase-subject-parts` beside `ts-erase-structural`, `ts-erase-current` and `ts-erase-reason`. A test now asserts the numeric erased bits of an activity row (01 §5.3), which only the Action API's `erased` flag was asserted through. An architecture review found both. Chapter text: 01 §5.1.

Replaced text: none.

### A59. A REST thread write takes a base; a compacted base cannot arise in `local`

- **Date:** 2026-12-15
- **Source:** Direct: James, design discussion of 2026-12-15
- **Change:** corrects §8
- **Summary:** 01 §7 said that no REST write takes a base yet; a REST thread write does, and a stale one answers 409 `editconflict` without a patch, so the sentence now says it of entity writes only. It also says that a compaction replacing a write's base, one of the two cases where what a later record touched cannot be told, cannot happen in the `local` partition while its history is `full`, which compaction leaves alone; the other case, a later record whose content is erased, now has a test. An architecture review found both. Chapter text: 01 §7.

Replaced text: 01 §7 ("no REST write takes a base yet").

### A60. Integer or float is the schema's; packed bodies are not built; failed jobs' mismatches count

- **Date:** 2026-12-15
- **Source:** Direct: James, design discussion of 2026-12-15
- **Change:** corrects §2
- **Summary:** 01 §3.1 listed "no floats where an integer will do" among the encoding rules; the codec encodes a float it is given as a float, `1.0` as `f93c00`, and whether a number is an integer is the payload schema's, so the chapter now says so. It also says that the packed body's fragment-reference tag is design, since packed partitions are not built. 01 §3.2 said the instance-wide `hash_mismatches` sums every finished job; it sums every job that recorded counts, a failed one's included, which is right, since the records a failed job wrote stand, and the chapter now says that. An architecture review found all three. Chapter text: 01 §3.1, §3.2.

Replaced text: 01 §3.1 (the rule "no floats where an integer will do"); 01 §3.2 ("summed over every finished job").

### A61. Redaction, freeing file bytes, expunge and the authority extract are not built; a missing subject answers as on every route; every read checks the partition's hash

- **Date:** 2026-12-17
- **Source:** Direct: James, design discussion of 2026-12-17
- **Change:** corrects §4, §6, §7, §9
- **Summary:** 01 §5.4, §5.5 and §8.5 now say that upstream redaction, the freeing of an erased upload's bytes, the operator's expunge and the authority extract are not built, and §5.2's bullet on packed partitions that it is design; each read as built, though a comment in the code said otherwise. Erasing by subject answers as every route does for a subject that is not here or that the caller may not read (09 §5.3), `entity-not-found` or `ts-no-page`, and `ts-erase-no-revisions` only for a subject that is here with no revisions in the tenant's partitions; A58's list had given the second for all of them, and the tests now hold every code but `ts-erase-no-revisions`. "Refused at every read" (01 §1.2) now holds: the reads by key and by several offsets, and the read of founding leaves, check the partition's hash function in the statement that reads, at no further round trip; measured on a local Postgres 18, the check as a statement of its own cost about 14 µs a call and as a join about 4 µs. 01 §4.2 now says that the Postgres checkpoint store is the one that refuses a checkpoint for a `hashed` partition: the in-memory and file stores are not told a partition's policy. A second architecture review found all of it; James chose the code over narrowing the text, and the routes' ordinary answers over reordering them. Chapter text: 01 §4.2, §5.1, §5.2, §5.4, §5.5, §8.5.

Replaced text: 01 §5.1 ("`ts-erase-no-revisions` (404) for an entity or page that is not here").

### A62. Every read of the log, in every crate, checks the partition's hash

- **Date:** 2026-12-18
- **Source:** Direct: Claude, while fixing the hash-check finding of the 2026-12-17 code review, 2026-12-17; confirmed by James, 2026-12-18
- **Change:** extends A61
- **Summary:** Every read through `scatter-log-postgres` now checks the partition's hash function in the statement that reads, `offset_of_revid` and `older_claims` included, as A61 did for the reads by key, by several offsets and of founding leaves. The statements that named `log` from other crates, 50 table references in 21 files of five crates in `xtask/sql-remaining.toml`, have moved into the log store, so "refused at every read" (01 §1.2) holds without exception and the list holds no `log` entry. James chose to move them now rather than as each was next touched. The log store gains two modules. `registry` reads `log.partition`: every partition, one by ID, one by tenant and name, a tenant's own, those a tenant reads, and whether the table exists; these read no record and hash nothing. `reads` holds the narrow reads of `log.record` the other crates made (the highest revision ID of keys, the newest header of a key, the keys in an offset range or before an offset, the page ID a key carries, a leaf, the records under a key prefix, the highest numbered key), each rooted on the partition's registry row so that a partition naming another function is refused whether or not a record is found. Where another crate's statement sets its own `view` rows against the registry or the records (the activity feed's graph rule, Nuke, job revert, the bundle's withholding), it takes the SQL from the log store, `registry::join`, `registry::named` and `reads::slice`, as 0118 §4 lets a schema's owner export predicates; the bundle's statement checks each row's function with `reads::check_hash`. `triplespace-db` re-exports `registry` for `triplespace-accounts`, which does not depend on the log store. Statements that joined `log.partition` only to compare offsets with `ops` (composition and addressing behind, stalled compositions, the restore's visibility epochs) now read the registry and compare in Rust. Chapter text: 01 §1.2.

### A63. A thread is erased by its page ID and keeps its shell; a thread record is erased by offset

- **Date:** 2026-12-18
- **Source:** Direct: James, design discussion of 2026-12-17
- **Change:** extends §7
- **Summary:** `POST /page/{id}/erase` on a thread erases, with no parts named, the `text`, `comment` and `attestation` of every record of the thread and leaves every record's `content`, so the thread keeps its shell: its subject line, the tree of its posts and its place on its talk pages. An attestation that holds what the server minted for the thread stays (0019 A43), so the record that opened it keeps its author. `parts` may name any of the three; one `erase` record names the records by offset and the thread in its header. Naming `content` too is to take the thread whole, subject line included, as a page is taken: James decided that it does, and it is not built, since the talk pages the thread is on would have to be derived again without it; until then it is refused with `ts-erase-subject-parts`. `POST /record/{partition}/{offset}/erase` takes a thread record as it takes a page record, with the same refusal of `content` and no refusal of a current revision. Before this both routes refused every thread record, `ts-erase-not-revision` by offset and `ts-erase-no-revisions` by subject, so a post could be hidden and never erased; `ts-erase-no-revisions` is now what a talk page answers. 01 §5.1; 14 §1.5; 16 §6.1.

Replaced text: none.

### A64. A thread erased with its content is gone; its talk pages are set back

- **Date:** 2026-12-18
- **Source:** Direct: Claude, while building the erasure of a thread whole, 2026-12-18; confirmed by James, 2026-12-18
- **Change:** extends §7
- **Summary:** `POST /page/{id}/erase` on a thread takes the thread whole where `parts` names `content` with `text`, `comment` and `attestation`: every record loses every part it holds, the attestations that hold what the server minted included, and the thread's rows go, so it is not read, listed or posted to, and its page ID is not used again. James decided that naming `content` does this (A63), and A63 left it unbuilt and refused. The calls made while building it: (1) `content` goes only with all three other parts, and with fewer is still refused with `ts-erase-subject-parts`, since the thread would be gone from every view while the log kept what its posts said; by offset a thread record's `content` stays refused (`ts-erase-structural`). (2) Each talk page the thread was ever on is set back to the newest record of the threads still counted there, and a talk page that no other thread's record names loses its rows, as a rebuild would not mint it; the next thread on that subject mints a talk page under a new ID. A board keeps its page. 0019 A44 adds the table this reads. (3) The talk pages' generations are bumped and their `page:` tags queued with the erasure's. (4) What else names the thread stays as it does for a page erased whole: its activity rows, with their erased bits, its ACLs and its watchers. 01 §5.1, §5.3; 14 §1.5; 03 §4.8.

Replaced text: 01 §5.1; 14 §1.5.

### A65. Anchors and beacons

- **Date:** 2026-12-18
- **Source:** 0123 §1, §4, §6
- **Change:** extends §3, §6, §9
- **Summary:** A checkpoint or segment manifest may be anchored: its signed note's digest is given to services outside the instance whose evidence shows when it existed, stored and served beside the note and no part of it (01 §4.2, §4.4). The attestation map gains `beacon`, a value the server fills on the first record appended to a partition after a newer beacon is stored (01 §2.4, §4.5). A bundle carries each checkpoint's and manifest's anchor proofs, and `verify` replays them at level 1, confirming blocks and beacons against Bitcoin headers only where given a source (01 §8.1, §8.3). Q2 is settled by 0123 §1.

Replaced text: none.

### A66. An operator's takedown of a mirrored entity, and the hold on its key

- **Date:** 2026-12-18
- **Source:** Direct: James, design discussion of 2026-12-18
- **Change:** extends §7
- **Summary:** An operator may erase a mirrored entity in its provider's mirror partition, and the key is then held. Three things were decided. (1) The takedown is built first and by itself: upstream revision records (0015 §4) come next, and following upstream's hidings with reason `upstream` after them, since that redaction erases parts of records that do not exist yet. (2) A takedown holds the key: syncs and loads skip it until an operator releases it, so that what was erased does not return with upstream's next change. Erasing alone, and holding only for the `legal` and `privacy` classes, were the alternatives. (3) A mirror partition is the instance's and every tenant reads it, so only a holder of `ts-erase` on the primary tenant may erase in it or release a key, acting with the instance's authority as 13 §2.9 says of mirrored pages and 12 §5.4 of files; a holder on any other tenant may not. Chapter text: 01 §5.4.

Replaced text: 01 §5.4.

### A67. How the takedown of a mirrored entity and its hold are built

- **Date:** 2026-12-18
- **Source:** Direct: Claude, while building the takedown of a mirrored entity, 2026-12-18; unconfirmed
- **Change:** extends §7
- **Summary:** The calls made while building A66. (1) The routes are `POST /entity/{id}/mirror/erase` and `POST /entity/{id}/mirror/release`, by subject only; the route that erases by offset still refuses a mirror partition. (2) A takedown takes every part of every record under the key and refuses `parts` (`ts-erase-subject-parts`); one `erase` record names the key. (3) The hold is a `hold` operation in the mirror partition (0002 A53), and `release` on the same operation lifts it, so the held keys are derived from the log (`view.mirror_hold`, 0013 A124) and no new payload type is added to a partition that exists. (4) A sync counts the items it skips for a held key as unchanged, not as rejected, since a hold is an operator's decision and no fault of the item; a batch or a single write that names a held key fails with an error. (5) An entity the mirror has no record of may be taken down: only the hold is written, and the answer's `erase` is `null`; a mirror so held before its first load is not empty, and that load runs as a sync, not in bootstrap mode. (11) A takedown, and each sync unit, batch block and single write into a mirror, takes the partition's lock before it reads the held keys or the key's records, so that neither misses the other. (6) A release fetches nothing: the entity returns when upstream next changes it or a sync next reads it. (7) A keyed entity is refused (`ts-erase-keyed`), as it is by subject in a tenant's partition; an entity of no registered provider's mirror answers `ts-erase-not-mirrored` (404), and a release of a key that is not held `ts-not-held` (409). (8) The takedown is not given a permission of its own, and `ts-erase` is not added to the instance rights: the route checks that the request is to the primary tenant and that the caller holds `ts-erase` there. (9) Each tenant that overlays the entity composes it again, its generation bumped and its `first_seen` set again from the sources left, as a rebuild sets it; the entity's tag and the suggestion tag are queued for every tenant. (10) The `hold` record's activity row names the entity. Chapter text: 01 §5.4.

Replaced text: none.

### A68. Hybrid signatures

- **Date:** 2026-12-19
- **Source:** 0125 §1, §2, §3, §6
- **Change:** extends §2, §9; amends §6
- **Summary:** A signature's algorithm is one of two, `ed25519` or the hybrid `ed25519+ml-dsa-44`, of which both halves must verify; the instance key is hybrid, a chain founded classical rotates to one and never returns, and a checkpoint under a hybrid key carries a signature line for each half. `verify` reports where each chain stands against a quantum computer and, with `--classical-until`, refuses a classical signature that no anchor or ML-DSA cosignature dates. The reason is that a quantum computer forges Ed25519, and that a rotation made after it could is worth nothing. Chapter text: 01 §2.4, §3.4, §4.2, §4.3, §4.4, §4.7, §8.3.

Replaced text: 01 §4.2.

### A69. One entry point applies an erasure

- **Date:** 2026-12-20
- **Source:** 0126 §2
- **Change:** extends §7
- **Summary:** Which views an erasure re-derives is read from the declarations of 03 §9.9, through one entry point that every `erase` record is appended by, an account's binding and a link included, which appended theirs directly and so reached neither the purge queue nor VACUUM. VACUUM covers `private` too. Chapter text: 01 §5.3; 03 §9.10.

Replaced text: none.

### A70. The instance key is held while it signs, and a rotation checks every chain

- **Date:** 2026-12-27
- **Source:** Direct: Claude, while building the fixes of the review of chapter 01, 2026-12-27; unconfirmed
- **Change:** extends §6
- **Summary:** Every unit of work that signs with the instance key (a rotation, a tenant's founding, an instance act) first locks the instance `config` and checks, from the log, that its key is the chain's current one; any other is refused with `ts-instance-key-rotated`. A rotation also reads every tenant's chain under that lock, before it writes the new key's file, and is refused where one does not end at the current key. A review of chapter 01 found two ways to break a chain for good, after which no bundle of the instance opens: two rotations at once both passed a check made before the transaction, against `view`, and both appended a record signed by the same key; and a provisioner that had loaded the key before a rotation founded tenants with the key the instance had left, whose chains the next rotation then broke. Three calls were made. (1) A process that outlives a rotation is refused, not given the new key: it reads its key file at its start, so the operator starts it again. (2) `triplespace checkpoint` is left as it was: a checkpoint signed by a key of the chain verifies whenever it was signed. (3) A chain already broken or behind is reported, not repaired: no command appends a missing `key:` record. Chapter text: 01 §4.3.

Replaced text: none.

### A71. An erasure by subject waits for the edits in progress, and a page erased whole takes no more records

- **Date:** 2026-12-27
- **Source:** Direct: Claude, while building the fixes of the review of chapter 01, 2026-12-27; unconfirmed
- **Change:** extends §7, §8
- **Summary:** An erasure of an entity, a page or a thread by subject locks the partition before it reads its targets, as a takedown in a mirror does (A67), and a record keyed by a page that was erased whole is refused as an edit conflict. The targets were read first, so an edit in progress was committed before the `erase` record and not named by it: what it said stayed in the log, in backups and, for an entity, in every view, though the erasure had answered that all was erased. The other half is an edit that waits while its page is erased: since an erasure moves no key's newest record (A39), its base still passed, and the text it carried went under a page that was gone. The refusal covers every record under the page's key, a move and an upload included, which name no base. A thread's record is checked against the thread read under the lock, so that one erased whole is not found (A64). An edit of an entity that waits is written after the erasure, as any later edit is (01 §5.3): it carries only its own change. Chapter text: 01 §5.1, §7.

Replaced text: none.

### A72. `verify` accepts and counts what compaction kept for its revision ID

- **Date:** 2026-12-27
- **Source:** Direct: James, design discussion of 2026-12-27
- **Change:** amends §9
- **Summary:** In a partition whose history is `latest`, `verify` accepts a record that has a key and a revision ID, has lost every part and is named by no `erase` record, and counts it apart from the erased ones. Compaction keeps such a record for the revision ID in its header and writes no `erase` record (0013 A112), so `verify` failed on every mirror that had compacted a deleted entity. Writing an `erase` record from compaction was the alternative: it would add a record to say what the header already shows, and compaction may drop the same record whole and say nothing. What is lost is small and is stated: in a compacted partition, `verify` cannot tell such a record from one whose parts were all removed in the database. A record that has lost only some of its parts, has no key or no revision ID, or is in a partition whose history is `full`, still fails. Two details are Claude's: the policy is read from the partition's registry row in the bundle, and the record need not carry its key's highest revision ID, since an entity that returns upstream takes a higher one. Chapter text: 01 §6, §8.3.

Replaced text: 01 §8.3.

### A73. `key repair` gives a tenant's key chain the rotations it missed

- **Date:** 2026-12-27
- **Source:** Direct: Claude, while building the repair of tenant key chains James asked for, 2026-12-27; unconfirmed
- **Change:** amends §6, §9
- **Summary:** `triplespace key repair` appends to a tenant's `config` each rotation of the instance key its chain lacks, as a copy of the instance's own record, and a chain is followed by who signed what and not by offset, so that a copy appended late takes its place. This settles A70 (3), which left such a chain reported and not repaired, and with it every rotation of the instance refused. James asked for the command; how it works is Claude's, in five calls. (1) Nothing is signed: a rotation's signature does not cover the partition or the offset, so the instance's record verifies in the tenant, and the keys already left, which may be lost, are not needed. The copy therefore cites the authority the instance's record cites, the instance's founding record, where a copy made in time cites that record itself. (2) The late copy says when the instance rotated, in an unsigned attestation field `since`, because its own header can only say when it was appended; without it, what the new key signed in between would be reported as signed by a key not yet current. The tree commits to it, and a backup checks it against the instance's record. (3) Between the rotation and the late copy both keys are accepted in the tenant, since both signed there. A copy that is never made would leave the old key accepted, which is why a backup now reports a chain that is behind. (4) A backup verifies a tenant's partitions under the tenant's own chain, not the instance's, so that it and a bundle of the tenant agree; checked under the instance's chain, a tenant founded with a key already left could never verify. (5) A chain that a repair would not make a copy of the instance's is refused whole, and the instance's own chain is not repaired. What the repair does not change: a `tenant:` record that a left key signed in the instance's `config` is still reported there, since that key was no longer the instance's. Alternatives: a new founding record for the tenant, which would change its issuer code (0079 §1); or rewriting the partition, which the log does not do. Chapter text: 01 §4.3, §8.3; 08 §2.4, §8.7.

Replaced text: 01 §4.3, §8.3; 08 §8.7.

### A74. The server signs checkpoints and segment manifests by itself

- **Date:** 2026-12-27
- **Source:** Direct: Claude, while building the automatic checkpoint signing James asked for, 2026-12-27; unconfirmed
- **Change:** amends §6
- **Summary:** Every `triplespace-server` process that runs workers now also runs the signing worker, which signs each `logged` partition on the cadence of A34 and at the end of every job that wrote it (A36), and each sealed segment of a `hashed` one. James asked for it as 01 §4.2 designed it; these calls are Claude's. (1) The worker is a task of its own beside the queue's workers, not a kind of queued work, so that a long job cannot hold signing up; `--workers 0` turns it off with them. (2) N and T are the instance `site` settings `integrity.checkpoint_records` and `integrity.checkpoint_interval`. 23 §2.2 names the checkpoint cadence as a `site` value, while 23 §3.1 says intervals are deployment configuration; the former is followed, because the cadence says how soon a reader can be given a proof and is not a property of a machine. (3) A job's end notifies the worker over Postgres, and what is signed is the partition's head a moment later, not the exact size the finish record names: a checkpoint of a larger size covers it, and a verifier links the two by a consistency proof. (4) A checkpoint and a manifest are signed while the instance key is held, which A70 (2) had left out for `triplespace checkpoint`. A key that was left still verifies what it signed, but `verify` could not tell a checkpoint signed after the rotation from one before it, and the same lock keeps a tenant from being erased while its log is signed. The cost is that a long instance act delays signing. (5) A head that does not extend the latest checkpoint is refused, reported and tried again each minute, and other partitions are signed; signing it would have put the instance's name to a rewritten log. The signer's commit also waits for the disk whatever the server is set to, so that a crash does not take back records it signed. (6) A second copy of the database that runs with the same key cannot be detected, and is documented. (7) `triplespace checkpoint` stays, for a log no server runs on, and signs what it can before it reports what it could not. Two costs of keeping every checkpoint were found: `verify` rebuilt the tree for each one, and four readers loaded all of them to use one; both are changed. A bundle still holds one file per checkpoint, up to 525,600 a year for a partition written without pause. Chapter text: 01 §4.2, §4.3.

Replaced text: 01 §4.2, §4.3.

### A75. The log names the one database it is signed in, and only two commands make a key

- **Date:** 2026-12-27
- **Source:** Direct: Claude, while building the two fixes James asked for in the review of A74, 2026-12-27; unconfirmed
- **Change:** amends §6
- **Summary:** An instance `config` record, `signer`, names the database the log is signed in, and nothing is signed in any other until an operator runs `triplespace checkpoint --take-over` there. This replaces A74 (6), which left a second copy of the database, run with the same key, to the operator's care. James asked that both this and the handling of a wrong key file be fixed; how is Claude's, in six calls. (1) The database is known by its system identifier, its OID and the server's timeline, which together tell apart every copy Postgres itself makes. A copy of the server's files or disk has all three, and is documented as the case left: telling it apart needs a party outside the database, which witnesses are (0081 §6). (2) It is a record in the log, not a row of `ops`, so that every kind of copy carries it, a move is attributed and signed, and restoring needs no rule of its own. (3) The timeline is included, though a failover changes it too: signing then waits for the operator, and catches up when told. The other choice, to sign on, would have let a recovered backup sign a second history, which nothing undoes. (4) An instance created before the record existed signs nothing until `--take-over` is run on it once, since the upgrade cannot tell an instance from a copy of it. (5) `instance create` and `instance setup` read `TRIPLESPACE_KEY_FILE`, as every other command did, and a key is made only by `instance create` and `key rotate`. Until now any command given a path with no file made a key there and went on with it, so a server with a mistyped path ran with sessions of its own and signed nothing. (6) In `production` a server refuses to start with a key that is not the instance's current one; in `development` it warns. Where the chain itself does not verify, the server starts in both, since it can still serve. Chapter text: 01 §4.2, §4.3; 23 §2.2.

Replaced text: 01 §4.2, §4.3.

### A76. A bundle carries the records its own rest on, and `verify` checks against them

- **Date:** 2026-12-28
- **Source:** Direct: Claude, while building the checks of client signatures and authorities James asked for, 2026-12-28; unconfirmed
- **Change:** amends §9.1, §9.3; extends §9.5
- **Summary:** `verify` checks every client signature against its actor's key, and every authority an instance or founding attestation cites against the record itself; where a bundle does not hold those records, it carries them in an extract, `extract.cbor`. James asked for both checks; how is Claude's, in seven calls. (1) One extract serves both: §9.5 had it for authorities, and the key records an export lacks are the same thing, a record of a partition left out that one of the bundle's rests on. (2) Its entries are those of a `records` export, with the same proofs and the same way of withholding a part, so there is one form to verify. (3) A signature is held to its key's records as of the moment the signed record was appended, not as they are now, so a key revoked or expired since leaves what it signed good. 0024 A38 makes the service's own order agree with that. (4) What a bundle does not include is a warning and is counted: a record appended since the last checkpoint cannot be proved, and refusing to export until the next would make an export depend on the signer. What is included and wrong is a failure. (5) A key that no record names is a failure where the bundle holds the tenant's whole `actors`, and a warning otherwise. (6) The bundle's format stays 2. A release that does not know the file reads the rest correctly and reports what it did before, unlike the lost checkpoints that made 0103 A21 raise it; and `bundle.cbor` states the file's hash, so a release that does know it cannot miss that it is gone. (7) The dump's public bundle carries an extract too, since it is an export bundle. Not covered: a `records` export carries no keys or authorities, and `verify --records` still leaves the signatures in it unchecked. Chapter text: 01 §2.4, §8.1, §8.3, §8.5; 08 §8.7.

Replaced text: 01 §2.4, §8.1, §8.3, §8.5; 08 §8.7.

### A77. Chapter 01 says that an erased upload's bytes are destroyed

- **Date:** 2026-12-28
- **Source:** Direct: Claude, while building the checks of client signatures and authorities James asked for, 2026-12-28; unconfirmed
- **Change:** corrects §7
- **Summary:** 01 §5.5 now says that erasing an upload's content destroys its bytes, as 0039 A25 and A26 built it. A61 had written that nothing frees them, the day before A25 was built, and the sentence was left. The expunge is still not built. Chapter text: 01 §5.5.

Replaced text: 01 §5.5.

### A78. A move keeps no copy of its page's text

- **Date:** 2026-12-29
- **Source:** Direct: Claude, while building the fixes of the 2026-12-29 review of 0126, 2026-12-29; unconfirmed
- **Change:** amends §7
- **Summary:** The stored revision of a page's move names the record that holds the text the page kept, and what that record loses or has hidden, the move does too. Until now a move stored a second copy of the text under its own revision, and an erasure took the text of the record it named and no other. So a text erased after a move and an edit was still read by anyone at the move's revision, in the history, a parse, a comparison and an export, and a text erased after a move alone was erased from under the page, which went on showing it, though the latest text is meant to be refused. A rebuild then wrote the text before the erased one, both at the move and on the page. A hidden text was read at the move too. The review of 2026-12-29 found this. How it is fixed is Claude's, in eight calls. (1) `view.entity_revision` has a column, `text_offset`, which a move's row fills and leaves `state` empty; a constraint refuses a row with both. The other choice was to have the erasure find and empty the copies. It would have closed this case and left the next reader or act to know of the copies as well. The cost is one more read by key for a text at a move, for each page move a feed lists and for each revision an export writes. (2) A move after a move names the record, not the move, so one step always reaches the text. (3) A revision whose text is erased, or was withheld by the source it was adopted from, has a row with neither, where it had none. A reader of the newest text therefore finds that there is none, rather than the one before. This also changes what a withheld text leaves: a page whose latest revision has one shows no text, and has no length, links, categories or redirect from the text before it, and a rollback or a revert to it is refused instead of putting back an older text. (4) The text the page shows is refused (`ts-erase-current`) by asking which record its newest stored revision reads, so any number of moves and uploads after that record leave it refused. (5) The history flags the move as it flags the record's own revision, `texthidden` with `erased` or `suppressed`, and `GET /activity` says its content is hidden. These bits are read from the record's row when the move's is, and are not written to the move's own, because the move is a log event too and hiding an event's content hides its titles, which are not the text. Showing a hidden text again therefore needs nothing more. (6) An export leaves the text out at the move for a reader who may not read it at the record. (7) The migration `0090_moved_text` repairs what was written before, without a rebuild. It finds the moves in the log, by the operation each record holds, and not in the feed, which is composed after the pages and may be behind them, as the fault named last here left it: a move the feed had not reached would have kept its copy. Each move names its record and loses its copy. A page whose text was erased from under it shows none until it is edited: its search words, links, categories and redirect from that text go, its reports are built again by the worker, its caches are purged, and the tables are queued for the vacuum. What a reader exported, or a backup took, before the migration still holds the copies; a dump holds no page. (8) A page's mentions are told against the newest text before them that is held, not against none, so that an erasure and a rebuild tell nobody of one twice. Last, the projection of the log's feed stopped at a move of a file's page that came after an upload, because it read the upload as a page's record when it looked for the title before the move, and it passes over it now. Not covered, and so before this, with or without a move: a rollback, a job's revert and an import that puts the page's latest text back each publish a text that is hidden, and a rollback or a revert that read its text before an erasure commits writes the erased one back; an interface message is served from a page whose text is hidden; and the links, categories and redirect of a hidden text are still listed. Chapter text: 01 §5.1, §5.3; 03 §4.2; 09 §6.3; 10 §3.2; 16 §5.2; 18 §1.3.

Replaced text: 01 §5.1; 03 §4.2.

### A79. The takedown of a mirrored entity reaches a tenant's entity source

- **Date:** 2026-12-29
- **Source:** Direct: Claude, while building the fixes of the 2026-12-29 review of 0126, 2026-12-29; unconfirmed
- **Change:** extends §7 (A66)
- **Summary:** The takedown A66 made for a registered provider's mirror, and the hold on its key, are asked for an item of an entity source at the tenant that declares the source, by a holder of `ts-erase` there. A66 kept the takedown to the primary tenant because every tenant reads a mirror; a source's partition is its tenant's alone (0078 §4), so the reason does not hold for it, and nothing else could erase what it holds. A provider's mirror is as A66 left it. What was decided and built is 0126 A64. Chapter text: 01 §5.4.

### A80. Why something was erased is a part of its own, and is never public

- **Date:** 2026-12-30
- **Source:** Direct: James, design discussion of 2026-12-30
- **Change:** amends §7, §9.2, §9.3
- **Summary:** An `erase` record keeps its reason class and its authority in a fourth part, `basis`, and its content says only what was erased, the targets and the parts. The basis is never given to the public; a record written before, which has the two in its content, has its content withheld whole instead; and `verify` accepts an export that withholds them. The reason class and the authority were always for holders of `ts-viewerasures` (0016 §6), and the log event kept them so, but the record itself was published with them in its content: by its route, in every export and in the bundle of every dump. A part of its own was chosen over withholding the content of every such record, because what was erased has to stay readable. Whoever holds a copy needs the targets in order to erase the same, and `verify` needs them to account for each part that is gone. A record already written has no such choice, since its leaf commits to the bytes it has, so its targets are withheld with its reason. What the public still learns of it is what was erased: each target's parts show as erased, and the log event, where there is one, lists the offsets or the key, and the parts. `verify` counts such a record and what it may have erased, in place of matching them. The leaf of so short a part is safe to show because each part has 16 random bytes of salt of its own, withheld with it. How it was built is A81, and who reads the basis is 0016 A58. Chapter text: 01 §2.3, §5.1, §5.4, §5.5, §8.2, §8.3; 09 §6.6; 17 §1.1, §1.2; 21 §4.4.

Replaced text: 01 §5.1, §8.3.

### A81. How the basis of an erasure is found, withheld and accounted for

- **Date:** 2026-12-30
- **Source:** Direct: Claude, while building the hidden basis of an erasure, 2026-12-30; unconfirmed
- **Change:** extends §7; amends §9.2 (A31), §9.3
- **Summary:** An export withholds the basis of every `erase` record, whoever asks for it, and `verify` accounts for what an unreadable one may have erased by a narrow rule and counts it. A80 left these calls open. (1) One function says which part holds the basis: part 3 where the record has one, and the content where it has not. It counts the parts and reads none, so it is right about a record whose content cannot be read. The payload type stays `scatter:v0/erase`: with a second type, everything that looks for an erasure by its type would have had to know both. (2) A record without its reason class or authority is read as one whose both are empty, since every public copy is such a record. (3) The basis is withheld after every other rule, and the records are found in the log by their payload type and not in the feed, which has no row for an erasure in `config` or an entity source's partition. It is withheld from its holders too: an export, a dump and a `records` export are made to be handed on. (4) An `erase` record whose target may not be read, because it is gone, deleted or restricted for moderation, loses its basis alone. A31 (2) withheld every part of such a record, so an export of a tenant that had erased a page whole held no record that accounted for it, and did not verify. The record says no more than the targets' headers beside it do. A confidential target's is its leaf alone, and a hidden comment, a hidden author and a suppression are withheld, as before. (5) `verify` calls an `erase` record opaque where its content is missing and listed as withheld. It excuses an erased part that no readable record accounts for only where an opaque one of the same partition comes after it and, if that one's header has a page ID, the target's header has the same; both are counted and printed. This gives a dishonest exporter nothing new, since a part it lists as withheld is passed already. A record kept as its leaf alone excuses nothing, since it does not show that it is an `erase` record. (6) A record accounts only for what comes before it, by offset now as by key. (7) Only a bundle whose scope is `export` may withhold. In any other, or in one that states no scope, a withheld list is a problem of its own and accounts for nothing, at both levels: a backup withholds nothing, so a list in one is a way to pass over what it lost. The scope is read from `bundle.cbor`, which nothing signs. (8) The migration `0100_erasure_basis` takes back what the instance keeps of what it gave before, for each tenant with an `erase` record in a published partition: its export epoch moves, which voids its kept export files, its tag is purged, and the cache epoch moves. In a restore it runs before the log is loaded and finds nothing, so a restore moves the export epoch of every tenant itself, whatever the backup's age: a file kept from before it is asked for again. The migration does not reach a dump on disk. A dump is withdrawn by what the log holds that the dump did not see, and here the log holds nothing new, so one written before is served until `dumps.keep` pushes it out or the operator deletes its directory. A copy already downloaded cannot be recalled. (9) Every process of an instance is upgraded together, and an instance that has written a record with a basis does not go back: an older server, worker or command refuses such a record for having no reason. An older `triplespace verify` passes an export whose `erase` records all have a basis and fails one that holds an opaque record. (10) Nothing erases a basis, and `parts` that name it are refused as they were. What that leaves is Q9. (11) The activity row of an erased record of a thread names its thread, from the header, as a page's names its page. Without it a restriction of the thread itself ended when the thread was erased whole: its records were given to everyone, and an export, which left the `erase` record out, did not verify. The same migration gives the rows already written their thread, and gives the event of a hiding of such a record, which a rebuild wrote without it, the thread in `of`. Carrying the targets of an older record in `withheld.cbor` was not chosen: the list is the exporter's word, with nothing in the log to hold it to, and `verify` would have reported as matched what it had only been told. Not covered: the event of an erasure by offset names the record erased from and not, in `of`, the page or the entity that record is about, so where that is confidential neither the event nor the `erase` record is hidden with it, and only the basis is kept from those outside; a page, a thread or an entity erased whole keeps only a restriction of its own or of a set it is a member of, so a confidential one from its namespace (for an entity, that of its type), its parent page or its talk page no longer reaches its records, nor the `erase` records about it, so an outsider is given the headers of the first with every part erased, and all but the basis of the second; an `erase` record of an entity source's partition that names a confidential item by its key has no event and no key in its header, so its content and its comment are read by those the restriction keeps out; and an export does not say which of its partitions keep the latest state alone, so `verify` fails one that holds a record compaction kept for its revision ID (A72). Chapter text: 01 §5.1, §5.3, §5.5, §8.2, §8.3; 08 §8.3; 09 §6.6.

Replaced text: 01 §8.3.

### A82. Lost records and incomplete backups fail `verify`, and a new key is on the disk before the log names it

- **Date:** 2026-12-31
- **Source:** Direct: James, design discussion of 2026-12-31
- **Change:** extends §6, §9.3
- **Summary:** `triplespace verify` fails a bundle that has lost records and a backup that a restore would refuse as incomplete, and the instance's new key is forced to disk before a record names it. An offset whose record is gone keeps its leaf, whether compaction removed the record or a fault did, and `verify` counted every such offset as compacted: a backup made after a table of records had been emptied was passed, and restored, without a word. Nothing is compacted in a partition whose history is `full`, so an offset without its record there is lost, and is a problem unless the export withheld it. A backup that had lost its carried or sealed files, or that never finished, was passed too, since `verify` looked at the log alone; it now reports what the restore would refuse. `instance create` and `key rotate` wrote the key's file and never forced it out, so that a power cut after a rotation could leave a log whose current key no file held; the file and its directory now go to disk first, and a failure there appends nothing. Chapter text: 01 §4.3, §8.3.

### A83. How a lost record is told from a compacted one, and what stops for it

- **Date:** 2026-12-31
- **Source:** Direct: Claude, while building the checks for lost records and incomplete backups, 2026-12-31; unconfirmed
- **Change:** extends §6, §9.1, §9.3
- **Summary:** A partition's `graph:` record decides whether an offset without its record is lost, and whatever makes a copy that a reader would take for whole stops for one. A82 left these calls open. (1) The record is read from the `config` partitions the bundle holds. A partition's policies never change once it is made, which a trigger of the database holds too, so its first record decides, and a later one that says otherwise is a problem. The registry row and the name in `bundle.cbor` are unsigned: the record is found by the partition's ID, the row is asked only where there is no record, and where the two differ, in the policies, the name or the tenant, `verify` reports it. The log's own row, `log.partition`, is asked in the same way, by an export, a dump, a job and a rebuild. A restore does not refuse for that: it registers the partition as the row says and loads the same history. A `config` that lost its own record is taken as `full`, since every `config` is; without that, an emptied one would have left every partition of the bundle unjudged. (2) This settles a fault A81 named: an honest export of a tenant whose entity source had been compacted failed `verify`, since an export states no registry row, and a record compaction keeps for its revision ID looked like an erasure that nothing accounted for. (3) Where nothing says, as in the bundle of a dump, which holds `local` alone, the offsets are counted and reported as not judged, and fail nothing. (4) In a `latest` partition a lost record cannot be told from a compacted one, and nothing reports it. (5) A lost record that an export withholds whole, because its target is confidential, is in the bundle's withheld list and passes `verify`; the command that writes the export names it all the same. (6) `triplespace dump`, a dump job and a queued export fail, and leave no file; `triplespace mediawiki-dump` writes what there is and fails. An export job asks only about the records its file is written from; for a talk page those are any of its partition, since its text is put together from every post there. An export answered in place (`POST /export` under `export.sync_revisions`, `Special:Export`, `action=query&export`) does not ask, and nor does any other read of a running server. (7) `triplespace rebuild` refuses before it empties anything, unless given `--accept-lost`, the flag a restore takes. The count is one index-only scan of each `full` partition: 0.4 seconds for 3 million records, and 4 seconds in a table never vacuumed. It is made in one snapshot, since a tenant or a source made meanwhile would look lost, and only by a login that may read the records: to one of a public role the accounts' records are hidden, which is refused as that and not as a loss. The rebuild empties the views by partition, for each that is left, so of one that is gone whole some rows stay, such as its entries in `view.activity`; a restore of a backup made since has none. (8) Nothing records that a loss was accepted (Q11). (9) A replay that goes on without lost records passes over what rests on them. A job's end whose start was lost could not be applied, nor an account's record whose `tenant:` record was, so that `--accept-lost` got past only some losses. Such a record is now undone for the one projection that failed, by a savepoint around each application, which that projection is moved past; the command names what was passed over. Which failures these are is not decided by asking what each record rests on: it is any that a projection itself reports, or that the database refuses for a value or a constraint, and not one that leaves the database unable to go on. A fault that has nothing to do with the loss is thus passed over too, and named with its reason. Only a log known to have lost records is replayed so. (10) A lost `farm` record is never accepted, since nothing else in the log says what the instance is. A lost `tenant:` record is, and the command says that no server then serves that wiki. A lost record that hid or deleted something is accepted like any other, and what it kept from view shows again after the replay; the command cannot name it, since only its hash is left. (11) A partition can be lost whole, with its row or its entry in the bundle. It is missed by its `graph:` record, and a `config`, which holds its own, by the `tenant:` record or by the tenant's other partitions; a tenant whose `tenant:` record says it is erased is not missed. `verify` asks this of a backup and not of an export, which leaves partitions out by design and holds the records of all; the command that writes an export names a public one that is gone. One accepted as gone is not registered anew, empty: whatever needs it is refused from then on, which the command says. (12) What the extract of an export lacks fails the export, and `verify` shows it as a leaf alone on the extract's line and does not fail, since the withheld records of an honest export look the same there. A dump does not fail for it. (13) `verify` and every refusal name the first ten runs of a partition and count the rest. (14) The other secrets that cannot be made again are written as the instance key is: a backup key's secret half, an opened share, a resealed `sealed/key.cbor`, and the seeds `credential issue` makes. Chapter text: 01 §4.3, §8.1, §8.3; 02 §4.1; 03 §6.1; 21 §4.2.

### A84. A host used again names its logs by the use

- **Date:** 2027-01-01
- **Source:** Direct: James, design discussion of 2027-01-01
- **Change:** extends §6 (A29)
- **Summary:** The origin of a tenant's partition is `{host}/use/{n}/log/{name}` where the tenant is the nth to have the host, from the second on. A tenant made on the host of an erased one has new logs under the same key, and its origins were the erased one's, so one name had two signed checkpoints of one size with different roots. A tenant takes an address that was used only by a declared new use (0111 A6), whose number its `tenant:` record states. First uses keep `{host}/log/{name}`, and no origin that exists is renamed. The origin is registered with the partition, as A29 has it, for a partition made later as well; where a partition has none, it is derived with the number from the tenant's last record in the log. Chapter text: 01 §4.2; 02 §1.3; 08 §1.1, §2.1.

Replaced text: none.

### A85. No record holds the null character, and one that does stops nothing

- **Date:** 2027-01-01
- **Source:** Direct: Claude, while building the handling of the null character, 2027-01-01; unconfirmed
- **Change:** extends §2
- **Summary:** Every store refuses an append whose payload type, key or body has U+0000 in any text, and whatever reads a part's value is given U+FFFD in its place. A label or an edit summary with one was accepted and committed; Postgres stores the character in no `text` and no `jsonb`, so the wiki's entities, activity and identities stopped at that record for everyone, and a rebuild, and a restore with it, failed for good. Any editor could do it. These calls are made here. (1) **The check is where every store's appends meet**, and not in the restore of a record that is in a log already, which has to keep it. (2) **The reading is in the one function that decodes a part**, and not in each projection. What is hashed, signed, verified, compared with a later copy or exported as a record takes the bytes, which nothing changes. (3) **Nothing is migrated.** A stopped partition is tried again within five minutes or at its next write, and a rebuild reads as the live projection does. A state that an earlier release stored with the character in it is read in the same way, and a post's size stays that of its bytes. (4) **A job or a sync rejects the one thing that holds it**: a batch its line, a sync, a bootstrap or a follower its entity, an adoption its revision, and an import its page, whole, since a page without one of its revisions would be a history that never was. The entity keeps the state that was held. Replacing the character there too was the alternative: an upstream's text is recorded as it gave it or not at all. Chapter text: 01 §3.5; 05 §3.3.

Replaced text: none.

### A86. Nothing is destroyed on the word of what a loss has left

- **Date:** 2027-01-02
- **Source:** Direct: Claude, while building the provisioner's handling of a log that has lost records, 2027-01-02; unconfirmed
- **Change:** extends §6, §9.3 (A83)
- **Summary:** Whatever deletes for good because of what a record says, or because none says otherwise, first asks the log whether it lacks a later one that could. A83 let a log with losses be replayed on request, and its views are mended by another rebuild once the record is back. What was deleted by them meanwhile is not. Two things did that. The provisioner deleted the data of living wikis, which 0111 A11 ends. The orphan sweep deleted the bytes of every file whose upload record was lost, an hour after the rebuild at the latest. It now leaves every object at a content address that nothing names, for as long as the wiki's `pages` lacks a record, and goes on with the rest. The cost is that such a wiki's abandoned uploads are kept, and that the partition is counted once an hour where there is one. The bytes of an erased file are destroyed as before, although a lost record may have named them as well: an erasure is asked for, and one that waited for good would be the worse fault. The commands that name a wiki as registered by nothing now also name one whose slug has only an erased wiki's record left. Chapter text: 03 §6.1; 12 §5.3.

Replaced text: none.
