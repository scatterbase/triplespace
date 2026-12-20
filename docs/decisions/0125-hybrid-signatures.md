# 0125. Hybrid signatures: a key chain that outlives Ed25519

- **Status:** Proposed
- **Date:** 2026-12-19
- **Author:** James Hare / Claude Fable
- **Uses:** [0005](0005-crate-organization.md), [0006](0006-log-integrity-and-erasure.md), [0024](0024-subsidiary-accounts.md), [0033](0033-backend-stack.md), [0040](0040-instance-prerogatives.md), [0081](0081-recovery-keys-and-continuations.md), [0123](0123-anchors-and-beacons.md), [0124](0124-hybrid-sealing.md)

## Context

Everything the log proves to an outsider ends in an Ed25519 signature. The instance key signs every checkpoint and segment manifest, every instance attestation, and each rotation of its own chain ([0006](0006-log-integrity-and-erasure.md) §6); recovery keys, which are designed and not built, are to sign the records that let a community leave a host ([0081](0081-recovery-keys-and-continuations.md) §1); an actor may sign its own records ([0024](0024-subsidiary-accounts.md) §4). A large quantum computer forges all of them. Unlike encryption ([0124](0124-hybrid-sealing.md)), nothing is lost before such a computer exists: a signature cannot be forged in advance. What matters is what is in place by then, and one step cannot be taken late. A chain moves to a new key by a rotation that the old key signs, so a rotation to a post-quantum key made after Ed25519 has fallen is one a forger could have made as well.

The review of 2026-12-19 found the design part of the way there. Signatures and key records name their algorithm (`alg`), though every crate knows `ed25519` alone and chapter 01 fixed a signature at 64 bytes. Checkpoints are C2SP signed notes, which carry any number of signature lines and tell a verifier to ignore a line by a key it does not know. Anchors ([0123](0123-anchors-and-beacons.md)) give evidence made of hashes and proof of work that a checkpoint existed by a certain time, which survives a quantum computer, though they were not designed for that. And recovery keys, continuations and witnessing are not built, so they can still be given a second algorithm from the start.

Outside the project, ML-DSA is standardized as FIPS 204. C2SP has given the timestamped ML-DSA-44 cosignature a signed-note type (`0x06`) and says witnesses should use it; it has numbered no type for a log's own ML-DSA signature. Pairing a lattice signature with a classical one, both required, is the cautious practice while the lattice schemes are young. An ML-DSA-44 signature is 2,420 bytes where an Ed25519 one is 64.

### Direction

James's direction, in the session of 2026-12-19, after the review:

- **"Work on one or more ADRs that address Triplespace's vulnerabilities in the face of post-quantum."**

And his choices the same day, among the options put to him: two ADRs, this one for signatures and 0124 for sealing; for the instance key, a hybrid key, Ed25519 with ML-DSA, of which both must verify, with a checkpoint keeping its standard Ed25519 line and gaining an ML-DSA one, rather than deciding only how an algorithm is added, or replacing Ed25519 outright; and the hybrid now for the instance key chain, checkpoints, instance attestations and the recovery keys, with client and subsidiary signatures given only the ability to take another algorithm later, rather than making every signature hybrid or covering checkpoints and the key chain alone.

## Decision

### 1. Signature algorithms, and the hybrid one (extends 0006 §2; amends 0040 §3)

*Current text: [01](../architecture/01-log-and-records.md) §2.4, §3.4; [08](../architecture/08-tenants-and-instances.md) §8.3.*

### 2. The instance key is hybrid (amends 0006 §6)

*Current text: [01](../architecture/01-log-and-records.md) §4.3.*

### 3. A checkpoint carries a line for each half (amends 0006 §6; extends 0123 §2)

*Current text: [01](../architecture/01-log-and-records.md) §4.2, §4.4.*

### 4. Recovery keys are hybrid (amends 0081 §1; extends 0081 §2)

*Current text: [08](../architecture/08-tenants-and-instances.md) §6.8.*

### 5. Witness cosignatures of either kind (extends 0081 §6)

*Current text: [01](../architecture/01-log-and-records.md) §4.3.*

### 6. What holds once Ed25519 does not (extends 0006 §9)

*Current text: [01](../architecture/01-log-and-records.md) §4.7, §8.3.*

### 7. An actor's key stays Ed25519 (uses 0024 §4)

*Current text: [01](../architecture/01-log-and-records.md) §2.4; [07](../architecture/07-actors-and-accounts.md) §5.4.*

### 8. Crates and the stack (extends 0005 §2; amends 0033 §6)

*Current text: [22](../architecture/22-crates-and-stack.md) §2.1, §4.4.*

## Alternatives considered

- **Deciding only how an algorithm is added,** and choosing none. The least work, and it protects nothing; the one step with a deadline, rotating while Ed25519 holds, would wait on a later ADR. Put to James and not chosen.
- **Replacing Ed25519 with ML-DSA.** One signature to check. Standard C2SP tools would stop verifying the log's own signature, and a flaw in a scheme a few years old would have nothing behind it. Put to James and not chosen.
- **Two keys in the chain, one of each algorithm,** each registered and rotated by its own record. Every rule about "the current key" would become a rule about two, and a chain could hold one without the other. A hybrid key is one key with two halves, so a rotation to it is the rotation that exists.
- **ML-DSA-65.** A wider margin, at 3,309 bytes a signature. ML-DSA-44 is what C2SP gives witnesses, so one parameter set serves the instance's signatures and the cosignatures it checks, and the Ed25519 half stays beside it. Left as Q1.
- **SLH-DSA, a hash-based signature.** It rests on SHA-256 alone, which the log already trusts, and would suit a recovery key, which signs rarely. Its signatures are 7.9 kB or more and signing is slow. Left as Q2.
- **Hybrid client signatures now.** About 2.4 kB on every signed record of a mass ingest, and ML-DSA in the wasm client, to protect a signature that the log already keeps good once it is under an anchored checkpoint (§6). Put to James and not chosen.
- **A registry file of algorithms.** The registries hold names an instance's data uses; an algorithm needs code to verify it, so a name in a file would enable nothing. The table in chapter 01 is the list.
- **A date in the log after which classical signatures stop counting.** The log cannot know the date, and a host could set one to suit itself. The reader sets it (§6).

## Consequences

- **A new instance has nothing a quantum computer can forge in its chain.** Its founding key is hybrid.
- **An instance that exists has one step with a deadline:** rotating to a hybrid key, and anchoring or witnessing its `config` partition so that the rotation is dated by something that survives. Done in time, its whole history is covered; done late, the rotation proves nothing to a reader who does not trust the host.
- **Anchoring becomes part of the answer,** though it stays off by default. A tenant with neither anchors nor an ML-DSA witness has only its host's word for a chain that began classical.
- **Standard C2SP tooling keeps working.** A hybrid checkpoint's first line is the Ed25519 line every tool expects; the second uses a type byte of this project's own, which other tools ignore and no other tool checks.
- **Checkpoints and instance attestations grow.** About 3.3 kB a checkpoint and 2.4 kB an instance attestation. Checkpoints are written once a minute at most; instance acts are rare, though a job that appended many records under the instance attestation would feel it.
- **Actor signatures are not protected in themselves.** After the break a client signature shows that the instance checked it, and an anchor shows that it was made before the anchor's time. An actor who needs more than that needs a later ADR (Q3).
- **Recovery keys start hybrid,** so the keys held longest are never classical. A holder's key is about 1.3 kB of public half and two 32-byte seeds of secret.
- **`ml-dsa` joins the stack** as a young pure-Rust crate. A flaw in it does not make a hybrid signature weaker than Ed25519 is today.
- **`verify` gains a report and an option,** and an operator can see from the report how far the instance is from covered.

## Open questions

- **Q1. ML-DSA-44 or ML-DSA-65.** §1 chooses 44, the set C2SP uses for cosignatures, for a signature of 2,420 bytes. Whether the instance key should take 65 for the wider margin, at 3,309 bytes, given that it signs rarely.
- **Q2. A hash-based half for recovery keys.** Whether a second hybrid, Ed25519 with SLH-DSA, should be defined for recovery keys, which sign a few times in their lives and whose forgery would move a tenant.
- **Q3. Hybrid keys for actors.** Whether an operator may register a hybrid key for a subsidiary whose signatures must stand without the host's word, and what the wasm client then carries.
- **Q4. A numbered signed-note type.** §3 uses signed-note's `0xff` with an identifier of this project's. Whether to ask C2SP for a type for a log's own ML-DSA signature, and move to it by a rotation if one is assigned.
- **Q5. The default for `--classical-until`.** §6 leaves it unset. Whether a release should one day ship a default date, as browsers set dates for retired algorithms.
- **Q6. Federation.** ActivityPub's HTTP Signatures are RSA and outside this project's control; §6 says what a kept one is worth. Whether the Triplespace adapter should refuse a provider whose chain is still classical after a date the reading tenant sets.
- **Q7. The instance's own recovery.** [0081](0081-recovery-keys-and-continuations.md) Q4 asks whether the instance `config` chain should have recovery keys. A hybrid recovery key would also be a way back for an instance that rotated too late.

## References

- [FIPS 204](https://csrc.nist.gov/pubs/fips/204/final), Module-Lattice-Based Digital Signature Standard.
- [FIPS 205](https://csrc.nist.gov/pubs/fips/205/final), Stateless Hash-Based Digital Signature Standard.
- [C2SP signed-note](https://c2sp.org/signed-note), [tlog-checkpoint](https://c2sp.org/tlog-checkpoint), [tlog-cosignature](https://c2sp.org/tlog-cosignature), [tlog-witness](https://c2sp.org/tlog-witness).
- [RFC 8032](https://www.rfc-editor.org/rfc/rfc8032), Ed25519.
- The [`ml-dsa`](https://crates.io/crates/ml-dsa) crate.
