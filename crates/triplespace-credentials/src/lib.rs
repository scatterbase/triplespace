//! Credential registries (0122 §10, §15; 25 §5): the Open Badges 3.0 mapping of a
//! registry's awards and achievements, a credential's canonical form and its
//! `eddsa-rdfc-2022` Data Integrity proof over pinned contexts, Bitstring Status Lists,
//! and `Multikey` verification methods.
//!
//! - [`badge`]: an award as an `OpenBadgeCredential`, an achievement as an
//!   `Achievement`, and the IRIs of what a registry serves;
//! - [`status`]: an award's place in a Bitstring Status List, and the list as a
//!   credential;
//! - [`issue`]: a credential request, the checks an issuer makes and what it does next;
//! - [`contexts`]: the JSON-LD contexts a credential may name, as pinned copies;
//! - [`canon`]: a document's canonical form, RDFC-1.0 over its expansion;
//! - [`proof`]: making and checking an `eddsa-rdfc-2022` proof;
//! - [`multibase`]: base58btc, and an Ed25519 public key as a `Multikey`;
//! - [`serve`]: a stored credential or status list, checked as the document of the route
//!   that serves it (0128 §2).
//!
//! Reading the roles from an award's statements, signing with an issuer's key and
//! listing an issuer's verification methods on its profile belong to the issuer and the
//! server, which are not built.

pub mod badge;
pub mod canon;
pub mod contexts;
pub mod issue;
pub mod multibase;
pub mod proof;
pub mod serve;
pub mod status;

pub use badge::{Achievement, Award, NotAnItem, Registry, achievement, credential};
pub use canon::{CanonError, canonical};
pub use contexts::Contexts;
pub use multibase::{MultibaseError, multikey, public_key, public_key_multibase};
pub use proof::{CRYPTOSUITE, ProofError, ProofOptions, sign, verify};
pub use serve::{Check, Refused, ServedCredential, ServedStatusList, proof_key_ids};
pub use status::{LIST_SIZE, Position, StatusError, StatusList};
