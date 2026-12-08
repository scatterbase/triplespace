//! The `generation` of entities and pages (03 §9.4, §9.6; 0014 §5 step 1): bumped wherever
//! something is hidden for privacy, so that every cache key holding the old public form
//! (`e:{id}:{gen}:…`, `p:{pageid}:{gen}:…`, and the `ETag` of 03 §9.3) is unreachable at
//! once. A version bump is for changes that hide nothing; this is for those that do.
//!
//! The bump is on the tenant's own rows. A shared row (tenant `''`) is bumped only by what
//! is applied to the shared rows themselves, never by one tenant's restriction, which would
//! tell every other tenant reading the row that something about it was hidden.

use scatter_log_postgres::PgClient;

use crate::backend::PgCx;

fn sql(e: &tokio_postgres::Error) -> String {
    crate::common::describe(e)
}

/// Bumps the generation of `entities` and `pages` on `tenant`, and of any entity whose page
/// is one of `pages`. Returns the rows bumped. implements 0014 §5 rule 1 (A37)
///
/// # Errors
///
/// The database's.
pub async fn bump(
    cx: &PgCx,
    tenant: &str,
    entities: &[String],
    pages: &[i64],
) -> Result<u64, String> {
    if entities.is_empty() && pages.is_empty() {
        return Ok(0);
    }
    let e = cx
        .execute(
            "UPDATE view.entity SET generation = generation + 1
              WHERE tenant = $1 AND (id = ANY($2) OR page_id = ANY($3))",
            &[&tenant, &entities, &pages],
        )
        .await
        .map_err(|e| sql(&e))?;
    let p = if pages.is_empty() {
        0
    } else {
        cx.execute(
            "UPDATE view.page SET generation = generation + 1
              WHERE tenant = $1 AND page_id = ANY($2)",
            &[&tenant, &pages],
        )
        .await
        .map_err(|e| sql(&e))?
    };
    Ok(e + p)
}

/// Bumps the generation of every entity on `tenant` that uses `property`, as the property
/// of a snak or as a value, found through `view.entity_ref` (03 §9.6: the one moderation
/// action with a fan-out). Returns the entities bumped.
///
/// # Errors
///
/// The database's.
pub async fn bump_users_of(cx: &PgCx, tenant: &str, property: &str) -> Result<u64, String> {
    cx.execute(
        "UPDATE view.entity e SET generation = e.generation + 1
          WHERE e.tenant = $1
            AND e.id IN (SELECT r.source_id FROM view.entity_ref r
                          WHERE r.tenant IN ($1, '') AND r.target_id = $2)",
        &[&tenant, &property],
    )
    .await
    .map_err(|e| sql(&e))
}

/// The entity a statement GUID belongs to: the part before its `$`, upper-cased as an
/// entity ID is (`q42$…` is Q42's).
#[must_use]
pub fn statement_entity(guid: &str) -> Option<String> {
    let (id, rest) = guid.split_once('$')?;
    (!id.is_empty() && !rest.is_empty()).then(|| id.to_ascii_uppercase())
}

#[cfg(test)]
mod tests {
    use super::statement_entity;

    #[test]
    fn a_statement_belongs_to_the_entity_before_its_dollar() {
        assert_eq!(
            statement_entity("Q42$1B2C3D4E-0000-4000-8000-000000000000").as_deref(),
            Some("Q42")
        );
        assert_eq!(statement_entity("q42$abc").as_deref(), Some("Q42"));
        assert_eq!(statement_entity("WDQ42$abc").as_deref(), Some("WDQ42"));
        assert_eq!(statement_entity("Q42"), None);
        assert_eq!(statement_entity("$abc"), None);
        assert_eq!(statement_entity("Q42$"), None);
    }
}
