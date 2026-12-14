//! The append policy (01 §1.4; 0046 A15): a value the caller passes to every append, which
//! judges each record before it is written.
//!
//! This crate knows partitions by their row (tenant and name) and records by their header
//! and body; what an attestation must say in which partition is the product's rule, so it
//! is passed in, never decided here (22 §1.2 rule 3). A refusal is
//! [`StoreError::Refused`](scatter_log::store::StoreError::Refused), and nothing of that
//! append is written. Restores ([`crate::log::append_slots`]) are not judged: they bring
//! back records a log already accepted, erased parts and all.

use std::future::Future;
use std::pin::Pin;

use scatter_log::body::Body;

/// A boxed future, as an [`AppendPolicy`] returns.
pub type PolicyFuture<'a> = Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>>;

/// What an append is about to write, for an [`AppendPolicy`] to judge.
#[derive(Debug, Clone, Copy)]
pub struct Appending<'a> {
    /// The partition.
    pub partition: u64,
    /// The partition's tenant, for a tenant partition; none for an instance partition.
    pub tenant: Option<&'a str>,
    /// The partition's name: `config`, `local`, `mirror/wikidata`, …
    pub name: &'a str,
    /// The offset the record takes.
    pub offset: u64,
    /// Its payload type.
    pub payload_type: &'a str,
    /// Its key.
    pub key: Option<&'a str>,
    /// Its body.
    pub body: &'a Body,
}

/// Judges each record before an append writes it.
pub trait AppendPolicy: Send + Sync + std::fmt::Debug {
    /// `Ok` to write `appending`; `Err` with the reason to refuse it. `client` is the
    /// appending transaction's, so a policy reads what the transaction has written so far.
    fn check<'a>(
        &'a self,
        client: &'a tokio_postgres::Client,
        appending: Appending<'a>,
    ) -> PolicyFuture<'a>;
}

/// The policy that refuses nothing: for this crate's own tests, and for callers whose
/// records are judged elsewhere.
#[derive(Debug, Clone, Copy, Default)]
pub struct Unchecked;

impl AppendPolicy for Unchecked {
    fn check<'a>(&'a self, _: &'a tokio_postgres::Client, _: Appending<'a>) -> PolicyFuture<'a> {
        Box::pin(async { Ok(()) })
    }
}
