# 0124. Hybrid sealing: what is encrypted to a public key stays closed to a quantum computer

- **Status:** Proposed
- **Date:** 2026-12-19
- **Author:** James Hare / Claude Fable
- **Uses:** [0005](0005-crate-organization.md), [0027](0027-preferences-and-portability.md), [0033](0033-backend-stack.md), [0103](0103-export-transfer-and-backup.md)

## Context

A review on 2026-12-19 of how Triplespace stands against a quantum computer found that no ADR, chapter or registry file mentioned the subject, and sorted what the design uses into three groups. The symmetric parts are not at risk: SHA-256 throughout the log, XChaCha20-Poly1305 for secrets at rest and for a backup's data, Argon2id for passwords. The signatures (Ed25519 for the key chain, checkpoints and attestations) can be forged only once such a computer exists, so they need replacing before then, not now; [0125](0125-hybrid-signatures.md) is about them. One thing is exposed already.

A backup's `private` schema is encrypted under a data key, and that key is sealed to each key of the backup key set by an ephemeral X25519 agreement ([0103](0103-export-transfer-and-backup.md) A5). A sealed backup is made to be copied and kept, by the operator and by whoever holds a copy for them. Anyone who takes a copy today can keep it and open it when X25519 falls: the exposure is fixed at the moment the backup is written, and nothing done afterwards withdraws it. The Shamir split does not help, since every share is sealed the same way. A transfer's sealing, and the private extract inside it, were about to take the same shape: [0027](0027-preferences-and-portability.md) Q1 proposed `age` with X25519 recipients, and nothing of it is built.

The remedy is well established by now. ML-KEM is standardized as FIPS 203, and pairing ML-KEM-768 with X25519 so that both must be broken is what TLS (X25519MLKEM768), `age` since 1.3 (`mlkem768x25519`) and X-Wing do. `rustls` with `aws-lc-rs`, as the workspace locks it, already offers the hybrid group first.

### Direction

James's direction, in the session of 2026-12-19, after the review:

- **"Work on one or more ADRs that address Triplespace's vulnerabilities in the face of post-quantum."**

And his choices the same day, among the options put to him: two ADRs, a small one for sealing that can be built at once and a second for signatures, rather than one ADR for both; and for the sealing, to extend the construction 0103 built by adding ML-KEM-768 beside the X25519 agreement, as a new kind of key, with X25519-only keys still readable, and to settle 0027 Q1 by using that one sealing for the private extract, rather than adopting `age`'s hybrid recipient or leaving Q1 open.

## Decision

### 1. Sealing to a key is hybrid (amends 0103 §4)

*Current text: [01](../architecture/01-log-and-records.md) §8.2, §8.6.*

### 2. A backup key set resists when fewer than `k` of its keys are classical (extends 0103 §4)

*Current text: [01](../architecture/01-log-and-records.md) §8.2.*

### 3. A transfer and its private extract are sealed the same way (settles 0027 Q1; extends 0027 §4; extends 0103 §3)

*Current text: [07](../architecture/07-actors-and-accounts.md) §8.5; [08](../architecture/08-tenants-and-instances.md) §6.2.*

### 4. The stack (amends 0033 §6)

*Current text: [22](../architecture/22-crates-and-stack.md) §4.4.*

### 5. Crates (extends 0005 §2)

*Current text: [22](../architecture/22-crates-and-stack.md) §2.1.*

## Alternatives considered

- **`age`'s `mlkem768x25519` recipient,** for backups and transfers alike. Standard tools could then open a share or an extract. It would replace a sealing that is built and tested with a second format, and its construction rests on HPKE drafts that were still changing when this was written. Put to James and not chosen.
- **ML-KEM alone.** Simpler, and what a hybrid becomes if X25519 falls. ML-KEM has had a few years of scrutiny where X25519 has had twenty, and the hybrid costs one agreement and 32 bytes.
- **Leaving X25519 and re-sealing later.** Re-sealing protects only copies made afterwards. Every backup written in the meantime stays openable, which is the whole exposure.
- **Refusing classical keys outright.** Sets that are registered hold them, and an operator may have a holder who cannot make a new key this week. A refusal that the owner may waive, and a set that says whether it resists, keep the default safe without stranding anyone (§2).
- **A threshold counted only over hybrid keys.** It would let a mixed set resist with fewer hybrid keys, at the price of two thresholds in one record. Counting the classical keys against `k` says the same thing with the record unchanged.

## Consequences

- **A backup made under a hybrid set stays closed to someone who records it now and has a quantum computer later.** This is the only exposure in the design that grows with every day it is left.
- **Backups already made are not rescued.** A copy sealed to X25519 keys that has left the operator's custody is to be treated as readable one day. Re-sealing and destroying the old sealed shares protects what the operator still controls.
- **A share grows by about 1.1 kB,** the ML-KEM ciphertext, and a hybrid public key is 1,216 bytes where an X25519 key is 32. Neither matters beside a backup.
- **Holders make new keys.** A hybrid key is a new key pair; a holder's X25519 key cannot be upgraded. The secret half is 96 bytes, still short enough to keep on paper as text.
- **One sealing serves backups, transfers and the private extract,** and `age` does not enter the stack.
- **The proxy in front of an instance is the operator's.** The instance's own connections prefer the hybrid TLS group (§4); the key exchange a browser gets is whatever the reverse proxy or CDN offers, which the deployment guides should say.
- **`ml-kem` joins the stack** as a young pure-Rust crate. A flaw in it leaves what is sealed protected by X25519, as it is today.

## Open questions

- **Q1. When a classical set stops being accepted.** §2 refuses a new set that does not resist unless the owner waives it, and leaves a registered one in force. Whether a later release should refuse to make a backup under such a set, as `age` plans to stop encrypting to its classical keys.
- **Q2. An audit of `ml-kem`.** Whether to wait for an audited release before the hybrid kind is the default, or to prefer `aws-lc-rs`'s ML-KEM outside the crates that must build for wasm.
- **Q3. Re-sealing in the restore drill.** Whether `triplespace backup-key reseal` should be offered a whole directory of backups at once, so that moving to a hybrid set is one act.

## References

- [FIPS 203](https://csrc.nist.gov/pubs/fips/203/final), Module-Lattice-Based Key-Encapsulation Mechanism Standard.
- [X-Wing](https://datatracker.ietf.org/doc/draft-connolly-cfrg-xwing-kem/), the hybrid of ML-KEM-768 and X25519.
- [age](https://c2sp.org/age), whose `mlkem768x25519` recipient is the same pairing.
- [RFC 5869](https://www.rfc-editor.org/rfc/rfc5869), HKDF.
- The [`ml-kem`](https://crates.io/crates/ml-kem) crate.
