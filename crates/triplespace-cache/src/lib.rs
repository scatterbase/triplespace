//! The cache layers of a Triplespace instance (0014; 0119). This crate holds L1, the
//! shared cache in Valkey: how the server reaches it, what it does when it is configured
//! and does not answer, how keys are laid out and values stored, and the cache epoch
//! every key begins with.
//!
//! - [`settings`]: `cache.valkey_url`, `cache.valkey_password_file`,
//!   `cache.valkey_ca_file` and `cache.valkey_timeout`, and the checks the server makes
//!   of them before it starts (0119 §1; 03 §9.2);
//! - [`L1`]: the handle, which treats a Valkey that does not answer as one that is
//!   absent: a read is a miss, a write is dropped, and calls fail at once while it is
//!   marked down (0119 §2; 03 §9.8);
//! - [`key`]: `c{epoch}:{tenant}:{key}` (0119 §6; 03 §9.4);
//! - [`value`]: a one-byte format and a body, compressed with zstd over 1 KiB (0119 §6);
//! - [`epoch`]: the instance-wide cache epoch in `ops.cache_epoch`, which a projection
//!   rebuild bumps (03 §9.4).
//!
//! - [`state`]: the counters, short-lived marks and external-login flows of 03 §12.3
//!   and §4.16, which are not caches.
//!
//! The keys themselves (03 §12.1) and the purge queue's consumer (03 §9.6 step 2) are
//! built on [`L1`] by later changes. L0 stays in `triplespace-api-action` for now.

#![forbid(unsafe_code)]

pub mod epoch;
pub mod key;
pub mod settings;
pub mod state;
mod valkey;
pub mod value;

pub use settings::{Settings, SettingsError};
pub use valkey::{L1, Status, Unavailable};
