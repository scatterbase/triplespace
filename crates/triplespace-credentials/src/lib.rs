//! Credential registries (0122 §10, §15; 25 §5): a credential's canonical form, its
//! `eddsa-rdfc-2022` Data Integrity proof over pinned contexts, and `Multikey`
//! verification methods.
//!
//! - [`contexts`]: the JSON-LD contexts a credential may name, as pinned copies;
//! - [`canon`]: a document's canonical form, RDFC-1.0 over its expansion;
//! - [`proof`]: making and checking an `eddsa-rdfc-2022` proof;
//! - [`multibase`]: base58btc, and an Ed25519 public key as a `Multikey`.
//!
//! The Open Badges mapping from a registry's role properties and the Bitstring Status
//! Lists are not here yet.

pub mod canon;
pub mod contexts;
pub mod multibase;
pub mod proof;

pub use canon::{CanonError, canonical};
pub use contexts::Contexts;
pub use multibase::{MultibaseError, multikey, public_key, public_key_multibase};
pub use proof::{CRYPTOSUITE, ProofError, ProofOptions, sign, verify};
