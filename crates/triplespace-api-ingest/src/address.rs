//! The uses of a tenant's address (08 §1.1; 0111 A6). An address is a tenant's slug and its
//! host, and each is used once: a tenant that has been erased leaves both taken, unless the
//! request for a new tenant **declares a new use**, naming the `tenant/erase` records that
//! ended the uses before it. Shared by the routes and commands that file a request, which
//! find what a declaration names, by the provisioner, which checks it, and by what makes a
//! partition for a tenant later, which names it by the tenant's use of its host ([`holder`]).
//!
//! What was used is read from every `tenant:` record the instance `config` ever had. The
//! registry holds only the last of each slug, so a slug taken again hides the host its
//! earlier tenant had. A tenant is its issuer code, which is derived from its founding
//! record (08 §1.2): two records of one slug with two codes are two uses of it.

use std::collections::BTreeSet;

use scatter_log::header::CONFIG_PARTITION;
use tokio_postgres::GenericClient;
use triplespace_projections::common::PAYLOAD_LOGEVENT;
use triplespace_projections::tenants::TenantEntry;

use crate::tenant_requests::{instance_log, json_of, key};

/// The refusal of a request for an address that a tenant erased since has used, and whose
/// new use the request does not declare.
pub const USED: &str = "ts-address-used";

/// The host of a base URL, lower-cased, with any port but the scheme's own: what two bases
/// are compared by, beside the host their origins have ([`same_host`]). A trailing dot is
/// kept, as the server keeps it when it looks for the tenant a request is for.
#[must_use]
pub fn host_of(base: &str) -> Option<String> {
    url::Url::parse(base).ok().and_then(|u| {
        u.host_str().map(|h| match u.port() {
            Some(p) => format!("{}:{p}", h.to_ascii_lowercase()),
            None => h.to_ascii_lowercase(),
        })
    })
}

/// A base's host, as it is compared with another's.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Host {
    /// As [`host_of`] has it, which takes `https://a.example:443` and `http://a.example` for
    /// one host.
    name: String,
    /// As the origins of the logs made under the base have it (01 §4.2), which take
    /// `https://a.example:443` and `http://a.example:443` for one; in lower case, or two
    /// origins could differ in that alone.
    in_origins: String,
}

impl Host {
    fn of(base: &str) -> Option<Self> {
        Some(Self {
            name: host_of(base)?,
            in_origins: scatter_integrity::checkpoint::host_of(base).to_ascii_lowercase(),
        })
    }

    fn is(&self, other: &Self) -> bool {
        self.name == other.name || self.in_origins == other.in_origins
    }
}

/// Whether two bases have one host (08 §1.1): as [`host_of`] has it, or as the origins of
/// their logs do, so that no two tenants can sign under one name.
#[must_use]
pub fn same_host(a: &str, b: &str) -> bool {
    match (Host::of(a), Host::of(b)) {
        (Some(a), Some(b)) => a.is(&b),
        _ => false,
    }
}

/// The `tenant/erase` record that ended a use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Erasure {
    /// Its offset in the instance `log`, by which a declaration names it.
    pub offset: u64,
    /// When, microseconds since the epoch.
    pub time: u64,
}

/// One use of a slug and a host: a tenant that has, or had, them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Use {
    /// The tenant's slug.
    pub slug: String,
    /// Its base.
    pub base: String,
    /// Its issuer code, which no other tenant has.
    pub issuer: String,
    /// Which use of the base's host it is, 1 for the first: what its record says, and for
    /// one that says nothing, which every record did before uses were counted, one more
    /// than the highest of the uses before it.
    pub number: u64,
    /// What ended it: `None` for a tenant that has not been erased.
    pub erased: Option<Erasure>,
}

/// A use as the `tenant:` records have it, its erasure not yet looked up.
struct Recorded {
    last: Use,
    host: Host,
    /// When the tenant was erased, where its last record says that it is: microseconds since
    /// the epoch.
    erased: Option<u64>,
    /// The offset of the deletion request that an erased tenant's last record names, which
    /// its `tenant/erase` record has for its target.
    deletion: Option<u64>,
}

/// The uses the `tenant:` records of the instance `config` tell of, oldest first: `records`
/// is each record's slug, its content and when it was appended, in the order of the log.
fn recorded(records: impl IntoIterator<Item = (String, serde_json::Value, u64)>) -> Vec<Recorded> {
    let mut uses: Vec<Recorded> = Vec::new();
    for (slug, config, at) in records {
        let Some(t) = TenantEntry::from_config(slug, &config) else {
            continue;
        };
        let Some(host) = Host::of(&t.base) else {
            continue;
        };
        if !uses
            .iter()
            .any(|u| u.last.issuer == t.issuer && u.host == host)
        {
            let before = uses
                .iter()
                .filter(|u| u.last.issuer != t.issuer && u.host.is(&host))
                .map(|u| u.last.number)
                .max();
            uses.push(Recorded {
                last: Use {
                    slug: t.slug.clone(),
                    base: t.base.clone(),
                    issuer: t.issuer.clone(),
                    number: t.host_use.max(before.map_or(1, |n| n + 1)),
                    erased: None,
                },
                host,
                erased: None,
                deletion: None,
            });
        }
        let erased = (t.status == "erased").then_some(at);
        let deletion = erased.and(config.get("request").and_then(serde_json::Value::as_u64));
        for u in uses.iter_mut().filter(|u| u.last.issuer == t.issuer) {
            u.erased = erased;
            u.deletion = deletion;
        }
    }
    uses
}

/// Every use the log tells of, so that what is asked of them is current however far the
/// projections are behind.
async fn uses<C: GenericClient>(client: &C) -> Result<Vec<Recorded>, String> {
    let rows =
        scatter_log_postgres::reads::by_key_prefix(client.client(), CONFIG_PARTITION, "tenant:")
            .await
            .map_err(|e| e.to_string())?;
    let mut records = Vec::with_capacity(rows.len());
    for (_, record, _) in &rows {
        let slug = record
            .header()
            .key
            .as_deref()
            .and_then(|k| k.strip_prefix("tenant:"));
        if let (Some(slug), Some(content)) = (slug, json_of(record)?) {
            records.push((slug.to_owned(), content, record.header().appended_at));
        }
    }
    Ok(recorded(records))
}

/// The tenant that has `slug` now, with its base and which use of its host it is: what a
/// partition made for it is named by for good (01 §4.2; 0006 A84). `None` where no tenant
/// was ever registered under the slug, or the last one is erased, or the log has lost the
/// record of the one that has the slug's partitions ([`occupant`]).
///
/// # Errors
///
/// The database's, or an undecodable record.
pub async fn holder<C: GenericClient>(client: &C, slug: &str) -> Result<Option<Use>, String> {
    let latest = uses(client)
        .await?
        .into_iter()
        .rev()
        .find(|u| u.last.slug == slug);
    let Some(latest) = latest.filter(|u| u.erased.is_none()).map(|u| u.last) else {
        return Ok(None);
    };
    let occupant = occupant(client, slug).await?;
    Ok(occupant
        .is_none_or(|issuer| issuer == latest.issuer)
        .then_some(latest))
}

/// The issuer code of the tenant whose partitions the log has under `slug`, from its founding
/// record (08 §1.2): who has the slug, whatever the `tenant:` records say that are left.
/// Where the log has lost the later of them, the newest may be another tenant's, which had
/// the slug before and is erased. `None` where the slug has no `config` partition, or that
/// has lost its founding record.
///
/// # Errors
///
/// The database's.
pub async fn occupant<C: GenericClient>(client: &C, slug: &str) -> Result<Option<String>, String> {
    let config = scatter_log_postgres::registry::find(client.client(), Some(slug), "config")
        .await
        .map_err(|e| e.to_string())?;
    let Some(config) = config else {
        return Ok(None);
    };
    let founding = scatter_log_postgres::reads::leaf_at(client.client(), config.partition, 0)
        .await
        .map_err(|e| e.to_string())?;
    Ok(founding.map(|leaf| scatter_actors::issuer::derived_code(&leaf)))
}

/// The uses of the tenants that were erased at `since` or later, in microseconds since the
/// epoch, one for each host a tenant had; which record ended each is not looked up. No tenant
/// that lives has one of their issuer codes (08 §1.2), and another may have one of their slugs.
///
/// # Errors
///
/// The database's, or an undecodable record.
pub async fn erased<C: GenericClient>(client: &C, since: u64) -> Result<Vec<Use>, String> {
    Ok(uses(client)
        .await?
        .into_iter()
        .filter(|u| u.erased.is_some_and(|at| at >= since))
        .map(|u| u.last)
        .collect())
}

/// What an address a new tenant asks for was used by before: the latest tenant with the
/// slug, and the latest with the host, which may be one tenant.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Earlier {
    /// The latest use of the slug.
    pub slug: Option<Use>,
    /// The latest use of the host as [`host_of`] has it, and the latest of it as origins
    /// have it where that is another ([`same_host`]).
    pub hosts: Vec<Use>,
}

impl Earlier {
    /// What `slug` and the host of `base` were used by, read from the log.
    ///
    /// # Errors
    ///
    /// The database's, or an undecodable record.
    pub async fn read<C: GenericClient>(
        client: &C,
        slug: &str,
        base: &str,
    ) -> Result<Self, String> {
        let uses = uses(client).await?;
        let mut earlier = Self::default();
        if let Some(of_slug) = uses.iter().rev().find(|u| u.last.slug == slug) {
            earlier.slug = Some(ended(client, of_slug).await?);
        }
        for of_host in latest_of_host(&uses, base) {
            earlier.hosts.push(ended(client, of_host).await?);
        }
        Ok(earlier)
    }

    /// Whether neither was used before.
    #[must_use]
    pub fn is_none(&self) -> bool {
        self.slug.is_none() && self.hosts.is_empty()
    }

    /// Which use of the host a tenant made there now is. A use has a higher number than
    /// every one before it that [`same_host`] finds on its host, so the latest have the
    /// highest.
    #[must_use]
    pub fn next(&self) -> u64 {
        self.hosts.iter().map(|u| u.number).max().unwrap_or(0) + 1
    }

    /// The uses, one where the slug and the host were one tenant's.
    fn uses(&self) -> impl Iterator<Item = &Use> {
        let all = || self.slug.iter().chain(&self.hosts);
        all()
            .enumerate()
            .filter(move |(i, u)| all().take(*i).all(|before| before.issuer != u.issuer))
            .map(|(_, u)| u)
    }

    /// The erasures that ended them: what a declaration of a new use names. None of a use
    /// that has not ended.
    #[must_use]
    pub fn erasures(&self) -> BTreeSet<u64> {
        self.uses()
            .filter_map(|u| u.erased.map(|e| e.offset))
            .collect()
    }

    /// The slugs of the tenants that had the slug or the host, by which a proxy may still
    /// hold what they answered.
    #[must_use]
    pub fn slugs(&self) -> BTreeSet<&str> {
        self.uses().map(|u| u.slug.as_str()).collect()
    }

    /// Who used what, as the refusal says it.
    #[must_use]
    pub fn describe(&self) -> String {
        let used: Vec<String> = self
            .uses()
            .enumerate()
            .map(|(i, u)| {
                let slug = self.slug.iter().filter(|s| s.issuer == u.issuer);
                let host = self.hosts.iter().find(|h| h.issuer == u.issuer);
                let had: Vec<String> =
                    slug.map(|s| format!("the slug `{}`", s.slug))
                        .chain(host.map(|h| {
                            format!("the host `{}`", host_of(&h.base).unwrap_or_default())
                        }))
                        .collect();
                let were = match (i, had.len()) {
                    (0, 1) => " was used",
                    (0, _) => " were used",
                    _ => "",
                };
                let when = u.erased.map_or_else(
                    || "which has not been erased".to_string(),
                    |e| format!("erased on {} (record {})", date(e.time), e.offset),
                );
                format!(
                    "{}{were} by the wiki `{}` at {}, {when}",
                    had.join(" and "),
                    u.slug,
                    u.base
                )
            })
            .collect();
        if used.is_empty() {
            return "neither the slug nor the host was used before".to_string();
        }
        used.join(", and ")
    }

    /// Why a request for this address is refused, where it is: its code and its comment.
    /// `declared` is what the request names as the erasures that ended the earlier uses,
    /// `None` where it declares no new use. It has to name exactly those that ended the
    /// latest use of the slug and of the host, so that a declaration written for one
    /// erasure does not cover a later one.
    ///
    /// # Errors
    ///
    /// The refusal.
    pub fn check(&self, declared: Option<&[u64]>) -> Result<(), (&'static str, String)> {
        match declared {
            None if self.is_none() => Ok(()),
            None => Err((
                USED,
                format!(
                    "{}. An address is used once, unless the request declares a new use of it",
                    self.describe()
                ),
            )),
            Some(_) if self.is_none() => Err((
                "ts-tenant-invalid",
                format!(
                    "the request declares a new use of an address, but {}",
                    self.describe()
                ),
            )),
            Some(named) => {
                let named: BTreeSet<u64> = named.iter().copied().collect();
                if self.uses().all(|u| u.erased.is_some()) && named == self.erasures() {
                    return Ok(());
                }
                Err((
                    USED,
                    format!(
                        "{}. The request declares a new use after {}, which is not what ended \
                         the latest use",
                        self.describe(),
                        records(&named)
                    ),
                ))
            }
        }
    }
}

/// `records 3, 5` of the instance `log`, as a comment names them.
fn records(offsets: &BTreeSet<u64>) -> String {
    let list: Vec<String> = offsets.iter().map(u64::to_string).collect();
    match list.as_slice() {
        [] => "no erasure".to_string(),
        [one] => format!("the erasure in record {one}"),
        many => format!("the erasures in records {}", many.join(", ")),
    }
}

/// The day of a time in microseconds since the epoch, `2027-01-01`.
fn date(micros: u64) -> String {
    i64::try_from(micros)
        .ok()
        .and_then(|t| jiff::Timestamp::from_microsecond(t).ok())
        .map(|t| t.strftime("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

/// The `tenant/erase` records of a slug in the instance `log`, oldest first, each with the
/// offset of the deletion request it carried out.
///
/// # Errors
///
/// The database's, or an undecodable record.
pub(crate) async fn erasures_of<C: GenericClient>(
    client: &C,
    partition: u64,
    slug: &str,
) -> Result<Vec<(Erasure, Option<u64>)>, String> {
    let rows = scatter_log_postgres::log::read_by_key(client.client(), partition, &key(slug))
        .await
        .map_err(|e| e.to_string())?;
    let mut erasures = Vec::new();
    for (offset, record) in rows {
        if record.header().payload_type != PAYLOAD_LOGEVENT {
            continue;
        }
        let Some(event) = json_of(&record)? else {
            continue;
        };
        let is = |k: &str, v: &str| event.get(k).and_then(serde_json::Value::as_str) == Some(v);
        if is("type", "tenant") && is("action", "erase") {
            erasures.push((
                Erasure {
                    offset,
                    time: event
                        .get("time")
                        .and_then(serde_json::Value::as_u64)
                        .unwrap_or(0),
                },
                event
                    .pointer("/target/offset")
                    .and_then(serde_json::Value::as_u64),
            ));
        }
    }
    Ok(erasures)
}

/// The latest of `uses` on the host of `base` as [`host_of`] has it, and the latest on it as
/// origins have it, where that is another.
fn latest_of_host<'a>(uses: &'a [Recorded], base: &str) -> Vec<&'a Recorded> {
    let Some(host) = Host::of(base) else {
        return Vec::new();
    };
    let mut latest: Vec<&Recorded> = Vec::new();
    let by_name = uses.iter().rev().find(|u| u.host.name == host.name);
    let by_origin = uses
        .iter()
        .rev()
        .find(|u| u.host.in_origins == host.in_origins);
    for u in by_name.into_iter().chain(by_origin) {
        if !latest.iter().any(|seen| std::ptr::eq(*seen, u)) {
            latest.push(u);
        }
    }
    latest
}

/// The use with the erasure that ended it: the `tenant/erase` record of its slug whose
/// target is the deletion request its last `tenant:` record names.
async fn ended<C: GenericClient>(client: &C, found: &Recorded) -> Result<Use, String> {
    let mut last = found.last.clone();
    if let (Some(deletion), Some(partition)) = (found.deletion, instance_log(client).await?) {
        last.erased = erasures_of(client, partition, &last.slug)
            .await?
            .into_iter()
            .find(|(_, target)| *target == Some(deletion))
            .map(|(erasure, _)| erasure);
    }
    Ok(last)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// [`super::recorded`] of records that were all appended at one time.
    fn recorded(records: impl IntoIterator<Item = (String, serde_json::Value)>) -> Vec<Recorded> {
        super::recorded(records.into_iter().map(|(slug, config)| (slug, config, 1)))
    }

    fn record(slug: &str, base: &str, issuer: &str) -> (String, serde_json::Value) {
        (slug.into(), json!({"base": base, "issuer": issuer}))
    }

    fn with(
        mut r: (String, serde_json::Value),
        k: &str,
        v: serde_json::Value,
    ) -> (String, serde_json::Value) {
        r.1[k] = v;
        r
    }

    fn erased(slug: &str, base: &str, issuer: &str, request: u64) -> (String, serde_json::Value) {
        with(
            with(record(slug, base, issuer), "status", json!("erased")),
            "request",
            json!(request),
        )
    }

    // 08 §1.1: hosts are compared without the scheme, its own port and the case, and as an
    // origin has them, so that the origins of two hosts told apart differ (0006 A84).
    #[test]
    fn hosts_compared() {
        let https = "https://beta.example:443";
        for (a, b, same) in [
            ("https://Beta.example:443/", "http://beta.example", true),
            // One origin, though the port is not the second's own.
            (https, "http://beta.example:443", true),
            (https, "http://BETA.example:443", true),
            ("http://beta.example", "http://beta.example:443", false),
            ("https://beta.example:8443", "https://beta.example", false),
            ("https://beta.example.", "https://beta.example", false),
            ("https://BETA.example.", "https://beta.example.", true),
        ] {
            assert_eq!(same_host(a, b), same, "{a} {b}");
            assert_eq!(same_host(b, a), same, "{b} {a}");
            let origin = scatter_integrity::checkpoint::host_of;
            assert!(same || origin(a) != origin(b), "{a} {b}");
        }
        assert_eq!(host_of("beta"), None);
    }

    // 08 §1.1; 0006 A84: whatever way a host is written, no two tenants of it have one number
    // under one origin, and a request meets every use that its own could be taken for.
    #[test]
    fn a_host_is_one_however_its_port_is_written() {
        let uses = recorded([
            record("a", "https://x.example:443", "one"),
            erased("a", "https://x.example:443", "one", 3),
            record("b", "http://x.example:443", "two"),
            erased("b", "http://x.example:443", "two", 5),
            record("c", "https://x.example", "three"),
            erased("c", "https://x.example", "three", 7),
            record("d", "http://x.example:443", "four"),
        ]);
        let numbers: Vec<_> = uses.iter().map(|u| u.last.number).collect();
        assert_eq!(numbers, [1, 2, 2, 3]);
        let met = |base: &str| -> Vec<&str> {
            latest_of_host(&uses, base)
                .iter()
                .map(|u| u.last.slug.as_str())
                .collect()
        };
        // The first two's origins are `x.example:443/…`, and the third's `x.example/…`.
        assert_eq!(met("https://x.example"), ["c"]);
        assert_eq!(met("https://x.example:443"), ["c", "d"]);
        assert_eq!(met("http://x.example:443"), ["d"]);
        assert!(met("https://x.example.").is_empty());

        // The number after both is above each.
        let mut both = Earlier::default();
        for u in latest_of_host(&uses, "https://x.example:443") {
            both.hosts.push(u.last.clone());
        }
        assert_eq!(both.next(), 4);
    }

    // 08 §1.1; 0111 A6: every use counts, whatever the registry's row says now.
    #[test]
    fn a_slug_taken_again_elsewhere_leaves_its_first_host_used() {
        let uses = recorded([
            record("a", "https://x.example", "one"),
            erased("a", "https://x.example", "one", 7),
            record("a", "https://y.example", "two"),
        ]);
        let seen: Vec<_> = uses
            .iter()
            .map(|u| (u.host.name.as_str(), u.last.number, u.deletion))
            .collect();
        assert_eq!(
            seen,
            [("x.example", 1, Some(7)), ("y.example", 1, None)],
            "a use each of two hosts"
        );
    }

    // 0006 A84: a use is numbered as its record says, and one made before uses were
    // counted, which says nothing, as one more than the last.
    #[test]
    fn uses_of_a_host_are_numbered() {
        let uses = recorded([
            record("a", "https://x.example", "one"),
            erased("a", "https://x.example", "one", 3),
            record("b", "https://x.example", "two"),
            erased("b", "https://x.example", "two", 5),
            with(record("a", "http://X.example:80", "three"), "use", json!(3)),
            // A change of status repeats the record and is no use of its own.
            with(
                with(record("a", "http://X.example:80", "three"), "use", json!(3)),
                "status",
                json!("frozen"),
            ),
        ]);
        let numbers: Vec<_> = uses.iter().map(|u| u.last.number).collect();
        assert_eq!(numbers, [1, 2, 3]);
        assert_eq!(uses[2].deletion, None);
    }

    fn used(slug: &str, base: &str, issuer: &str, offset: u64) -> Use {
        Use {
            slug: slug.into(),
            base: base.into(),
            issuer: issuer.into(),
            number: 1,
            erased: Some(Erasure {
                offset,
                // 2026-12-31T23:59:59Z
                time: 1_798_761_599_000_000,
            }),
        }
    }

    // 08 §1.4; 0111 A6.
    #[test]
    fn a_declaration_names_exactly_the_last_erasures() {
        let fresh = Earlier::default();
        assert_eq!(fresh.check(None), Ok(()));
        assert_eq!(fresh.next(), 1);
        assert_eq!(fresh.check(Some(&[])).unwrap_err().0, "ts-tenant-invalid");

        let both = Earlier {
            slug: Some(used("beta", "https://beta.example", "one", 9)),
            hosts: vec![used("beta", "https://beta.example", "one", 9)],
        };
        let (code, why) = both.check(None).unwrap_err();
        assert_eq!(code, USED);
        assert!(
            why.starts_with(
                "the slug `beta` and the host `beta.example` were used by the wiki `beta` at \
                 https://beta.example, erased on 2026-12-31 (record 9)"
            ),
            "{why}"
        );
        assert_eq!(both.check(Some(&[9])), Ok(()));
        assert_eq!(both.next(), 2);
        for wrong in [&[][..], &[3], &[3, 9]] {
            assert_eq!(both.check(Some(wrong)).unwrap_err().0, USED, "{wrong:?}");
        }

        // The slug was one tenant's and the host another's: both are named.
        let two = Earlier {
            slug: Some(used("beta", "https://old.example", "one", 9)),
            hosts: vec![used("gamma", "https://beta.example", "two", 12)],
        };
        assert_eq!(two.check(Some(&[12, 9])), Ok(()));
        assert!(two.check(Some(&[9])).is_err());
        assert!(two.check(Some(&[12])).is_err());
        assert_eq!(
            two.slugs().into_iter().collect::<Vec<_>>(),
            ["beta", "gamma"]
        );
        let why = two.describe();
        assert!(
            why.contains("the slug `beta` was used by the wiki `beta`"),
            "{why}"
        );
        assert!(
            why.contains("the host `beta.example` by the wiki `gamma`"),
            "{why}"
        );

        // So are two that had the host under two names.
        let three = Earlier {
            hosts: vec![
                used("gamma", "https://beta.example", "two", 12),
                used("delta", "http://beta.example:443", "three", 15),
            ],
            ..two
        };
        assert_eq!(three.check(Some(&[9, 12, 15])), Ok(()));
        assert!(three.check(Some(&[9, 12])).is_err());
        let why = three.describe();
        assert!(
            why.contains("the host `beta.example:443` by the wiki `delta`"),
            "{why}"
        );

        // A use that has not ended is none to declare another after.
        let mut stands = both;
        for u in stands.slug.iter_mut().chain(&mut stands.hosts) {
            u.erased = None;
        }
        assert!(stands.check(Some(&[])).is_err());
    }
}
