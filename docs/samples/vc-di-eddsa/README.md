# `vc-di-eddsa` test vectors

The W3C's test vectors for the `eddsa-rdfc-2022` cryptosuite, from
[`w3c/vc-di-eddsa`](https://github.com/w3c/vc-di-eddsa/tree/main/TestVectors) as of 2026-12-17,
read by `crates/triplespace-credentials/tests/vectors.rs` (25 §5.1). They are the vectors the
specification, [Data Integrity EdDSA Cryptosuites v1.0](https://www.w3.org/TR/vc-di-eddsa/),
prints in its appendix.

**Licence:** the [W3C Software and Document License](https://www.w3.org/copyright/software-license-2023/),
as the repository's `LICENSE.md` states. `contexts/citizenship-v4rc1.json` is from
[`w3c-ccg/citizenship-vocab`](https://github.com/w3c-ccg/citizenship-vocab), under the same
licence. Nothing is altered.

| Path | From | What it is |
|---|---|---|
| `keyPair.json` | `TestVectors/keyPair.json` | The key every vector is signed with; a published test key |
| `unsigned.json`, `alumni/` | `TestVectors/unsigned.json`, `TestVectors/eddsa-rdfc-2022/*` | An alumni credential, its canonical form, the proof options and theirs, the three hashes, the signature and the signed document |
| `employmentAuth.json`, `employment/` | `TestVectors/employmentAuth.json`, `TestVectors/eddsa-rdfc-2022/employ/*` | The same for an employment authorization, whose subject has two types that each bring a context |
| `contexts/examples-v2.json` | `https://www.w3.org/ns/credentials/examples/v2` | The examples context the alumni credential names |
| `contexts/citizenship-v4rc1.json` | `https://w3id.org/citizenship/v4rc1` | The context the employment authorization names |

To fetch them again: each file is at
`https://raw.githubusercontent.com/w3c/vc-di-eddsa/main/` and the path in the second column,
and each context at its URL with `Accept: application/ld+json`.
