# 0121. One encoding of z-base-32 and key IDs

- **Status:** Accepted
- **Date:** 2026-12-15
- **Author:** James Hare / Claude Opus
- **Uses:** [0006](0006-log-integrity-and-erasure.md), [0015](0015-record-format-and-partition-registry.md)

## Context

01 §3.3 gives identifiers one text form, z-base-32 (Base32z), as [0006](0006-log-integrity-and-erasure.md) §2 decided, and a key ID is the z-base-32 of a public key's SHA-256 ([0015](0015-record-format-and-partition-registry.md) §1). An architecture review found both written twice: `scatter-log` encoded them for the instance keys of the `config` partition, and `scatter-actors` for actors' `scatter:v0/key` records, with the same alphabet and the same test vectors. A key ID is a hash-derived identifier, so two encodings of it sit against crate rule 4 (22 §1.2), one canonical encoding per hashed type, and nothing kept the two from drifting.

Neither crate could take the other's: `scatter-actors` is pure and depended on no crate of the workspace, and `scatter-log` is not pure, holding the file backend. `scatter-normalize`, pure and already shared, pulls in IDNA, URL parsing and ICU case mapping, which `scatter-log` does not otherwise need. Either way a new dependency edge needs an ADR (22 §1.2 rule 7).

### Direction

James's direction, from the design discussion of 2026-12-15, choosing among the review's options: "I think it's fine to proceed with (a)", (a) being an ADR that gives both functions one home in a small pure substrate crate that both crates depend on.

## Decision

### 1. z-base-32 and key IDs are encoded in one place

*Current text: [01](../architecture/01-log-and-records.md) §3.3.*

### 2. Crates (extends 0005 §2)

*Current text: [22](../architecture/22-crates-and-stack.md) §2.1.*

## Consequences

- **A key ID has one encoding.** An instance key and an actor key with the same public key have the same ID, by construction rather than by matching tests.
- **`scatter-log` keeps its names.** `scatter_log::registry::zbase32` and `key_id` are re-exports, so no caller changed; `scatter-actors` no longer exports a `zbase32` of its own.

## References

- [z-base-32](https://philzimmermann.com/docs/human-oriented-base-32-encoding.txt), Zooko O'Whielacronx, 2002.
