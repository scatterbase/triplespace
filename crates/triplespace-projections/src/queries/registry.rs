//! Configuration as projected: `view.registry` and `view.acl`.

use scatter_actors::acl::Acl;
use scatter_log_postgres::PgClient;
use tokio_postgres::Error;

/// Whether the tenant has a configuration record of a kind under a code.
///
/// # Errors
///
/// The database's.
pub async fn has<C: PgClient>(
    client: &C,
    tenant: &str,
    kind: &str,
    code: &str,
) -> Result<bool, Error> {
    Ok(client
        .query_opt(
            "SELECT 1 FROM view.registry WHERE tenant = $1 AND kind = $2 AND code = $3",
            &[&tenant, &kind, &code],
        )
        .await?
        .is_some())
}

/// The offset of the tenant's latest configuration record of a kind: what a cache of that
/// kind is current to.
///
/// # Errors
///
/// The database's.
pub async fn frontier<C: PgClient>(
    client: &C,
    tenant: &str,
    kind: &str,
) -> Result<Option<i64>, Error> {
    Ok(client
        .query_one(
            "SELECT max(\"offset\") FROM view.registry WHERE tenant = $1 AND kind = $2",
            &[&tenant, &kind],
        )
        .await?
        .get(0))
}

/// The origin of the wiki a tenant adopted, from its tenancy record (0088 §8).
///
/// # Errors
///
/// The database's.
pub async fn adopted_from<C: PgClient>(client: &C, tenant: &str) -> Result<Option<String>, Error> {
    let row = client
        .query_opt(
            "SELECT config->>'adopted_from' FROM view.registry
             WHERE tenant = '' AND kind = 'tenant' AND code = $1",
            &[&tenant],
        )
        .await?;
    Ok(row.and_then(|r| r.get(0)))
}

/// The providers the instance mirrors, by slug: its `mirror/{slug}` graphs.
///
/// # Errors
///
/// The database's.
pub async fn mirrored_providers<C: PgClient>(client: &C) -> Result<Vec<String>, Error> {
    Ok(client
        .query(
            "SELECT substr(code, 8) FROM view.registry
             WHERE tenant = '' AND kind = 'graph' AND code LIKE 'mirror/%' ORDER BY 1",
            &[],
        )
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect())
}

/// How many tenants the instance has.
///
/// # Errors
///
/// The database's.
pub async fn tenant_count<C: PgClient>(client: &C) -> Result<u64, Error> {
    let n: i64 = client
        .query_one(
            "SELECT count(*) FROM view.registry WHERE tenant = '' AND kind = 'tenant'",
            &[],
        )
        .await?
        .get(0);
    Ok(u64::try_from(n).unwrap_or(0))
}

/// By settings key, how many tenants have a record of their own for it, an instance's act
/// on a tenant aside.
///
/// # Errors
///
/// The database's.
pub async fn own_setting_counts<C: PgClient>(client: &C) -> Result<Vec<(String, u64)>, Error> {
    Ok(client
        .query(
            "SELECT code, count(*) FROM view.registry
             WHERE kind = 'site' AND tenant <> '' AND NOT instance_act GROUP BY code",
            &[],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), u64::try_from(r.get::<_, i64>(1)).unwrap_or(0)))
        .collect())
}

/// Every ACL of a tenant, in the order written. For a page that lists restrictions to a
/// caller who holds the right to see them.
///
/// # Errors
///
/// The database's, or a row that is not an ACL.
pub async fn acls<C: PgClient>(client: &C, tenant: &str) -> Result<Vec<Acl>, String> {
    let rows = client
        .query(
            "SELECT target, restrictions, read_kind, extra FROM view.acl WHERE tenant = $1
             ORDER BY \"offset\"",
            &[&tenant],
        )
        .await
        .map_err(|e| e.to_string())?;
    let mut out = Vec::with_capacity(rows.len());
    for r in &rows {
        out.push(crate::acl_read::acl_of(r)?.1);
    }
    Ok(out)
}

/// The groups a confidential restriction of the tenant names that have no member at `now`
/// (µs), each with how many restrictions name it: what an empty group would lock away.
///
/// # Errors
///
/// The database's.
pub async fn memberless_reading_groups<C: PgClient>(
    client: &C,
    tenant: &str,
    now: i64,
) -> Result<Vec<(String, i64)>, Error> {
    Ok(client
        .query(
            "WITH named AS (
               SELECT r->>'group' AS g FROM view.acl a,
                 LATERAL (SELECT a.restrictions->'read' WHERE a.read_kind = 'confidential'
                          UNION ALL SELECT a.extra->'confidential') AS x(r)
               WHERE a.tenant = $1 AND r IS NOT NULL AND r->>'group' IS NOT NULL
                 AND (r->'expires' IS NULL OR (r->>'expires')::bigint > $2)
             )
             SELECT g, count(*) FROM named
             WHERE NOT EXISTS (
               SELECT 1 FROM view.membership m
               WHERE m.tenant = $1 AND m.\"group\" = named.g AND m.layer = 'tenant'
                 AND (m.expires IS NULL OR m.expires > $2))
             GROUP BY g ORDER BY g",
            &[&tenant, &now],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect())
}
