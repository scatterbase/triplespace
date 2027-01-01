//! A tenant's entity sources as declared (0078 §1): the `entity-source` rows of
//! `view.registry`, and the tenant's table of names built from them (0078 §3): the
//! provider registry with the tenant's sources added, which is what every lookup of a
//! colon-form ID on the tenant goes through.

use std::collections::BTreeMap;

use scatter_log_postgres::PgClient;
use scatter_providers::{EntitySource, Registry};
use scatter_wikibase_ids::{IdForm, TriplespaceId as _};
use scatter_wikibase_model::entity::EntityType;
use scatter_wikibase_model::id::EntityId;

/// The config record kind.
pub const KIND: &str = "entity-source";

/// A tenant's declared sources, in name order. A record that does not parse is skipped:
/// the writer validates, so one that does not is from another version.
///
/// # Errors
///
/// If the store fails.
pub async fn declared<C: PgClient>(client: &C, tenant: &str) -> Result<Vec<EntitySource>, String> {
    let rows = client
        .query(
            "SELECT config FROM view.registry WHERE tenant = $1 AND kind = $2 ORDER BY code",
            &[&tenant, &KIND],
        )
        .await
        .map_err(|e| e.to_string())?;
    Ok(rows
        .iter()
        .filter_map(|r| serde_json::from_value(r.get::<_, serde_json::Value>(0)).ok())
        .collect())
}

/// A tenant's sources as `GET /entity-sources` and `siprop=triplespace`'s `entity_sources`
/// report them (0078 §10), in name order: each source's name, label, number, types with
/// their IRI templates, endpoints, licence, `promoted_to`, `retired` and its namespace
/// (05 §6.5). Nothing in a
/// record is private: it is the tenant's public configuration, and a reader on another
/// instance reads it to rewrite references by IRI (05 §6.7).
#[must_use]
pub fn public(sources: &[EntitySource]) -> serde_json::Value {
    serde_json::Value::Array(
        sources
            .iter()
            .map(|s| {
                serde_json::json!({
                    "name": s.name,
                    "label": s.label,
                    "number": s.number,
                    "types": s.types.iter().map(|t| serde_json::json!({
                        "upstream_prefix": t.upstream_prefix,
                        "entity_type": t.entity_type,
                        "id_grammar": t.id_grammar,
                        "iri": t.iri,
                    })).collect::<Vec<_>>(),
                    "api": s.api,
                    "entity_data": s.entity_data,
                    "revision_ids": s.revision_ids,
                    "licence": s.licence,
                    "promoted_to": s.promoted_to.as_deref().filter(|c| !c.is_empty()),
                    "retired": s.retired,
                    "namespace": s.namespace.as_ref().map(|n| serde_json::json!({
                        "id": n.id,
                        "canonical": n.canonical,
                        "aliases": n.aliases,
                    })),
                })
            })
            .collect(),
    )
}

/// One declared source by name.
///
/// # Errors
///
/// If the store fails.
pub async fn declared_one<C: PgClient>(
    client: &C,
    tenant: &str,
    name: &str,
) -> Result<Option<EntitySource>, String> {
    Ok(crate::registry::entry(client, tenant, KIND, name)
        .await
        .map_err(|e| e.to_string())?
        .and_then(|v| serde_json::from_value(v).ok()))
}

/// The SQL of the entity type the tenant's declaration of a source gives one of its IDs (05
/// §6.2), a scalar, for the ID and tenant expressions: that of the declared type whose
/// prefix the source's own ID begins with, the longest where two do. `NULL` for an ID that
/// is no declared source's. A source that is retired or promoted keeps its record (05 §6.4),
/// and so its IDs their types.
#[must_use]
pub fn declared_type(id: &str, tenant: &str) -> String {
    format!(
        "SELECT CASE WHEN declared_t.v->>'entity_type' <> 'lexeme' THEN declared_t.v->>'entity_type'
                     WHEN {id} ~ '-F[0-9]+$' THEN 'form' WHEN {id} ~ '-S[0-9]+$' THEN 'sense'
                     ELSE 'lexeme' END
           FROM view.registry declared_s
          CROSS JOIN LATERAL jsonb_array_elements(
                  CASE WHEN jsonb_typeof(declared_s.config->'types') = 'array'
                       THEN declared_s.config->'types' ELSE '[]' END) AS declared_t(v)
          WHERE {id} LIKE '%:%' AND declared_s.tenant = {tenant} AND declared_s.kind = '{KIND}'
            AND declared_s.code = split_part({id}, ':', 1)
            AND starts_with(upper(split_part({id}, ':', 2)),
                            upper(declared_t.v->>'upstream_prefix'))
          ORDER BY length(declared_t.v->>'upstream_prefix') DESC LIMIT 1"
    )
}

/// The entity type of one of a source's IDs, by [`declared_type`]; `None` for an ID that is
/// no declared source's, for which nothing is asked where it has no colon.
///
/// # Errors
///
/// If the store fails.
pub async fn type_of<C: PgClient>(
    client: &C,
    tenant: &str,
    id: &EntityId,
) -> Result<Option<EntityType>, String> {
    Ok(types_of(client, tenant, std::iter::once(id))
        .await?
        .remove(id.as_str()))
}

/// [`type_of`] for many, by ID: those a declaration gives a type, asked in one statement.
///
/// # Errors
///
/// If the store fails.
pub async fn types_of<C: PgClient>(
    client: &C,
    tenant: &str,
    ids: impl IntoIterator<Item = &EntityId>,
) -> Result<BTreeMap<String, EntityType>, String> {
    let ids: Vec<&str> = ids
        .into_iter()
        .filter(|id| id.form() == IdForm::Keyed)
        .map(EntityId::as_str)
        .collect();
    if ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    Ok(client
        .query(
            &format!(
                "SELECT a.id, t.v FROM unnest($2::text[]) AS a(id)
                 CROSS JOIN LATERAL ({}) AS t(v)",
                declared_type("a.id", "$1")
            ),
            &[&tenant, &ids],
        )
        .await
        .map_err(|e| crate::common::describe(&e))?
        .iter()
        .map(|r| (r.get(0), EntityType::parse(r.get(1))))
        .collect())
}

/// The type of the entity an ID names, held or not: what the tenant declares of a source's
/// ID, else what the ID implies, else `item` (05 §6.2).
///
/// # Errors
///
/// If the store fails.
pub async fn type_or_implied<C: PgClient>(
    client: &C,
    tenant: &str,
    id: &EntityId,
) -> Result<EntityType, String> {
    Ok(type_of(client, tenant, id).await?.unwrap_or_else(|| {
        id.implied_entity_type()
            .map_or(EntityType::Item, EntityType::parse)
    }))
}

/// The tenant's table of names (0078 §3): the registry with the tenant's numbered sources
/// as providers. A source without a number yet (none, once written) is left out.
///
/// # Errors
///
/// If the store fails, or a source clashes with the registry (which the writer prevents).
pub async fn registry_for<C: PgClient>(client: &C, tenant: &str) -> Result<Registry, String> {
    let sources = declared(client, tenant)
        .await?
        .iter()
        .filter_map(EntitySource::to_provider)
        .collect();
    Registry::default_registry()
        .with_sources(sources)
        .map_err(|e| e.to_string())
}
