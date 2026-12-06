//! Blocks on IP addresses and ranges, set by hand (09 §3.5; 0016 §3, A50).
//!
//! An address is never written to the log, so a block on one is a row of
//! `private.ip_block`: the range, what it removes, who set it, why and until when. It
//! applies to anonymous requests from the range, and where it is not `anon_only`, to
//! requests made logged in as well. A block is a tenant's, or the farm's ([`FARM`]),
//! which applies on every tenant (0028 §4). Every function here goes through `ops`, so
//! the public API's connection, which may not read `private`, can call it.

use std::net::IpAddr;
use std::time::{Duration, SystemTime};

use tokio_postgres::GenericClient;

use crate::AccountsError;

/// The widest ranges a block may name: MediaWiki's `$wgBlockCIDRLimit`.
pub const WIDEST_V4: u8 = 16;
/// The widest IPv6 range.
pub const WIDEST_V6: u8 = 19;

/// The `tenant` of a farm-wide block: no tenant's slug is empty.
pub const FARM: &str = "";

/// An address or a CIDR range, as a block names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Range {
    addr: IpAddr,
    prefix: u8,
}

/// Why a string names no range a block may take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangeError {
    /// Not an address or a CIDR range.
    NotAnAddress,
    /// A range wider than [`WIDEST_V4`] or [`WIDEST_V6`].
    TooWide,
}

impl Range {
    /// Parses `198.51.100.7`, `198.51.100.0/24`, `2001:db8::/32`. `Err(NotAnAddress)`
    /// for anything else, a user name among them.
    ///
    /// # Errors
    ///
    /// A [`RangeError`].
    pub fn parse(s: &str) -> Result<Self, RangeError> {
        let s = s.trim();
        let (addr, prefix) = match s.split_once('/') {
            Some((a, p)) => (a, Some(p)),
            None => (s, None),
        };
        let addr: IpAddr = addr.parse().map_err(|_| RangeError::NotAnAddress)?;
        let addr = addr.to_canonical();
        let (max, widest) = if addr.is_ipv4() {
            (32, WIDEST_V4)
        } else {
            (128, WIDEST_V6)
        };
        let prefix = match prefix {
            None => max,
            Some(p) => p
                .parse::<u8>()
                .ok()
                .filter(|p| *p <= max)
                .ok_or(RangeError::NotAnAddress)?,
        };
        if prefix < widest {
            return Err(RangeError::TooWide);
        }
        Ok(Self { addr, prefix })
    }

    /// As Postgres reads it: `198.51.100.7/32`.
    #[must_use]
    pub fn sql(&self) -> String {
        format!("{}/{}", self.addr, self.prefix)
    }
}

/// A range as a list shows it: one address without its `/32` or `/128`.
#[must_use]
pub fn shown(range: &str) -> String {
    match range.rsplit_once('/') {
        Some((addr, "32")) if !addr.contains(':') => addr.to_string(),
        Some((addr, "128")) => addr.to_string(),
        _ => range.to_string(),
    }
}

/// A block an address is under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Held {
    /// Its ID.
    pub id: i64,
    /// What it removes; `None` is everything but `read`.
    pub removes: Option<Vec<String>>,
    /// When it lapses, in microseconds since the epoch; `None` is never.
    pub expires: Option<u64>,
    /// Why it was set.
    pub reason: String,
    /// Whether it leaves requests made logged in alone.
    pub anon_only: bool,
    /// Whether it is the farm's, not the tenant's.
    pub farm: bool,
}

/// A block as a list shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    /// Its ID.
    pub id: i64,
    /// The address or range.
    pub range: String,
    /// What it removes; `None` is everything but `read`.
    pub removes: Option<Vec<String>>,
    /// Who set it.
    pub by: String,
    /// Why.
    pub reason: String,
    /// When it was set, in microseconds since the epoch.
    pub created: u64,
    /// When it lapses.
    pub expires: Option<u64>,
    /// Whether it leaves requests made logged in alone.
    pub anon_only: bool,
}

fn micros(t: SystemTime) -> u64 {
    t.duration_since(SystemTime::UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_micros()).ok())
        .unwrap_or(0)
}

/// Sets a block on a range, or with `replace` replaces the one in force. `None` where
/// the range is blocked already and `replace` is false. `tenant` is a tenant or [`FARM`].
///
/// # Errors
///
/// A database failure.
#[allow(clippy::too_many_arguments)]
pub async fn set<C: GenericClient>(
    client: &C,
    tenant: &str,
    range: &Range,
    removes: Option<&[String]>,
    by: &str,
    reason: &str,
    expires: Option<u64>,
    replace: bool,
    anon_only: bool,
) -> Result<Option<i64>, AccountsError> {
    let expires = expires.map(|t| SystemTime::UNIX_EPOCH + Duration::from_micros(t));
    Ok(client
        .query_one(
            "SELECT ops.ip_block_set($1, $2, $3, $4, $5, $6, $7, $8)",
            &[
                &tenant,
                &range.sql(),
                &removes,
                &by,
                &reason,
                &expires,
                &replace,
                &anon_only,
            ],
        )
        .await?
        .get(0))
}

/// The blocks in force that hold an address, the tenant's and the farm's: the tenant's
/// first, and of each the narrowest range first.
///
/// # Errors
///
/// A database failure.
pub async fn of_address<C: GenericClient>(
    client: &C,
    tenant: &str,
    address: IpAddr,
) -> Result<Vec<Held>, AccountsError> {
    let rows = client
        .query(
            "SELECT id, removes, expires, reason, anon_only, farm FROM ops.ip_block_for($1, $2)",
            &[&tenant, &address.to_canonical().to_string()],
        )
        .await?;
    Ok(rows
        .iter()
        .map(|r| Held {
            id: r.get(0),
            removes: r.get(1),
            expires: r.get::<_, Option<SystemTime>>(2).map(micros),
            reason: r.get(3),
            anon_only: r.get(4),
            farm: r.get(5),
        })
        .collect())
}

/// The blocks in force on a tenant, or the farm's for [`FARM`], newest first; with
/// `holding`, only those whose range holds that address or range.
///
/// # Errors
///
/// A database failure.
pub async fn list<C: GenericClient>(
    client: &C,
    tenant: &str,
    holding: Option<&Range>,
) -> Result<Vec<Listed>, AccountsError> {
    let rows = client
        .query(
            "SELECT id, range, removes, by_actor, reason, created, expires, anon_only
             FROM ops.ip_block_list($1, $2)",
            &[&tenant, &holding.map(Range::sql)],
        )
        .await?;
    Ok(rows
        .iter()
        .map(|r| Listed {
            id: r.get(0),
            range: shown(&r.get::<_, String>(1)),
            removes: r.get(2),
            by: r.get(3),
            reason: r.get(4),
            created: micros(r.get(5)),
            expires: r.get::<_, Option<SystemTime>>(6).map(micros),
            anon_only: r.get(7),
        })
        .collect())
}

/// Lifts the block on a range; whether there was one.
///
/// # Errors
///
/// A database failure.
pub async fn lift<C: GenericClient>(
    client: &C,
    tenant: &str,
    range: &Range,
) -> Result<bool, AccountsError> {
    Ok(client
        .query_one(
            "SELECT ops.ip_block_lift($1, $2, NULL)",
            &[&tenant, &range.sql()],
        )
        .await?
        .get(0))
}

/// Lifts the block of an ID; whether there was one.
///
/// # Errors
///
/// A database failure.
pub async fn lift_id<C: GenericClient>(
    client: &C,
    tenant: &str,
    id: i64,
) -> Result<bool, AccountsError> {
    Ok(client
        .query_one("SELECT ops.ip_block_lift($1, NULL, $2)", &[&tenant, &id])
        .await?
        .get(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 09 §3.5: an address or a range no wider than MediaWiki's limits; a name is not one.
    #[test]
    fn ranges_parse_within_the_limits() {
        assert_eq!(
            Range::parse("198.51.100.7").unwrap().sql(),
            "198.51.100.7/32"
        );
        assert_eq!(
            Range::parse(" 198.51.100.0/24 ").unwrap().sql(),
            "198.51.100.0/24"
        );
        assert_eq!(
            Range::parse("2001:db8::1").unwrap().sql(),
            "2001:db8::1/128"
        );
        assert_eq!(
            Range::parse("::ffff:198.51.100.7").unwrap().sql(),
            "198.51.100.7/32"
        );
        assert_eq!(Range::parse("10.0.0.0/8"), Err(RangeError::TooWide));
        assert_eq!(Range::parse("2001:db8::/16"), Err(RangeError::TooWide));
        assert_eq!(Range::parse("Mallory"), Err(RangeError::NotAnAddress));
        assert_eq!(Range::parse("10.0.0.0/33"), Err(RangeError::NotAnAddress));
        assert_eq!(shown("198.51.100.7/32"), "198.51.100.7");
        assert_eq!(shown("198.51.100.0/24"), "198.51.100.0/24");
        assert_eq!(shown("2001:db8::1/128"), "2001:db8::1");
    }
}
