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

/// A tenant's base address, from the instance's record of it; `None` when the instance
/// has no such tenant or the record names no base.
///
/// # Errors
///
/// The database's.
pub async fn tenant_base<C: PgClient>(client: &C, tenant: &str) -> Result<Option<String>, Error> {
    Ok(client
        .query_opt(
            "SELECT config->>'base' FROM view.registry WHERE tenant = '' AND kind = 'tenant' AND code = $1",
            &[&tenant],
        )
        .await?
        .and_then(|r| r.get(0)))
}

/// The earliest tenant whose base address is `base`: its slug and that base.
///
/// # Errors
///
/// The database's.
pub async fn tenant_at_base<C: tokio_postgres::GenericClient>(
    client: &C,
    base: &str,
) -> Result<Option<(String, Option<String>)>, Error> {
    Ok(client
        .query_opt(
            "SELECT code, config->>'base' FROM view.registry
             WHERE tenant = '' AND kind = 'tenant' AND (config->>'base') = $1
             ORDER BY \"offset\" LIMIT 1",
            &[&base],
        )
        .await?
        .map(|r| (r.get(0), r.get(1))))
}

/// A site setting's stored values: the tenant's own (`kind` `site`) and the instance's
/// template for it, each with the tenant that holds it (`""` for the instance's).
///
/// # Errors
///
/// The database's.
pub async fn site_values<C: tokio_postgres::GenericClient>(
    client: &C,
    tenant: &str,
    code: &str,
) -> Result<Vec<(String, Option<serde_json::Value>)>, Error> {
    Ok(client
        .query(
            "SELECT tenant, coalesce(config->'record'->'value', config->'value')
             FROM view.registry
             WHERE (tenant = $1 AND $1 <> '' AND kind = 'site' AND code = $2)
                OR (tenant = '' AND kind = 'template' AND code = 'site:' || $2)",
            &[&tenant, &code],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect())
}

/// The tenant's `group` records, as `(name, config)` in name order. The group registry's
/// read of what the tenant overlays on the defaults.
///
/// # Errors
///
/// The database's.
pub async fn group_records<C: tokio_postgres::GenericClient>(
    client: &C,
    tenant: &str,
) -> Result<Vec<(String, serde_json::Value)>, Error> {
    Ok(client
        .query(
            "SELECT code, config FROM view.registry WHERE tenant = $1 AND kind = 'group' ORDER BY code",
            &[&tenant],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect())
}

/// A row that bears on a tenant's settings.
#[derive(Debug, Clone)]
pub struct SettingRow {
    /// The tenant; empty for the instance's.
    pub tenant: String,
    /// The registry kind.
    pub kind: String,
    /// The entry's code.
    pub code: String,
    /// Its record.
    pub config: serde_json::Value,
    /// The offset of the record that set it.
    pub offset: i64,
    /// Who set it.
    pub actor: Option<String>,
    /// Whether an act of the instance set it.
    pub instance_act: bool,
}

/// The rows that bear on one tenant's settings, or with an empty `tenant` the
/// instance's alone: the instance's `site`, `template`, `tenancy` and `setting` entries
/// and the tenant's `site` and `group` entries. The settings snapshot's read.
///
/// # Errors
///
/// The database's.
pub async fn setting_rows<C: tokio_postgres::GenericClient>(
    client: &C,
    tenant: &str,
) -> Result<Vec<SettingRow>, Error> {
    Ok(client
        .query(
            "SELECT tenant, kind, code, config, \"offset\", actor, instance_act FROM view.registry
             WHERE (tenant = '' AND kind IN ('site', 'template', 'tenancy', 'setting'))
                OR ($1 <> '' AND tenant = $1 AND kind IN ('site', 'group'))",
            &[&tenant],
        )
        .await?
        .iter()
        .map(|r| SettingRow {
            tenant: r.get(0),
            kind: r.get(1),
            code: r.get(2),
            config: r.get(3),
            offset: r.get(4),
            actor: r.get(5),
            instance_act: r.get(6),
        })
        .collect())
}

/// The instance's `setting` records, which overlay the embedded settings registry.
///
/// # Errors
///
/// The database's.
pub async fn setting_records<C: tokio_postgres::GenericClient>(
    client: &C,
) -> Result<Vec<serde_json::Value>, Error> {
    Ok(client
        .query(
            "SELECT config FROM view.registry WHERE tenant = '' AND kind = 'setting'",
            &[],
        )
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect())
}

/// Whether an ACL stands on a target (`acl:actor:{key}`, …) on the tenant or the
/// instance. The notification consumer's read of whether an account's name is hidden.
///
/// # Errors
///
/// The database's.
pub async fn has_acl<C: PgClient>(client: &C, tenant: &str, target: &str) -> Result<bool, Error> {
    Ok(client
        .query_opt(
            "SELECT 1 FROM view.acl WHERE tenant IN ($1, '') AND target = $2",
            &[&tenant, &target],
        )
        .await?
        .is_some())
}

/// A configuration record of a kind and code on a tenant: its content.
///
/// # Errors
///
/// The database's.
pub async fn entry<C: PgClient>(
    client: &C,
    tenant: &str,
    kind: &str,
    code: &str,
) -> Result<Option<serde_json::Value>, Error> {
    Ok(client
        .query_opt(
            "SELECT config FROM view.registry WHERE tenant = $1 AND kind = $2 AND code = $3",
            &[&tenant, &kind, &code],
        )
        .await?
        .map(|r| r.get(0)))
}

/// A tenant's configuration records of a kind, as `(code, content)` in code order; with
/// `code`, that one alone.
///
/// # Errors
///
/// The database's.
pub async fn entries<C: PgClient>(
    client: &C,
    tenant: &str,
    kind: &str,
    code: Option<&str>,
) -> Result<Vec<(String, serde_json::Value)>, Error> {
    Ok(client
        .query(
            "SELECT code, config FROM view.registry
              WHERE tenant = $1 AND kind = $2 AND ($3::text IS NULL OR code = $3)
              ORDER BY code",
            &[&tenant, &kind, &code],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect())
}

/// Every tenant the instance records, with its base address, in slug order.
///
/// # Errors
///
/// The database's.
pub async fn tenant_bases<C: PgClient>(client: &C) -> Result<Vec<(String, Option<String>)>, Error> {
    Ok(client
        .query(
            "SELECT code, config->>'base' FROM view.registry WHERE tenant = '' AND kind = 'tenant' ORDER BY code",
            &[],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect())
}

/// The deleted tenants whose erasure is due at `now` (microseconds), each with the offset of
/// the request that deleted it.
///
/// # Errors
///
/// The database's.
pub async fn tenants_due_for_erasure<C: PgClient>(
    client: &C,
    now: i64,
) -> Result<Vec<(String, i64)>, Error> {
    Ok(client
        .query(
            "SELECT code, (config->>'request')::bigint FROM view.registry
             WHERE tenant = '' AND kind = 'tenant' AND config->>'status' = 'deleted'
               AND (config->>'erase_after')::bigint <= $1",
            &[&now],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect())
}

/// The code of the instance's newest record of a kind: the current signing key's ID for
/// `key`.
///
/// # Errors
///
/// The database's.
pub async fn newest_code<C: PgClient>(client: &C, kind: &str) -> Result<Option<String>, Error> {
    Ok(client
        .query_opt(
            "SELECT code FROM view.registry WHERE tenant = '' AND kind = $1 ORDER BY \"offset\" DESC LIMIT 1",
            &[&kind],
        )
        .await?
        .map(|r| r.get(0)))
}
