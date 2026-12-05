//! Autoblocks (09 §3.5; 0016 A49): the addresses a blocked account wrote from while its
//! block says `autoblock`, each blocked with it for a while.
//!
//! An address is never written to the log, so an autoblock is a row of
//! `private.autoblock`, keyed by the request's address key (an IPv4 address, or the /64
//! of an IPv6 one, as rate limits key it). Every function here goes through `ops`, so the
//! public API's connection, which may not read `private`, can call it. An autoblock holds
//! only while its account's block does: an unblock, or a reblock without the flag, ends
//! it with nothing written here.

use std::net::IpAddr;
use std::time::SystemTime;

use tokio_postgres::GenericClient;

use crate::AccountsError;
use crate::challenge::address_key;

/// `autoblock.expiry`'s default, in seconds: MediaWiki's `$wgAutoblockExpiry`.
pub const EXPIRY_SECS: u32 = 86_400;

/// An autoblock an address is under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddressBlock {
    /// Its ID, which names it in lists and to lift it.
    pub id: i64,
    /// What it removes; `None` is everything but `read`.
    pub removes: Option<Vec<String>>,
    /// When it lapses, in microseconds since the epoch.
    pub expires: u64,
}

/// An autoblock as a list shows it: never with its address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    /// Its ID.
    pub id: i64,
    /// The blocked account it follows.
    pub actor_key: String,
    /// When it was set, in microseconds since the epoch.
    pub created: u64,
    /// When it lapses.
    pub expires: u64,
}

fn micros(t: SystemTime) -> u64 {
    t.duration_since(SystemTime::UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_micros()).ok())
        .unwrap_or(0)
}

/// Notes that an account wrote from an address. Where its block in force says
/// `autoblock`, the address is blocked for `ttl_secs` from now, or until the block lapses
/// if that is sooner; otherwise nothing is kept.
///
/// # Errors
///
/// A database failure.
pub async fn note<C: GenericClient>(
    client: &C,
    tenant: &str,
    actor_key: &str,
    address: IpAddr,
    ttl_secs: u32,
) -> Result<(), AccountsError> {
    client
        .execute(
            "SELECT ops.autoblock_note($1, $2, $3, $4)",
            &[
                &tenant,
                &actor_key,
                &address_key(Some(address)),
                &i32::try_from(ttl_secs).unwrap_or(i32::MAX),
            ],
        )
        .await?;
    Ok(())
}

/// The autoblocks an address is under on a tenant, for a caller other than the blocked
/// account itself (`actor_key` is the caller's, `None` for an anonymous one).
///
/// # Errors
///
/// A database failure.
pub async fn of_address<C: GenericClient>(
    client: &C,
    tenant: &str,
    address: IpAddr,
    actor_key: Option<&str>,
) -> Result<Vec<AddressBlock>, AccountsError> {
    let rows = client
        .query(
            "SELECT id, removes, expires FROM ops.autoblock_for($1, $2, $3)",
            &[&tenant, &address_key(Some(address)), &actor_key],
        )
        .await?;
    Ok(rows
        .iter()
        .map(|r| AddressBlock {
            id: r.get(0),
            removes: r.get(1),
            expires: micros(r.get(2)),
        })
        .collect())
}

/// The autoblocks in force on a tenant, newest first.
///
/// # Errors
///
/// A database failure.
pub async fn list<C: GenericClient>(
    client: &C,
    tenant: &str,
) -> Result<Vec<Listed>, AccountsError> {
    let rows = client
        .query(
            "SELECT id, actor_key, created, expires FROM ops.autoblock_list($1)",
            &[&tenant],
        )
        .await?;
    Ok(rows
        .iter()
        .map(|r| Listed {
            id: r.get(0),
            actor_key: r.get(1),
            created: micros(r.get(2)),
            expires: micros(r.get(3)),
        })
        .collect())
}

/// Lifts one autoblock; whether there was one.
///
/// # Errors
///
/// A database failure.
pub async fn lift<C: GenericClient>(
    client: &C,
    tenant: &str,
    id: i64,
) -> Result<bool, AccountsError> {
    Ok(client
        .query_one("SELECT ops.autoblock_lift($1, $2)", &[&tenant, &id])
        .await?
        .get(0))
}
