# 0123. Anchors and beacons: a record's time, grounded outside the instance

- **Status:** Proposed
- **Date:** 2026-12-18
- **Updated:** 2026-12-19 (A1)
- **Author:** James Hare / Claude Fable
- **Uses:** [0005](0005-crate-organization.md), [0006](0006-log-integrity-and-erasure.md), [0013](0013-postgres-storage.md), [0022](0022-federation.md), [0081](0081-recovery-keys-and-continuations.md), [0085](0085-settings-and-preferences.md), [0122](0122-credential-registries.md)

## Context

Every time the log holds is the instance's own. A record's header says when it was appended, by the server's clock; a checkpoint says what the tree held and is signed by the instance key; a client-signed document, such as a credential's proof ([0122](0122-credential-registries.md) §10), carries a time its signer wrote. A reader who does not trust the host, or a signer, has no way to tell when any of it was made. [0006](0006-log-integrity-and-erasure.md) left this open as its Q2, "whether checkpoints should be anchored externally".

The question came back while building credential proofs. A revoked issuer key stays resolvable so that credentials signed before the revocation still verify (25 §5.2), which asks a verifier to compare when a proof was made with when the key was revoked; the proof's `created` is the signer's word, and a thief holding a revoked key can write any time there. The server is not fooled, since it refuses at the append a signature by a key that is no longer current (01 §2.4), but an outside verifier has only the two times the instance and the signer give. The award's record and the key's revocation are in different partitions, so the log's own order does not compare them either.

Two kinds of evidence close this without trusting anyone's clock. A public timestamping service proves that a hash existed **no later than** some time: OpenTimestamps does it by committing the hash, through a calendar server, to a Bitcoin block, and the proof verifies afterwards without the calendar. A value nobody could have predicted, such as a recent block's hash, proves that whatever contains it was made **no earlier than** that value existed. Together they bracket a record's time from both sides. Witnesses ([0081](0081-recovery-keys-and-continuations.md) §6) are a neighbouring mechanism for another purpose: a witness refuses a fork, and the time on its cosignature is its own clock, a party to trust.

### Direction

James's direction, from the review of the credentials crate on 2026-12-18:

- **"As a general principle I'd like to be able to ground timestamps in something external like OpenTimestamps."**

And his choices the same day, among the options put to him and the draft's open questions: a general anchor with OpenTimestamps as its first kind, rather than OpenTimestamps alone; the latest checkpoint of every partition that has grown, on a cadence, rather than every checkpoint or the `config` partition alone; off by default, since it sends hashes to servers run by third parties; and the lower bound decided now, rather than left as an open question. On the draft he settled four questions as recommended: the instance's own partitions have an instance setting; the OpenTimestamps proof reader is written in the crate; a proof with a hash step other than SHA-256 is refused; and a credential's answer names the record that holds it.

## Decision

### 1. Anchors (settles 0006 Q2; extends 0006 §6)

*Current text: [01](../architecture/01-log-and-records.md) §4.4.*

### 2. What is anchored, and when

*Current text: [01](../architecture/01-log-and-records.md) §4.4.*

### 3. The `opentimestamps` kind

*Current text: [01](../architecture/01-log-and-records.md) §4.4.*

### 4. Beacons (extends 0006 §3)

*Current text: [01](../architecture/01-log-and-records.md) §4.5.*

### 5. The time of a record

*Current text: [01](../architecture/01-log-and-records.md) §4.6.*

### 6. Verification and bundles (extends 0006 §9)

*Current text: [01](../architecture/01-log-and-records.md) §8.1, §8.3.*

### 7. Storage (extends 0013 §2)

*Current text: [03](../architecture/03-storage-caches-and-search.md) §2.2.*

### 8. Settings (uses 0085 §1)

*Current text: [01](../architecture/01-log-and-records.md) §4.4.*

### 9. API (extends 0022 §1; extends 0122 §12)

*Current text: [17](../architecture/17-federation-and-publication.md) §1.1; [25](../architecture/25-credential-registries.md) §5.2.*

### 10. Crates (extends 0005 §2)

*Current text: [22](../architecture/22-crates-and-stack.md) §2.1.*

### 11. Scatterbase

*Current text: [22](../architecture/22-crates-and-stack.md) §1.3.*

## Alternatives considered

- **Trusting the time a signer writes,** checked against a key's validity. It is what a standard verifier does, and it stops a mistake, not a thief.
- **The log's order alone.** It needs no outside party and settles which of two records in one partition came first; it says nothing across partitions, and nothing to a reader who doubts the host.
- **Witness cosignatures as the time.** A witness's cosignature carries a timestamp, and the design already has witnesses. It is a second party's clock, and the default witnesses only `config`.
- **An RFC 3161 timestamp authority.** The answer is immediate and the proof small, but it rests on the authority's key and clock. It fits as a later kind of anchor (§1).
- **A stamp for each record or each credential.** Simpler for a verifier holding one document, and many more proofs; a checkpoint's anchor covers every record under it through the inclusion proof the design already serves.
- **A beacon as a record of its own** in every partition. It would need an attestor that asserts nothing, and would grow an idle partition for ever. Carried in the next record's attestation, a beacon costs a few bytes on a record that was being written anyway (§4).

## Consequences

- **A record's time can be checked without trusting the instance,** within the bounds §5 gives: no later than a Bitcoin block some hours after it, no earlier than a block some time before it.
- **Recent records have no upper bound yet.** A record waits for the next round, and its proof for a block to be mined and buried: hours, during which the instance's clock is all there is.
- **An anchored checkpoint cannot be quietly replaced.** A host that rewrote history before one would have to show a second checkpoint of that size, which the store refuses (01 §4.2), or forgo the anchor.
- **An instance with anchors makes outbound calls,** from a command that holds no key. An instance without them makes none, which is the default.
- **Nothing the instance decides waits on an anchor.** Anchors and beacons are evidence for readers; every rule of the write path keeps using the log.
- **A standard Open Badges verifier does not read any of it.** For such a verifier the registry's own answer at `GET /credential/{id}` remains the check; a reader who wants more has the record, its inclusion proof and the anchor.

## Open questions

- **Q1. Instance partitions.** *Settled by §8.*
- **Q2. Our own reader of OpenTimestamps proofs, or the `opentimestamps` crate.** *Settled by §10.*
- **Q3. Hash operations other than SHA-256.** *Settled by §3.*
- **Q4. The worker.** `triplespace anchor` is run by cron, as `triplespace checkpoint` is until the signing worker exists (01 §4.2). Whether anchoring later moves into a worker, which must not be the one that holds the instance key.
- **Q5. A credential's bounds.** *Settled by §9.*
- **Q6. A second kind of beacon.** A randomness beacon such as drand gives a new unpredictable value every few seconds where Bitcoin gives one about every ten minutes, and its values verify by a signature rather than a chain of headers.
- **Q7. The header source.** §3 names an Esplora-compatible API for block headers. Whether a `bitcoind` RPC endpoint, or a file of headers, should be accepted in its place.

## References

- [OpenTimestamps](https://opentimestamps.org/), and its [proof format](https://github.com/opentimestamps/python-opentimestamps).
- [C2SP tlog-checkpoint](https://c2sp.org/tlog-checkpoint), [signed-note](https://c2sp.org/signed-note), [tlog-witness](https://c2sp.org/tlog-witness).
- [RFC 3161](https://www.rfc-editor.org/rfc/rfc3161), Time-Stamp Protocol.
- [Esplora HTTP API](https://github.com/Blockstream/esplora/blob/master/API.md).

## Amendment log

### A1. Under a hybrid key the anchored note carries both signature lines

- **Date:** 2026-12-19
- **Source:** 0125 §3
- **Change:** extends §2
- **Summary:** What is anchored stays the note as stored, with the instance's signature and no cosignature; under a hybrid instance key that is both of the instance's lines, so the evidence covers the ML-DSA signature too. Chapter text: 01 §4.4.
