//! Statements projected through inverse properties (06 §7; 0116): `view.projected_statement`,
//! written by the composition of the entity an asserted statement is on and read by the
//! composition of the entity it names.
//!
//! The rows are tables of the entity projection (step 4), as `entity_ref` is
//! ([`crate::refs`]). Composing an entity on a tenant works out what its local statements
//! project ([`scatter_wikibase_fusion::inverse::project`]), replaces the rows it is the
//! source of ([`write()`]), and queues the composition of each entity whose rows changed
//! ([`queue`]), which the worker does as the entity projection's fan-out. Whatever reads an
//! entity's graphs (`EntityProjection::parts`) reads the rows it is the
//! target of ([`onto`]) as one more contribution, [`GRAPH`], after the local graph. An
//! entity no graph holds has no row of `view.entity` to carry them, so a reader of a keyed
//! entity that is valid and not present asks [`onto`] itself.
//!
//! A change to a declaration or to a role's binding reaches the statements already
//! written through [`reconcile`]: `view.projection_rule` holds the rules last applied,
//! and the entities that use a property whose rules changed are queued.
//!
//! Which pairs are inverses is read from the tenant's resolved view ([`rules`]): the
//! statements, on properties, whose property the tenant binds to the role
//! `inverse-property`. Where the role is unbound nothing is projected, and an entity costs
//! one probe ([`Standing`]).

use std::collections::BTreeMap;

use scatter_log_postgres::PgClient;
use scatter_wikibase_fusion::inverse::{
    KIND, Projected, ROLE_INFERRED_FROM, ROLE_INFERRED_FROM_STATEMENT, ROLE_INVERSE_PROPERTY,
    Rules, declared_inverses, project,
};
use scatter_wikibase_model::entity::{Entity, EntityType};
use scatter_wikibase_model::id::EntityId;
use scatter_wikibase_model::value::DataType;
use scatter_wikibase_model::{Form, Statement};

use crate::backend::PgCx;
use crate::common::{Partitions, indexable};
use crate::entities::EntityProjection;

/// The graph name a target's projected statements contribute under.
pub const GRAPH: &str = "projected/inverse";

/// The entity projection's name in `ops.projection_work`: its fan-out recomposes a key.
const ENTITY_PROJECTION: &str = "entity";

fn sql(e: &tokio_postgres::Error) -> String {
    crate::common::describe(e)
}

/// What one probe says of an entity as a source: the properties the tenant binds to
/// `inverse-property`, and whether the entity has rows it is the source of.
#[derive(Debug, Clone, Default)]
pub struct Standing {
    /// The properties bound to `inverse-property`.
    pub role: Vec<EntityId>,
    /// Whether `view.projected_statement` holds rows the entity is the source of.
    pub has_rows: bool,
}

/// Reads an entity's [`Standing`] on a tenant.
///
/// # Errors
///
/// The database's.
pub async fn standing<C: PgClient>(
    client: &C,
    tenant: &str,
    source: &str,
) -> Result<Standing, String> {
    let row = client
        .query_one(
            "SELECT (SELECT config FROM view.registry
                      WHERE tenant = $1 AND kind = $3 AND code = $4),
                    EXISTS (SELECT 1 FROM view.projected_statement
                             WHERE tenant = $1 AND source_id = $2)",
            &[
                &tenant,
                &source,
                &crate::roles::KIND,
                &ROLE_INVERSE_PROPERTY,
            ],
        )
        .await
        .map_err(|e| sql(&e))?;
    let config: Option<serde_json::Value> = row.get(0);
    let role = config
        .map(|v| crate::roles::properties_of(&v))
        .unwrap_or_default();
    Ok(Standing {
        role: crate::identity::standing_for(client, tenant, role).await?,
        has_rows: row.get(1),
    })
}

/// The tenant's [`Rules`] (06 §7.1, §7.3): each pair of properties a statement on one of
/// them declares inverses, through a property in `role`, with their data types; and the
/// properties bound to `inferred-from` and `inferred-from-statement`.
///
/// The declaring properties are found through `view.entity_ref`, which lists what refers
/// to a role property, and each is read as the tenant resolves it, so a declaration on a
/// mirrored property counts and a suppressed one does not.
///
/// implements 0116 §1
///
/// # Errors
///
/// The database's.
pub async fn rules<C: Partitions>(
    client: &C,
    order: &EntityProjection,
    tenant: &str,
    role: &[EntityId],
) -> Result<Rules, String> {
    let mut out = Rules::default();
    if role.is_empty() {
        return Ok(out);
    }
    let role_ids: Vec<&str> = role.iter().map(EntityId::as_str).collect();
    let declaring = client
        .query(
            "SELECT DISTINCT source_id FROM view.entity_ref
              WHERE tenant IN ($1, '') AND target_id = ANY($2) AND roles & 1 <> 0
              ORDER BY source_id",
            &[&tenant, &role_ids],
        )
        .await
        .map_err(|e| sql(&e))?;
    // A property's data type, read once.
    let mut types: BTreeMap<EntityId, Option<DataType>> = BTreeMap::new();
    let mut pairs: Vec<(EntityId, EntityId)> = Vec::new();
    for row in &declaring {
        let source: String = row.get(0);
        let Ok(id) = EntityId::parse(&source) else {
            continue;
        };
        let Some(current) = crate::read::current(client, order, tenant, &id).await? else {
            continue;
        };
        let property = &current.resolved.entity;
        types.insert(id.clone(), property.datatype.clone());
        // A property a redirect retired is named as a value still, and is what it stands for.
        let others = declared_inverses(property, role);
        for other in crate::identity::standing_for(client, tenant, others).await? {
            pairs.push((id.clone(), other));
        }
    }
    for (a, b) in pairs {
        let a_type = datatype(client, order, tenant, &a, &mut types).await?;
        let b_type = datatype(client, order, tenant, &b, &mut types).await?;
        if let (Some(a_type), Some(b_type)) = (a_type, b_type) {
            out.declare(&a, &a_type, &b, &b_type);
        }
    }
    if out.is_empty() {
        return Ok(out);
    }
    for p in crate::roles::bound(client, tenant, ROLE_INFERRED_FROM).await? {
        if let Some(t) = datatype(client, order, tenant, &p, &mut types).await? {
            out.inferred_from.push((p, t));
        }
    }
    for p in crate::roles::bound(client, tenant, ROLE_INFERRED_FROM_STATEMENT).await? {
        if let Some(t) = datatype(client, order, tenant, &p, &mut types).await?
            && matches!(t, DataType::String | DataType::ExternalId)
        {
            out.inferred_from_statement = Some((p, t));
            break;
        }
    }
    Ok(out)
}

/// A property's data type as the tenant resolves it; `None` where it holds no such
/// property.
async fn datatype<C: Partitions>(
    client: &C,
    order: &EntityProjection,
    tenant: &str,
    property: &EntityId,
    known: &mut BTreeMap<EntityId, Option<DataType>>,
) -> Result<Option<DataType>, String> {
    if let Some(t) = known.get(property) {
        return Ok(t.clone());
    }
    let t = crate::read::current(client, order, tenant, property)
        .await?
        .and_then(|c| c.resolved.entity.datatype);
    known.insert(property.clone(), t.clone());
    Ok(t)
}

/// Whether everyone may read the entity, leaving the tenant's own restriction aside
/// (06 §7.2): a statement on an entity some readers may not see projects nothing, and a
/// private tenant's entities are as private as their targets.
pub(crate) async fn public<C: Partitions>(
    client: &C,
    tenant: &str,
    id: &EntityId,
) -> Result<bool, String> {
    let held = crate::acl_read::Held::read(client, tenant, id.as_str()).await?;
    let chain = crate::acl_read::entity_chain(client, tenant, id.as_str(), &held).await?;
    Ok(open(&chain))
}

/// Whether `chain` keeps nobody from reading what it is the chain of, the tenant's own
/// restriction aside.
pub(crate) fn open(chain: &[scatter_actors::acl::Acl]) -> bool {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_micros()).unwrap_or(u64::MAX));
    let below = chain
        .iter()
        .filter(|a| !matches!(a.target, scatter_actors::acl::Target::Tenant(_)));
    scatter_actors::acl::visibility(below, scatter_actors::Timestamp(now)).is_public()
}

/// What `source`'s local statements project on `tenant`, written: its rows of
/// `view.projected_statement` are replaced, and each entity whose rows changed is queued
/// for composition. `local` is the entity as the tenant's local graph asserts it, `None`
/// where it asserts nothing or the entity is gone. An entity on a tenant that binds no
/// property to `inverse-property`, with no rows of its own, costs the one probe.
///
/// # Errors
///
/// The database's.
pub async fn compose(
    order: &EntityProjection,
    cx: &PgCx,
    tenant: &str,
    source: &EntityId,
    local: Option<&Entity>,
    local_offset: Option<i64>,
) -> Result<u64, String> {
    if tenant.is_empty() {
        return Ok(0);
    }
    let standing = standing(cx, tenant, source.as_str()).await?;
    let projected: Vec<Projected> = match local {
        Some(entity) if !standing.role.is_empty() && may_project(entity) => {
            let rules = rules(cx, order, tenant, &standing.role).await?;
            let mut entity = entity.clone();
            entity.id = source.clone();
            let out = project(&entity, &rules);
            if out.is_empty() || public(cx, tenant, source).await? {
                out
            } else {
                Vec::new()
            }
        }
        _ => Vec::new(),
    };
    if projected.is_empty() && !standing.has_rows {
        return Ok(0);
    }
    let changed = write(
        cx,
        tenant,
        source,
        &projected,
        local_offset.unwrap_or_default(),
    )
    .await?;
    queue(cx, tenant, &changed).await?;
    Ok(u64::try_from(projected.len()).unwrap_or(u64::MAX))
}

/// Whether any of the entity's statements could project: one with an entity as its main
/// value. Most entities of most tenants have none, and the rules are not read for them.
pub(crate) fn may_project(entity: &Entity) -> bool {
    entity.all_statements().any(|s| {
        matches!(
            &s.mainsnak.kind,
            scatter_wikibase_model::SnakKind::Value(
                scatter_wikibase_model::value::DataValue::EntityId(_)
            )
        )
    })
}

/// A statement in the storage form, as `view.projected_statement.statement` holds it.
fn statement_json(target: &EntityId, statement: &Statement) -> String {
    let mut holder = Entity::new(target.clone(), EntityType::parse("item"));
    let property = statement.mainsnak.property.clone();
    holder
        .statements
        .insert(property.clone(), vec![statement.clone()]);
    let value = holder.to_value(Form::Storage);
    value["claims"][property.as_str()][0].to_string()
}

/// Replaces the rows `source` is the source of on `tenant` with `projected`, and returns
/// the targets whose rows were added, removed or changed. A row whose statement is
/// unchanged is left as it is, so composing a source again queues nothing. A statement whose
/// target the index cannot hold beside its ID projects nothing (03 §4.3): no entity has it.
///
/// # Errors
///
/// The database's.
pub async fn write(
    cx: &PgCx,
    tenant: &str,
    source: &EntityId,
    projected: &[Projected],
    source_version: i64,
) -> Result<Vec<String>, String> {
    fn id(p: &Projected) -> &str {
        p.statement.id.as_ref().map_or("", |i| i.canonical_str())
    }
    let projected: Vec<&Projected> = projected
        .iter()
        .filter(|p| indexable(&[p.target.as_str(), id(p)]))
        .collect();
    let targets: Vec<&str> = projected.iter().map(|p| p.target.as_str()).collect();
    let ids: Vec<&str> = projected.iter().map(|p| id(p)).collect();
    let source_statements: Vec<&str> = projected
        .iter()
        .map(|p| p.source_statement.canonical_str())
        .collect();
    let source_properties: Vec<&str> = projected
        .iter()
        .map(|p| p.source_property.as_str())
        .collect();
    let properties: Vec<&str> = projected
        .iter()
        .map(|p| p.statement.mainsnak.property.as_str())
        .collect();
    let statements: Vec<String> = projected
        .iter()
        .map(|p| statement_json(&p.target, &p.statement))
        .collect();
    let rows = cx
        .query(
            "WITH new AS (
                 SELECT t.target_id, t.statement_id, t.source_statement_id, t.source_property,
                        t.property, t.statement::jsonb AS statement
                 FROM unnest($3::text[], $4::text[], $5::text[], $6::text[], $7::text[], $8::text[])
                      AS t(target_id, statement_id, source_statement_id, source_property,
                           property, statement)
             ),
             gone AS (
                 DELETE FROM view.projected_statement p
                 WHERE p.tenant = $1 AND p.source_id = $2
                   AND NOT EXISTS (SELECT 1 FROM new n
                                   WHERE n.target_id = p.target_id
                                     AND n.statement_id = p.statement_id)
                 RETURNING p.target_id
             ),
             put AS (
                 INSERT INTO view.projected_statement
                     (tenant, target_id, statement_id, kind, source_id, source_statement_id,
                      source_property, property, statement, source_version)
                 SELECT $1, target_id, statement_id, $9, $2, source_statement_id,
                        source_property, property, statement, $10
                 FROM new
                 ON CONFLICT (tenant, target_id, statement_id) DO UPDATE SET
                     kind = EXCLUDED.kind, source_id = EXCLUDED.source_id,
                     source_statement_id = EXCLUDED.source_statement_id,
                     source_property = EXCLUDED.source_property, property = EXCLUDED.property,
                     statement = EXCLUDED.statement, source_version = EXCLUDED.source_version
                   WHERE view.projected_statement.statement IS DISTINCT FROM EXCLUDED.statement
                      OR view.projected_statement.source_id <> EXCLUDED.source_id
                 RETURNING target_id
             )
             SELECT DISTINCT target_id FROM (
                 SELECT target_id FROM gone UNION ALL SELECT target_id FROM put
             ) x ORDER BY target_id",
            &[
                &tenant,
                &source.as_str(),
                &targets,
                &ids,
                &source_statements,
                &source_properties,
                &properties,
                &statements,
                &KIND,
                &source_version,
            ],
        )
        .await
        .map_err(|e| sql(&e))?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

/// The entities `source`'s statements are projected onto on `tenant`, as its rows of
/// `view.projected_statement` stand. An erasure reads them before it composes the source
/// again, and composes each in its own unit of work (03 §9.10; 0126 A13).
///
/// # Errors
///
/// The database's.
pub async fn targets_of(cx: &PgCx, tenant: &str, source: &str) -> Result<Vec<String>, String> {
    if tenant.is_empty() {
        return Ok(Vec::new());
    }
    Ok(cx
        .query(
            "SELECT DISTINCT target_id FROM view.projected_statement
              WHERE tenant = $1 AND source_id = $2 ORDER BY target_id",
            &[&tenant, &source],
        )
        .await
        .map_err(|e| sql(&e))?
        .iter()
        .map(|r| r.get(0))
        .collect())
}

/// Queues the composition of `targets` on `tenant` (06 §7.5): tier-2 work the worker does
/// as the entity projection's fan-out, a key at a time and coalesced.
///
/// # Errors
///
/// The database's.
pub async fn queue(cx: &PgCx, tenant: &str, targets: &[String]) -> Result<u64, String> {
    if targets.is_empty() {
        return Ok(0);
    }
    cx.execute(
        "INSERT INTO ops.projection_work (projection, tenant, partition, \"offset\", key)
         SELECT $1, $2, 0, 0, t FROM unnest($3::text[]) t",
        &[&ENTITY_PROJECTION, &tenant, &targets],
    )
    .await
    .map_err(|e| sql(&e))
}

/// The rows projected onto `target` on `tenant`, as `(property, statement)` in the order
/// of their sources: one index probe (06 §7.5). The shared view (`tenant` empty) never
/// has any.
///
/// # Errors
///
/// The database's.
pub async fn rows_onto<C: PgClient>(
    client: &C,
    tenant: &str,
    target: &EntityId,
) -> Result<Vec<(String, serde_json::Value)>, String> {
    if tenant.is_empty() {
        return Ok(Vec::new());
    }
    let rows = client
        .query(
            "SELECT property, statement FROM view.projected_statement
              WHERE tenant = $1 AND target_id = $2
              ORDER BY source_id, statement_id",
            &[&tenant, &target.as_str()],
        )
        .await
        .map_err(|e| sql(&e))?;
    Ok(rows.iter().map(|r| (r.get(0), r.get(1))).collect())
}

/// The rows of [`rows_onto`] as an entity of `entity_type` that holds those statements
/// and nothing else; `None` where there are none.
///
/// # Errors
///
/// A stored statement that does not parse.
pub fn holder(
    target: &EntityId,
    entity_type: &str,
    rows: Vec<(String, serde_json::Value)>,
) -> Result<Option<Entity>, String> {
    if rows.is_empty() {
        return Ok(None);
    }
    let mut claims = serde_json::Map::new();
    for (property, statement) in rows {
        if let serde_json::Value::Array(list) = claims
            .entry(property)
            .or_insert_with(|| serde_json::Value::Array(Vec::new()))
        {
            list.push(statement);
        }
    }
    let holder = serde_json::json!({
        "type": entity_type,
        "id": target.as_str(),
        "claims": claims,
    });
    Entity::from_value(holder)
        .map(|parsed| Some(parsed.entity))
        .map_err(|e| format!("projected statements of `{target}`: {e}"))
}

/// The statements projected onto `target` on `tenant`, as an entity of `entity_type`.
///
/// # Errors
///
/// As [`rows_onto`] and [`holder`].
pub async fn onto<C: PgClient>(
    client: &C,
    tenant: &str,
    target: &EntityId,
    entity_type: &str,
) -> Result<Option<Entity>, String> {
    holder(
        target,
        entity_type,
        rows_onto(client, tenant, target).await?,
    )
}

/// Where one projected statement came from, as the provenance response names it (06 §7.6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Derived {
    /// The projected statement's ID.
    pub statement_id: String,
    /// `inverse`.
    pub kind: String,
    /// The entity the asserted statement is on.
    pub source_id: String,
    /// The asserted statement's ID.
    pub source_statement_id: String,
    /// The asserted statement's property.
    pub source_property: String,
}

/// Where each statement projected onto `target` came from, in statement-ID order.
///
/// # Errors
///
/// The database's.
pub async fn derived_onto<C: PgClient>(
    client: &C,
    tenant: &str,
    target: &EntityId,
) -> Result<Vec<Derived>, String> {
    if tenant.is_empty() {
        return Ok(Vec::new());
    }
    let rows = client
        .query(
            "SELECT statement_id, kind, source_id, source_statement_id, source_property
               FROM view.projected_statement
              WHERE tenant = $1 AND target_id = $2
              ORDER BY statement_id",
            &[&tenant, &target.as_str()],
        )
        .await
        .map_err(|e| sql(&e))?;
    Ok(rows
        .iter()
        .map(|r| Derived {
            statement_id: r.get(0),
            kind: r.get(1),
            source_id: r.get(2),
            source_statement_id: r.get(3),
            source_property: r.get(4),
        })
        .collect())
}

/// The role whose binding switches projection on.
pub const ROLE: &str = ROLE_INVERSE_PROPERTY;

/// Which of `ids` are the source or the target of a projected statement on `tenant`.
///
/// # Errors
///
/// The database's.
pub async fn touched<C: PgClient>(
    client: &C,
    tenant: &str,
    ids: &[&str],
) -> Result<std::collections::BTreeSet<String>, String> {
    let rows = client
        .query(
            "SELECT source_id FROM view.projected_statement
              WHERE tenant = $1 AND source_id = ANY($2)
             UNION
             SELECT target_id FROM view.projected_statement
              WHERE tenant = $1 AND target_id = ANY($2)",
            &[&tenant, &ids],
        )
        .await
        .map_err(|e| sql(&e))?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

/// Whether composing `entity`, the local graph's state of `id`, is the projection's
/// business under `rules`: it is a property, whose statements may declare a rule, or one
/// of its statements projects.
#[must_use]
pub fn concerns(id: &EntityId, entity: &Entity, rules: &Rules) -> bool {
    if entity.entity_type.name() == "property" {
        return true;
    }
    if rules.is_empty() || !may_project(entity) {
        return false;
    }
    let mut entity = entity.clone();
    entity.id = id.clone();
    !project(&entity, rules).is_empty()
}

/// Whether `tenant` projects statements: it binds a property to `inverse-property`, or
/// holds rows or rules from when it did.
///
/// # Errors
///
/// The database's.
pub async fn in_use<C: PgClient>(client: &C, tenant: &str) -> Result<bool, String> {
    if tenant.is_empty() {
        return Ok(false);
    }
    let row = client
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM view.registry
                             WHERE tenant = $1 AND kind = $2 AND code = $3)
                 OR EXISTS (SELECT 1 FROM view.projected_statement WHERE tenant = $1)
                 OR EXISTS (SELECT 1 FROM view.projection_rule WHERE tenant = $1)",
            &[&tenant, &crate::roles::KIND, &ROLE_INVERSE_PROPERTY],
        )
        .await
        .map_err(|e| sql(&e))?;
    Ok(row.get(0))
}

/// The statements projected onto a keyed entity no graph holds (04 §3.3; 06 §7.2): what a
/// reader adds to the empty entity it serves for a valid key. A source's entity that
/// nothing holds may have some too, and is of the type its source declares (05 §6.2).
///
/// # Errors
///
/// As [`onto`].
pub async fn onto_absent_keyed<C: PgClient>(
    client: &C,
    tenant: &str,
    target: &EntityId,
) -> Result<Option<Entity>, String> {
    let rows = rows_onto(client, tenant, target).await?;
    if rows.is_empty() {
        return Ok(None);
    }
    let entity_type = crate::entity_sources::type_or_implied(client, tenant, target).await?;
    holder(target, entity_type.name(), rows)
}

/// The key, in the entity projection's queue, of the work that is not an entity's
/// composition but [`reconcile`]: no entity ID starts with `!`.
pub const RECONCILE_KEY: &str = "!projection-rules";

/// Whether a role's binding decides what is projected or what a projected statement
/// says.
#[must_use]
pub fn is_projection_role(role: &str) -> bool {
    [
        ROLE_INVERSE_PROPERTY,
        ROLE_INFERRED_FROM,
        ROLE_INFERRED_FROM_STATEMENT,
    ]
    .contains(&role)
}

/// A projection role's binding changed on `tenant` (06 §7.5): the rules are reconciled
/// by the worker, since the registry projection that sees the record composes nothing;
/// and where the binding is one the added reference is built from, every entity that
/// projects a statement is queued, since each of its projected statements changes.
///
/// # Errors
///
/// The database's.
pub async fn role_changed(cx: &PgCx, tenant: &str, role: &str) -> Result<u64, String> {
    if tenant.is_empty() || !is_projection_role(role) {
        return Ok(0);
    }
    if role == ROLE_INVERSE_PROPERTY {
        return queue(cx, tenant, &[RECONCILE_KEY.to_string()]).await;
    }
    cx.execute(
        "INSERT INTO ops.projection_work (projection, tenant, partition, \"offset\", key)
         SELECT $1, $2, 0, 0, s.source_id
           FROM (SELECT DISTINCT source_id FROM view.projected_statement WHERE tenant = $2) s",
        &[&ENTITY_PROJECTION, &tenant],
    )
    .await
    .map_err(|e| sql(&e))
}

/// An ACL was written, changed or retired on `tenant` (06 §7.2): the entities whose
/// statements it may hide or show again are queued, so that what a hidden entity projects
/// is withdrawn when the restriction is applied and comes back when it is lifted, and not
/// only when the entity is next composed. An entity's own ACL queues the entity; a set's,
/// its members, both those the record leaves it and `former`, the entities it had before
/// the record replaced them; a namespace's or a graph's, every entity that projects a
/// statement or uses a property with a rule. The tenant's own ACL queues nothing: a
/// private tenant's entities are as private as their targets ([`compose`]).
///
/// Answers with the entities a statement was withdrawn from, whose answers named what the
/// restriction hides: the dispatch of the hiding makes them stale (0116 A8; 0126 A49). A
/// namespace's and a graph's name none, since the restriction itself makes everything
/// under the tenant stale.
///
/// This is the `inverse` handler of a hiding (03 §9.10), which the projection that
/// writes `view.acl` and a set's members calls once it has written them.
///
/// implements 0116 §2 rule 6 (A6)
///
/// # Errors
///
/// The database's.
pub async fn acl_changed(
    cx: &PgCx,
    tenant: &str,
    target: &scatter_actors::acl::Target,
    restricts_read: bool,
    former: &[String],
) -> Result<Vec<String>, String> {
    use scatter_actors::acl::Target;
    if tenant.is_empty() || !in_use(cx, tenant).await? {
        return Ok(Vec::new());
    }
    // A set's members as they were: one the record took out of the set is no longer
    // among its rows, and what it projects is shown again.
    queue(cx, tenant, former).await?;
    // What the ACL now hides is withdrawn here, in the transaction that applies it, so
    // that no read finds a row between the restriction and the composition queued below
    // (0116 A6). An entity's own ACL is tested as composition tests it; a wider one that
    // restricts `read` takes the rows of everything it could enclose, and composition
    // writes back those that still project.
    let mut withdrawn = Vec::new();
    if restricts_read {
        withdrawn = match target {
            Target::Entity(id) => {
                let hidden = match EntityId::parse(id) {
                    Ok(id) => !public(cx, tenant, &id).await?,
                    Err(_) => true,
                };
                if hidden {
                    withdraw(cx, tenant, "p.source_id = $2", &id).await?
                } else {
                    Vec::new()
                }
            }
            Target::Set(set) => {
                let set = i64::try_from(*set).map_err(|e| e.to_string())?;
                withdraw(
                    cx,
                    tenant,
                    "p.source_id IN (SELECT m.id FROM view.set_member m
                                      WHERE m.tenant = $1 AND m.set_id = $2 AND m.kind = 'entity')",
                    &set,
                )
                .await?
            }
            // Every row of the tenant, whose targets are not named: the tenant's visibility
            // epoch and its tag reach every one of them (03 §9.6; `crate::moderation`).
            Target::Namespace(_) | Target::Graph(_) => {
                withdraw(cx, tenant, "$2", &true).await?;
                Vec::new()
            }
            _ => Vec::new(),
        };
    }
    match target {
        Target::Entity(id) => {
            queue(cx, tenant, std::slice::from_ref(id)).await?;
        }
        Target::Set(set) => {
            let set = i64::try_from(*set).map_err(|e| e.to_string())?;
            cx.execute(
                "INSERT INTO ops.projection_work (projection, tenant, partition, \"offset\", key)
                 SELECT $1, $2, 0, 0, m.id FROM view.set_member m
                  WHERE m.tenant = $2 AND m.set_id = $3 AND m.kind = 'entity'",
                &[&ENTITY_PROJECTION, &tenant, &set],
            )
            .await
            .map_err(|e| sql(&e))?;
        }
        Target::Namespace(_) | Target::Graph(_) => {
            cx.execute(
                "INSERT INTO ops.projection_work (projection, tenant, partition, \"offset\", key)
                 SELECT $1, $2, 0, 0, u.source_id FROM (
                     SELECT e.source_id FROM view.entity_ref e
                      WHERE e.tenant = $2 AND e.roles & 1 <> 0
                        AND e.target_id IN (SELECT property FROM view.projection_rule
                                             WHERE tenant = $2)
                     UNION
                     SELECT p.source_id FROM view.projected_statement p WHERE p.tenant = $2
                 ) u",
                &[&ENTITY_PROJECTION, &tenant],
            )
            .await
            .map_err(|e| sql(&e))?;
        }
        _ => {}
    }
    Ok(withdrawn)
}

/// Deletes the rows of `view.projected_statement` on `tenant` whose source matches
/// `filter` (over `p`, with `$2` bound to `param`), and queues the composition of each
/// entity they were projected onto, whose derived rows still hold them. Answers with
/// those entities.
async fn withdraw(
    cx: &PgCx,
    tenant: &str,
    filter: &str,
    param: &(dyn tokio_postgres::types::ToSql + Sync),
) -> Result<Vec<String>, String> {
    let rows = cx
        .query(
            &format!(
                "WITH gone AS (DELETE FROM view.projected_statement p
                                WHERE p.tenant = $1 AND {filter} RETURNING p.target_id)
                 SELECT DISTINCT target_id FROM gone"
            ),
            &[&tenant, param],
        )
        .await
        .map_err(|e| sql(&e))?;
    let targets: Vec<String> = rows.iter().map(|r| r.get(0)).collect();
    queue(cx, tenant, &targets).await?;
    Ok(targets)
}

/// Whether composing `id` on `tenant` may have changed the rules: the tenant projects
/// statements, or the rules name the entity.
async fn may_rule<C: PgClient>(client: &C, tenant: &str) -> Result<bool, String> {
    let row = client
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM view.registry
                             WHERE tenant = $1 AND kind = $2 AND code = $3)
                 OR EXISTS (SELECT 1 FROM view.projection_rule WHERE tenant = $1)",
            &[&tenant, &crate::roles::KIND, &ROLE_INVERSE_PROPERTY],
        )
        .await
        .map_err(|e| sql(&e))?;
    Ok(row.get(0))
}

/// A property was composed or removed on `tenant`: [`reconcile`], where the tenant has
/// rules or could have. Called after the property's own rows are written, since the
/// declarations are found through `view.entity_ref`.
///
/// # Errors
///
/// As [`reconcile`].
pub async fn property_composed(
    order: &EntityProjection,
    cx: &PgCx,
    tenant: &str,
) -> Result<u64, String> {
    if tenant.is_empty() || !may_rule(cx, tenant).await? {
        return Ok(0);
    }
    reconcile(order, cx, tenant).await
}

/// An entity was removed on `tenant`: [`reconcile`], where the rules name it.
///
/// # Errors
///
/// As [`reconcile`].
pub async fn property_removed(
    order: &EntityProjection,
    cx: &PgCx,
    tenant: &str,
    id: &EntityId,
) -> Result<u64, String> {
    if tenant.is_empty() {
        return Ok(0);
    }
    let named: bool = cx
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM view.projection_rule
                             WHERE tenant = $1 AND (property = $2 OR other = $2))",
            &[&tenant, &id.as_str()],
        )
        .await
        .map_err(|e| sql(&e))?
        .get(0);
    if named {
        reconcile(order, cx, tenant).await
    } else {
        Ok(0)
    }
}

/// Brings `view.projection_rule` to the rules the tenant's declarations and role binding
/// give now, and queues the composition of every entity of the tenant that uses a
/// property whose rules changed (06 §7.5; implements 0116 §5 rule 3 (A2)): adding,
/// removing, deprecating or suppressing a declaration, and binding, rebinding or
/// unbinding the role, each reach the statements already written this way. The queue is
/// the batch and its lag the progress. Returns how many entities were queued.
///
/// # Errors
///
/// The database's.
pub async fn reconcile(order: &EntityProjection, cx: &PgCx, tenant: &str) -> Result<u64, String> {
    if tenant.is_empty() {
        return Ok(0);
    }
    let role = crate::roles::bound(cx, tenant, ROLE_INVERSE_PROPERTY).await?;
    let rules = rules(cx, order, tenant, &role).await?;
    let mut pairs = rules.pairs();
    pairs.retain(|(a, b)| indexable(&[a.as_str(), b.as_str()]));
    let properties: Vec<&str> = pairs.iter().map(|(a, _)| a.as_str()).collect();
    let others: Vec<&str> = pairs.iter().map(|(_, b)| b.as_str()).collect();
    // The rows replaced, the properties whose rows changed, and the entities whose
    // statements use one, queued: one statement. A use is a main snak's property in a
    // row of the tenant's, or a statement already projected from.
    cx.execute(
        "WITH new AS (
             SELECT * FROM unnest($3::text[], $4::text[]) AS t(property, other)
         ),
         gone AS (
             DELETE FROM view.projection_rule r
              WHERE r.tenant = $1 AND r.kind = $2
                AND NOT EXISTS (SELECT 1 FROM new n
                                 WHERE n.property = r.property AND n.other = r.other)
             RETURNING r.property
         ),
         put AS (
             INSERT INTO view.projection_rule (tenant, kind, property, other)
             SELECT $1, $2, property, other FROM new
             ON CONFLICT DO NOTHING
             RETURNING property
         ),
         changed AS (SELECT property FROM gone UNION SELECT property FROM put),
         users AS (
             SELECT e.source_id FROM view.entity_ref e
              WHERE e.tenant = $1 AND e.roles & 1 <> 0
                AND e.target_id IN (SELECT property FROM changed)
             UNION
             SELECT p.source_id FROM view.projected_statement p
              WHERE p.tenant = $1 AND p.source_property IN (SELECT property FROM changed)
         )
         INSERT INTO ops.projection_work (projection, tenant, partition, \"offset\", key)
         SELECT $5, $1, 0, 0, source_id FROM users",
        &[&tenant, &KIND, &properties, &others, &ENTITY_PROJECTION],
    )
    .await
    .map_err(|e| sql(&e))
}

/// Removes a tenant's rows, for a rebuild of the entity projection.
///
/// # Errors
///
/// The database's.
pub async fn reset(cx: &PgCx, tenant: &str) -> Result<(), String> {
    // The rules go too: a rebuild composes a statement's entity before or after the
    // property that declares its inverse, and the rules reappearing queue the former.
    for statement in [
        "DELETE FROM view.projected_statement WHERE tenant = $1",
        "DELETE FROM view.projection_rule WHERE tenant = $1",
    ] {
        cx.execute(statement, &[&tenant])
            .await
            .map_err(|e| sql(&e))?;
    }
    Ok(())
}
