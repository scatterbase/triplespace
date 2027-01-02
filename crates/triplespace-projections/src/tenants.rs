//! The instance's tenants as the registry holds them (0018 §1, §3; 0046 §2, §6; 0079):
//! the `farm` record, each `tenant:` record and the `primary` record of the instance
//! `config`, read from `view.registry`.
//!
//! A tenant's **slug** names it on this instance and keys its rows in `view` and `log`;
//! its **issuer code**, derived from its founding record (0079 §1), is what its actor keys
//! carry. The `tenant:` record holds both, so that reading an actor key back to its
//! tenant, or minting one for it, never derives anything at request time.

use scatter_log::header::CONFIG_PARTITION;
use tokio_postgres::GenericClient;
use triplespace_cache_control::Tag;

use crate::actors::Farm;

/// A registered tenant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TenantEntry {
    /// The slug: the tenant's name on this instance.
    pub slug: String,
    /// The base URI, `https://librarybase.org`.
    pub base: String,
    /// The issuer code its actor keys carry (0079 §1).
    pub issuer: String,
    /// The source wiki it adopted, if any (0035).
    pub adopted_from: Option<String>,
    /// What state it is in (0111 §10, A3): `active`, `frozen` (read-only), `deleted`
    /// (read-only until [`Self::erase_after`]) or `erased`.
    pub status: String,
    /// For a deleted tenant, when it is erased: microseconds since the epoch.
    pub erase_after: Option<u64>,
    /// Which use of its host the tenant is (08 §1.1; 0111 A6), by which its logs are named:
    /// 1 for the first, which the record does not say.
    pub host_use: u64,
}

impl TenantEntry {
    /// The tenant a `tenant:{slug}` record of the instance `config` registers; `None` for one
    /// without a base or an issuer code.
    #[must_use]
    pub fn from_config(slug: String, config: &serde_json::Value) -> Option<Self> {
        let text = |k: &str| {
            config
                .get(k)
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        };
        Some(Self {
            slug,
            base: text("base")?,
            issuer: text("issuer")?,
            adopted_from: text("adopted_from"),
            status: text("status").unwrap_or_else(|| "active".into()),
            erase_after: config
                .get("erase_after")
                .and_then(serde_json::Value::as_u64),
            host_use: config
                .get("use")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(1),
        })
    }

    /// Whether the tenant takes writes: neither frozen nor deleted (0111 §10).
    #[must_use]
    pub fn writable(&self) -> bool {
        self.status == "active"
    }
}

/// Every registered tenant, by slug. A `tenant:` record without a base or an issuer code
/// is not a tenant this version can serve, and is left out, as is an erased tenant, whose
/// slug and host a new tenant takes only by a declared new use (08 §1.1; 0111 A3, A6).
pub async fn tenants<C: GenericClient>(
    client: &C,
) -> Result<Vec<TenantEntry>, tokio_postgres::Error> {
    let rows = client
        .query(
            "SELECT code, config FROM view.registry WHERE tenant = '' AND kind = 'tenant' ORDER BY code",
            &[],
        )
        .await?;
    Ok(registered(&rows))
}

/// The [`tenants`] requests are answered for, and `None` while the mark of a rebuild that
/// has not finished stands (03 §6.1; 0013 A133), read in the same statement, so that a
/// request finds a tenant only where the views were whole when it looked, and knows which it
/// was where it finds none.
pub async fn served<C: GenericClient>(
    client: &C,
) -> Result<Option<Vec<TenantEntry>>, tokio_postgres::Error> {
    let rows = client
        .query(
            // A row without a tenant says that the mark stands.
            "SELECT code, config FROM view.registry
             WHERE tenant = '' AND kind = 'tenant' AND NOT EXISTS (SELECT 1 FROM ops.rebuild)
             UNION ALL SELECT NULL, NULL FROM ops.rebuild
             ORDER BY code",
            &[],
        )
        .await?;
    let marked = rows.iter().any(|r| r.get::<_, Option<&str>>(0).is_none());
    Ok((!marked).then(|| registered(&rows)))
}

/// What refuses to read views that are not [`whole`] says.
pub const NOT_WHOLE: &str = triplespace_db::rebuild::STANDING;

/// Whether the views are whole (03 §6.1; 0013 A133): `None` while a rebuild has emptied them
/// and not made them all again, and otherwise which rebuild did (the cache epoch, 03 §9.4,
/// which each moves on before it takes its mark away).
///
/// [`served`] asks for a request, as the request begins. What goes on reading after that, a
/// stream or an export, asks when it begins and again once it has read and before it sends:
/// what was read between two equal answers was read of whole views. A dump asks once, in the
/// snapshot it reads.
pub async fn whole<C: GenericClient>(client: &C) -> Result<Option<i64>, tokio_postgres::Error> {
    client
        .query_one(
            "SELECT CASE WHEN NOT EXISTS (SELECT 1 FROM ops.rebuild)
                         THEN coalesce((SELECT epoch FROM ops.cache_epoch WHERE id), 0) END",
            &[],
        )
        .await
        .map(|r| r.get(0))
}

/// Whether the views are still those that `then` said were [`whole`].
pub async fn still_whole<C: GenericClient>(
    client: &C,
    then: Option<i64>,
) -> Result<bool, tokio_postgres::Error> {
    Ok(then.is_some() && whole(client).await? == then)
}

fn registered(rows: &[tokio_postgres::Row]) -> Vec<TenantEntry> {
    rows.iter()
        .filter_map(|r| TenantEntry::from_config(r.get(0), &r.get::<_, serde_json::Value>(1)))
        .filter(|t| t.status != "erased")
        .collect()
}

/// The slugs of the erased tenants (08 §6.6; 0111 A3), whose blob scopes the blob
/// worker deletes (0039 A26). A slug taken again by a new tenant is no longer erased.
pub async fn erased<C: GenericClient>(client: &C) -> Result<Vec<String>, tokio_postgres::Error> {
    Ok(client
        .query(
            "SELECT code FROM view.registry
             WHERE tenant = '' AND kind = 'tenant' AND config->>'status' = 'erased'
             ORDER BY code",
            &[],
        )
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect())
}

/// Keeps what the caches hold of a tenant that had the slug or the host before from being
/// served as the new tenant `slug`'s (08 §1.1; 0111 A6), in the transaction that makes the
/// new one. `others` are the slugs the tenants before it had.
///
/// - Its visibility epoch, and its L0 epoch with it, begin at the clock, as a restore's do:
///   what L1 and a validator are keyed by is then no number the one before it had.
/// - Every server drops what its L0 holds of the slug (`l0_changed`).
/// - The tag of each of `others` is purged: a proxy keeps an answer by its URL, and so by
///   the host, under the tag of the tenant that gave it.
///
/// # Errors
///
/// The database's.
pub async fn begin_again<C: scatter_log_postgres::PgClient>(
    client: &C,
    slug: &str,
    others: &[&str],
) -> Result<(), String> {
    client
        .execute(
            "INSERT INTO ops.visibility_epoch (tenant, epoch, l0_epoch)
             SELECT $1, t, t
               FROM (SELECT (extract(epoch FROM clock_timestamp()) * 1000000)::bigint AS t) AS now
             ON CONFLICT (tenant) DO UPDATE SET epoch = EXCLUDED.epoch,
                                                 l0_epoch = EXCLUDED.l0_epoch",
            &[&slug],
        )
        .await
        .map_err(|e| e.to_string())?;
    crate::common::l0_changed(client, "registry", slug).await?;
    let tags: Vec<Tag> = others
        .iter()
        .map(|s| Tag::Tenant((*s).to_owned()))
        .collect();
    crate::purges::queue(client, slug, &tags, crate::purges::Reason::Erase, None).await
}

/// One tenant by slug.
pub async fn tenant<C: GenericClient>(
    client: &C,
    slug: &str,
) -> Result<Option<TenantEntry>, tokio_postgres::Error> {
    let row = client
        .query_opt(
            "SELECT config FROM view.registry WHERE tenant = '' AND kind = 'tenant' AND code = $1",
            &[&slug],
        )
        .await?;
    Ok(row.and_then(|r| TenantEntry::from_config(slug.to_string(), &r.get(0))))
}

/// What the newest `tenant:{slug}` record holds, read from the log: what decides anything
/// that is fixed for good, the name of a log (01 §4.2) or another record of the tenant. The
/// registry's row ([`tenant`]) is behind it where a process ended between its commit and the
/// projection of what it wrote, and of a slug taken again it is then still the erased
/// tenant's (08 §1.1).
///
/// # Errors
///
/// The database's, or an undecodable record.
pub async fn recorded<C: GenericClient>(
    client: &C,
    slug: &str,
) -> Result<Option<serde_json::Value>, String> {
    Ok(recorded_at(client, slug).await?.map(|(_, held)| held))
}

/// [`recorded`], with the record's offset in the instance `config`, from which on it can be
/// asked whether the log has lost a later one (01 §8.3).
///
/// # Errors
///
/// As [`recorded`].
pub async fn recorded_at<C: GenericClient>(
    client: &C,
    slug: &str,
) -> Result<Option<(u64, serde_json::Value)>, String> {
    let key = format!("tenant:{slug}");
    let records = scatter_log_postgres::log::read_by_key(client.client(), CONFIG_PARTITION, &key)
        .await
        .map_err(|e| e.to_string())?;
    for (offset, record) in records.iter().rev() {
        if let Some(v) = crate::common::content(record)? {
            return Ok(Some((*offset, crate::common::to_jsonb(&v))));
        }
    }
    Ok(None)
}

/// What the names of the tenant that has `slug` are told from another's by, where nothing is
/// kept but a hash (19 §2.3; 0111 A8): the slug, for the first tenant that had it, and the
/// issuer code for a later one, which is another wiki with names of its own. Read from the
/// log, since the registry holds no earlier tenant, and may be behind ([`recorded`]).
///
/// # Errors
///
/// The database's, or an undecodable record.
pub async fn names_under<C: GenericClient>(client: &C, slug: &str) -> Result<String, String> {
    let key = format!("tenant:{slug}");
    let records = scatter_log_postgres::log::read_by_key(client.client(), CONFIG_PARTITION, &key)
        .await
        .map_err(|e| e.to_string())?;
    let mut issuers = Vec::new();
    for (_, record) in &records {
        if let Some(v) = crate::common::content(record)?
            && let Some(t) = TenantEntry::from_config(slug.to_owned(), &crate::common::to_jsonb(&v))
        {
            issuers.push(t.issuer);
        }
    }
    Ok(match (issuers.first(), issuers.last()) {
        (Some(first), Some(last)) if first != last => last.clone(),
        _ => slug.to_owned(),
    })
}

/// The tenant whose actor keys carry `issuer`, if it is one of this instance's.
pub async fn by_issuer<C: GenericClient>(
    client: &C,
    issuer: &str,
) -> Result<Option<TenantEntry>, tokio_postgres::Error> {
    let row = client
        .query_opt(
            "SELECT code, config FROM view.registry
             WHERE tenant = '' AND kind = 'tenant' AND config->>'issuer' = $1",
            &[&issuer],
        )
        .await?;
    Ok(row.and_then(|r| TenantEntry::from_config(r.get(0), &r.get(1))))
}

/// Every tenant's slug and issuer code, deleted and erased ones included.
pub async fn issuers<C: GenericClient>(
    client: &C,
) -> Result<Vec<(String, String)>, tokio_postgres::Error> {
    let rows = client
        .query(
            "SELECT code, config->>'issuer' FROM view.registry
             WHERE tenant = '' AND kind = 'tenant' AND config->>'issuer' IS NOT NULL",
            &[],
        )
        .await?;
    Ok(rows.iter().map(|r| (r.get(0), r.get(1))).collect())
}

/// A tenant's issuer code, by slug, which its new actors' keys are made with: none where the
/// row is an erased tenant's, whose code no new actor has, though the slug may be another's
/// by now ([`recorded`]).
pub async fn issuer_of<C: GenericClient>(
    client: &C,
    slug: &str,
) -> Result<Option<String>, tokio_postgres::Error> {
    let t = tenant(client, slug).await?;
    Ok(t.filter(|t| t.status != "erased").map(|t| t.issuer))
}

/// The slug of the primary tenant (0046 §2): the `primary` record's.
pub async fn primary<C: GenericClient>(
    client: &C,
) -> Result<Option<String>, tokio_postgres::Error> {
    let row = client
        .query_opt(
            "SELECT config->>'slug' FROM view.registry WHERE tenant = '' AND kind = 'primary' AND code = 'primary'",
            &[],
        )
        .await?;
    Ok(row.and_then(|r| r.get(0)))
}

/// The slugs of the tenants in the order a unit of work that moves the L0 epoch of each takes
/// their rows (03 §9.10; 0126 A74): the primary wiki's, then the others' by code, which is
/// the order in which a change of one of its interface messages moves them too
/// ([`sharing_messages_of`]).
///
/// # Errors
///
/// The database's.
pub async fn primary_first<C: GenericClient>(
    client: &C,
) -> Result<Vec<String>, tokio_postgres::Error> {
    let primary = primary(client).await?;
    let mut all: Vec<String> = tenants(client).await?.into_iter().map(|t| t.slug).collect();
    // A stable sort: the others stay in their order.
    all.sort_by_key(|slug| primary.as_ref() != Some(slug));
    Ok(all)
}

/// The slugs of the wikis whose interface messages are `tenant`'s under their own (0095
/// §2): every other one, where `tenant` is the instance's primary wiki, and none otherwise.
pub async fn sharing_messages_of<C: GenericClient>(
    client: &C,
    tenant: &str,
) -> Result<Vec<String>, tokio_postgres::Error> {
    if primary(client).await?.is_none_or(|p| p != tenant) {
        return Ok(Vec::new());
    }
    let all = tenants(client).await?;
    Ok(all
        .into_iter()
        .map(|t| t.slug)
        .filter(|slug| slug != tenant)
        .collect())
}

/// The farm (0046 §6; 0079 §4): the instance `config`'s `farm` record.
pub async fn farm<C: GenericClient>(client: &C) -> Result<Option<Farm>, tokio_postgres::Error> {
    let row = client
        .query_opt(
            "SELECT config FROM view.registry WHERE tenant = '' AND kind = 'farm' AND code = 'farm'",
            &[],
        )
        .await?;
    Ok(row.and_then(|r| {
        let c: serde_json::Value = r.get(0);
        let text = |k: &str| {
            c.get(k)
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        };
        Some(Farm {
            slug: text("slug")?,
            code: text("code")?,
            base: text("base")?,
        })
    }))
}

/// The tenancy policy's switches (0028 §1): each `tenancy:{switch}` record's value.
pub async fn tenancy<C: GenericClient>(
    client: &C,
) -> Result<std::collections::BTreeMap<String, String>, tokio_postgres::Error> {
    let rows = client
        .query(
            "SELECT code, config->>'value' FROM view.registry WHERE tenant = '' AND kind = 'tenancy' ORDER BY code",
            &[],
        )
        .await?;
    Ok(rows
        .iter()
        .filter_map(|r| Some((r.get::<_, String>(0), r.get::<_, Option<String>>(1)?)))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The `tenant` record keeps the slug and base URI, and a provider tenant's record parses the same: "The `tenant` record keeps slug, base URI and, for a provider tenant, its code and number" (0046 §2).
    #[test]
    fn the_tenant_record_keeps_slug_base_and_provider_fields() {
        // `TenantEntry::from_config` takes the slug from the record's key and the rest
        // from the content; a record without `base` or `issuer` is not a tenant this
        // version can serve, so a full record parses and a bare one does not.
        let full = serde_json::json!({
            "base": "https://librarybase.org",
            "issuer": "LB",
            "adopted_from": "https://www.wikidata.org",
            "status": "active"
        });
        let entry =
            TenantEntry::from_config("library".to_string(), &full).expect("a full record parses");
        assert_eq!(entry.slug, "library");
        assert_eq!(entry.base, "https://librarybase.org");
        assert_eq!(entry.issuer, "LB");
        assert_eq!(
            entry.adopted_from.as_deref(),
            Some("https://www.wikidata.org")
        );
        assert_eq!(entry.status, "active");
        assert!(entry.writable());

        // A provider tenant keeps its code and number in the same record; the entry
        // built from it still parses, and the slug stays the record's key.
        let provider = serde_json::json!({
            "base": "https://librarybase.org",
            "issuer": "LB",
            "code": "LB",
            "number": 1
        });
        let entry = TenantEntry::from_config("library".to_string(), &provider)
            .expect("a provider record parses");
        assert_eq!(entry.slug, "library");
        assert_eq!(entry.base, "https://librarybase.org");
        assert_eq!(entry.issuer, "LB");

        // A record without a base is not a tenant this version can serve.
        let bare = serde_json::json!({ "issuer": "LB" });
        assert!(TenantEntry::from_config("library".to_string(), &bare).is_none());
    }
}
