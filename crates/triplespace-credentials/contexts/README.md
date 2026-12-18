# Pinned JSON-LD contexts

The contexts a credential registry's credentials name, as local copies (25 §5.1): a context is
part of what a proof covers, so it is never fetched. `src/contexts.rs` compiles them into the
crate. They are other bodies' documents, unchanged, and are not under this crate's licence.

| File | URL | SHA-256 | From |
|---|---|---|---|
| `credentials-v2.json` | `https://www.w3.org/ns/credentials/v2` | `59955ced6697d61e03f2b2556febe5308ab16842846f5b586d7f1f7adec92734` | W3C, under the [W3C Software and Document License](https://www.w3.org/copyright/software-license-2023/) |
| `ob-3.0.3.json` | `https://purl.imsglobal.org/spec/ob/v3p0/context-3.0.3.json` | `3d34f4d4ef1bce691106e63798beb5e7b862ba841423f5ee1e53ab7ddf3bca84` | 1EdTech, part of the Open Badges 3.0 specification; its terms are 1EdTech's (0122 Q7) |

Both were fetched on 2026-12-17. The first is the file the Verifiable Credentials 2.0
specification gives a digest for; a new version of either is a new file under a new URL, never
a change to these.
