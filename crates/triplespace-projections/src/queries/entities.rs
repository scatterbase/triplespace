//! Entities: `view.entity`, `view.term`, `view.entity_ref`, `view.entity_ref_count` and
//! `view.entity_source`.
//!
//! **The entity-visible predicate is [`readable`]**: the four conditions a list of
//! entities puts on a row for a viewer (09 §5.3, §9.2), written once and used by every
//! statement here that lists or finds entities. A handler that has an entity in hand
//! decides it with its chain ([`crate::acl_read::Viewer::entity`]); these are for the
//! lists, whose limits must count visible rows (09 §9.3).

use scatter_log_postgres::PgClient;
use tokio_postgres::Error;

use crate::acl_read::{Hidden, held_in};

/// Whether none of the graphs that hold a record of the entity `$id` is among the graphs
/// in the array parameter `$graphs`: the filter a restricted graph puts on an entity
/// query (09 §5.3, §9.2; 03 §11.6). An entity held in two graphs is fused from both, so a
/// restriction on either leaves it out, as its chain reads ([`crate::acl_read::Held`]).
/// The graphs are read from `view.entity_source` by its primary key on the tenant (`$1`);
/// an entity no graph holds is under no graph's restriction. Nothing is read when no
/// graph is hidden.
#[must_use]
pub fn graph_filter(id: &str, graphs: &str) -> String {
    format!(
        "(cardinality({graphs}::text[]) = 0 OR NOT {})",
        held_in(id, "$1", graphs)
    )
}

/// The condition that a row of `view.entity` under `alias` is one this viewer may read,
/// short of the tenant's and the entity namespaces' own restrictions, which empty the
/// list before it is asked ([`Hidden::every_entity`]): it is not deleted, not hidden by
/// ID or set, not of a hidden type, and held by no hidden graph. `ids`, `types` and
/// `graphs` name the parameters that carry [`Hidden::entity_ids`],
/// [`Hidden::entity_types`] and [`Hidden::graph_list`]; the tenant is `$1`.
// implements 0056 §8 (A31)
#[must_use]
pub fn readable(alias: &str, ids: &str, types: &str, graphs: &str) -> String {
    format!(
        "NOT {alias}.deleted AND NOT ({alias}.id = ANY({ids})) \
         AND NOT ({alias}.type = ANY({types})) AND {}",
        graph_filter(&format!("{alias}.id"), graphs)
    )
}

/// Whether the tenant itself holds a row for an entity: a mirror's row is the provider's.
///
/// # Errors
///
/// The database's.
pub async fn held_by_tenant<C: PgClient>(
    client: &C,
    tenant: &str,
    id: &str,
) -> Result<bool, Error> {
    Ok(client
        .query_opt(
            "SELECT 1 FROM view.entity WHERE tenant = $1 AND id = $2",
            &[&tenant, &id],
        )
        .await?
        .is_some())
}

/// Every graph but `local` that holds a current record for an entity, the tenant's and
/// the instance's, with that record's offset (`view.entity_source`).
///
/// # Errors
///
/// The database's.
pub async fn sources_of<C: PgClient>(
    client: &C,
    tenant: &str,
    id: &str,
) -> Result<Vec<(String, i64)>, Error> {
    Ok(client
        .query(
            "SELECT graph, \"offset\" FROM view.entity_source
             WHERE tenant IN ($1, '') AND entity_id = $2 AND graph <> 'local'",
            &[&tenant, &id],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect())
}

/// Those of `ids` whose entity is kept whole through compaction: `retention` `retain`
/// (0013 §3).
///
/// # Errors
///
/// The database's.
pub async fn retained<C: PgClient>(
    client: &C,
    ids: &[String],
) -> Result<std::collections::BTreeSet<String>, Error> {
    if ids.is_empty() {
        return Ok(std::collections::BTreeSet::new());
    }
    Ok(client
        .query(
            "SELECT DISTINCT id FROM view.entity WHERE id = ANY($1) AND retention = 'retain'",
            &[&ids],
        )
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect())
}

/// Whether a statement the tenant's statements project onto an entity (06 §7.6) has this
/// ID.
///
/// # Errors
///
/// The database's.
pub async fn projected_statement<C: PgClient>(
    client: &C,
    tenant: &str,
    id: &str,
    statement: &str,
) -> Result<bool, Error> {
    Ok(client
        .query_opt(
            "SELECT 1 FROM view.projected_statement
             WHERE tenant = $1 AND target_id = $2 AND statement_id = $3",
            &[&tenant, &id, &statement],
        )
        .await?
        .is_some())
}

/// The entity of the tenant's own whose page has this ID, deleted or not.
///
/// # Errors
///
/// The database's.
pub async fn own_id_of_page<C: PgClient>(
    client: &C,
    tenant: &str,
    page_id: u64,
) -> Result<Option<String>, Error> {
    let row = client
        .query_opt(
            "SELECT id FROM view.entity WHERE tenant = $1 AND page_id = $2",
            &[&tenant, &i64::try_from(page_id).unwrap_or(i64::MAX)],
        )
        .await?;
    Ok(row.map(|r| r.get(0)))
}

/// The entity whose page has this ID, the tenant's before a mirrored one, if it is not
/// deleted. Whoever asks: the caller decides the entity's chain before it tells it.
///
/// # Errors
///
/// The database's.
pub async fn id_of_page<C: PgClient>(
    client: &C,
    tenant: &str,
    page_id: i64,
) -> Result<Option<String>, Error> {
    let row = client
        .query_opt(
            "SELECT id FROM view.entity WHERE tenant IN ($1, '') AND page_id = $2 AND NOT deleted
             ORDER BY (tenant = $1) DESC LIMIT 1",
            &[&tenant, &page_id],
        )
        .await?;
    Ok(row.map(|r| r.get(0)))
}

/// An entity's latest local revision and the size of its resolved view, the tenant's row
/// before a mirrored one. For an entity the caller has already decided.
///
/// # Errors
///
/// The database's.
pub async fn revision_and_size<C: PgClient>(
    client: &C,
    tenant: &str,
    id: &str,
) -> Result<Option<(Option<i64>, i32)>, Error> {
    let row = client
        .query_opt(
            "SELECT local_revid, resolved_size FROM view.entity
             WHERE tenant IN ($1, '') AND id = $2
             ORDER BY (tenant = $1) DESC LIMIT 1",
            &[&tenant, &id],
        )
        .await?;
    Ok(row.map(|r| (r.get(0), r.get(1))))
}

/// Those of `ids` this viewer may read.
///
/// # Errors
///
/// The database's.
pub async fn readable_among<C: PgClient>(
    client: &C,
    tenant: &str,
    hidden: &Hidden,
    ids: &[String],
) -> Result<Vec<String>, Error> {
    if ids.is_empty() || hidden.every_entity() {
        return Ok(Vec::new());
    }
    Ok(client
        .query(
            &format!(
                "SELECT e.id FROM view.entity e
                 WHERE e.tenant IN ($1, '') AND e.id = ANY($2) AND {}",
                readable("e", "$3", "$4", "$5")
            ),
            &[
                &tenant,
                &ids,
                &hidden.entity_ids(),
                &hidden.entity_types(),
                &hidden.graph_list(),
            ],
        )
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect())
}

/// The labels of some entities in one language, a mirrored row's before the tenant's own,
/// so that the last of an ID is the tenant's. For entities the caller has already decided
/// ([`readable_among`]): a hidden entity's label would name it.
///
/// # Errors
///
/// The database's.
pub async fn labels_in<C: PgClient>(
    client: &C,
    tenant: &str,
    ids: &[&String],
    lang: &str,
) -> Result<Vec<(String, String)>, Error> {
    Ok(client
        .query(
            "SELECT entity_id, text FROM view.term
             WHERE tenant IN ($1, '') AND entity_id = ANY($2) AND kind = 1 AND lang = $3
             ORDER BY (tenant = $1)",
            &[&tenant, &ids, &lang],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect())
}

/// An entity a search found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    /// The entity's ID: its cluster's canonical member where the viewer may read it.
    pub id: String,
    /// Its type: `item`, `property`, `domain`, …
    pub entity_type: String,
    /// Its page ID.
    pub page_id: i64,
    /// Whether an alias matched, rather than a label.
    pub alias: bool,
    /// The language of the text that matched.
    pub lang: String,
    /// The text that matched.
    pub text: String,
    /// The label to display, `(language, text)`, in the first language of the chain
    /// that has one.
    pub label: Option<(String, String)>,
    /// The description to display, likewise.
    pub description: Option<(String, String)>,
}

/// How many matching terms a prefix search reads before it ranks them.
pub const CANDIDATES: i64 = 2000;

/// The entities of `types` this viewer may read with a label or alias that begins with
/// `search` in a language of `chain`, from `offset`, at most `limit`; and whether there
/// are more. One per cluster, the best first: an exact match, then the most referred to,
/// then the shortest text.
///
/// # Errors
///
/// The database's.
#[allow(clippy::too_many_arguments)]
pub async fn hits<C: PgClient>(
    client: &C,
    tenant: &str,
    hidden: &Hidden,
    chain: &[String],
    search: &str,
    types: &[String],
    limit: u32,
    offset: u32,
) -> Result<(Vec<Hit>, bool), Error> {
    if hidden.every_entity() || search.trim().is_empty() {
        return Ok((Vec::new(), false));
    }
    let (e, x) = (
        readable("e", "$7", "$8", "$11"),
        readable("x", "$7", "$8", "$11"),
    );
    let rows = client
        .query(
            &format!(
                "WITH m AS (
               SELECT t.entity_id, t.kind, t.lang, t.text, lower(t.text) = $4 AS exact
               FROM view.term t
               WHERE t.tenant IN ($1, '') AND t.kind IN (1, 3) AND t.lang = ANY($2)
                 AND lower(t.text) LIKE $3
               ORDER BY exact DESC, length(t.text), t.entity_id
               LIMIT $9
             ), c AS (
               SELECT DISTINCT ON (r.id) r.id, r.type, r.page_id, m.kind, m.lang, m.text, m.exact,
                      e.cluster_id AS cluster
               FROM m
               JOIN view.entity e ON e.id = m.entity_id AND e.tenant IN ($1, '')
                 AND (e.tenant = $1 OR NOT EXISTS (
                   SELECT 1 FROM view.entity o WHERE o.tenant = $1 AND o.id = e.id))
                 AND e.type = ANY($5) AND {e}
               JOIN LATERAL (
                 SELECT x.id, x.type, x.page_id FROM view.entity x
                 WHERE x.tenant IN ($1, '') AND x.id IN (e.canonical_id, e.id) AND {x}
                 ORDER BY (x.id = e.canonical_id) DESC, (x.tenant = $1) DESC
                 LIMIT 1) r ON true
               ORDER BY r.id, m.exact DESC, m.kind, array_position($2, m.lang), length(m.text)
             )
             SELECT c.id, c.type, c.page_id, c.kind, c.lang, c.text
             FROM c
             ORDER BY c.exact DESC,
                      (SELECT coalesce(sum(n.refs), 0) FROM view.entity_ref_count n
                       WHERE n.tenant IN ($1, '')
                         AND n.target_id = ANY(c.id || CASE WHEN c.cluster IS NULL
                               THEN ARRAY[]::text[]
                               ELSE ARRAY(SELECT x.id FROM view.entity x
                                          WHERE x.tenant IN ($1, '')
                                            AND x.cluster_id = c.cluster)
                             END)) DESC,
                      length(c.text), c.kind, c.id
             LIMIT $6 OFFSET $10"
            ),
            &[
                &tenant,
                &chain,
                &super::pages::prefix_pattern(search),
                &search.to_lowercase(),
                &types,
                &i64::from(limit + 1),
                &hidden.entity_ids(),
                &hidden.entity_types(),
                &CANDIDATES,
                &i64::from(offset),
                &hidden.graph_list(),
            ],
        )
        .await?;
    let more = rows.len() > limit as usize;
    let mut out = Vec::new();
    for r in rows.iter().take(limit as usize) {
        let id: String = r.get(0);
        let (label, description) = display_terms(client, tenant, &id, chain).await?;
        out.push(Hit {
            id,
            entity_type: r.get(1),
            page_id: r.get(2),
            alias: r.get::<_, i16>(3) == 3,
            lang: r.get(4),
            text: r.get(5),
            label,
            description,
        });
    }
    Ok((out, more))
}

/// The label and description to display for an entity, each `(language, text)` in the
/// first language of `languages` that has one. For an entity the caller has already
/// decided.
///
/// # Errors
///
/// The database's.
pub async fn display_terms<C: PgClient>(
    client: &C,
    tenant: &str,
    id: &str,
    languages: &[String],
) -> Result<(Option<(String, String)>, Option<(String, String)>), Error> {
    let rows = client
        .query(
            "SELECT kind, lang, text FROM view.term
             WHERE tenant IN ($1, '') AND entity_id = $2 AND kind IN (1, 2) AND lang = ANY($3)
             ORDER BY kind, array_position($3, lang), tenant DESC",
            &[&tenant, &id, &languages],
        )
        .await?;
    let mut label = None;
    let mut description = None;
    for r in rows {
        let kind: i16 = r.get(0);
        let pair = (r.get::<_, String>(1), r.get::<_, String>(2));
        match kind {
            1 if label.is_none() => label = Some(pair),
            2 if description.is_none() => description = Some(pair),
            _ => {}
        }
    }
    Ok((label, description))
}

/// Those of `ids` this viewer may read, each with its type and page ID, the tenant's row
/// before a mirrored one.
///
/// # Errors
///
/// The database's.
pub async fn readable_rows<C: PgClient>(
    client: &C,
    tenant: &str,
    hidden: &Hidden,
    ids: &[&String],
) -> Result<Vec<(String, String, i64)>, Error> {
    if ids.is_empty() || hidden.every_entity() {
        return Ok(Vec::new());
    }
    Ok(client
        .query(
            &format!(
                "SELECT DISTINCT ON (e.id) e.id, e.type, e.page_id FROM view.entity e
                 WHERE e.tenant IN ($1, '') AND e.id = ANY($2) AND {}
                 ORDER BY e.id, (e.tenant = $1) DESC",
                readable("e", "$3", "$4", "$5")
            ),
            &[
                &tenant,
                &ids,
                &hidden.entity_ids(),
                &hidden.entity_types(),
                &hidden.graph_list(),
            ],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect())
}

/// The entity to name for `id`, if this viewer may read it: its cluster's canonical member
/// where the viewer may read that, else itself. Its ID and type.
///
/// # Errors
///
/// The database's.
pub async fn canonical_readable<C: PgClient>(
    client: &C,
    tenant: &str,
    hidden: &Hidden,
    id: &str,
) -> Result<Option<(String, String)>, Error> {
    if hidden.every_entity() {
        return Ok(None);
    }
    let (e, x) = (
        readable("e", "$3", "$4", "$5"),
        readable("x", "$3", "$4", "$5"),
    );
    let row = client
        .query_opt(
            &format!(
                "SELECT r.id, r.type
                 FROM view.entity e
                 JOIN LATERAL (
                   SELECT x.id, x.type FROM view.entity x
                   WHERE x.tenant IN ($1, '') AND x.id IN (e.canonical_id, e.id) AND {x}
                   ORDER BY (x.id = e.canonical_id) DESC, (x.tenant = $1) DESC
                   LIMIT 1) r ON true
                 WHERE e.tenant IN ($1, '') AND e.id = $2 AND {e}
                 ORDER BY (e.tenant = $1) DESC
                 LIMIT 1"
            ),
            &[
                &tenant,
                &id,
                &hidden.entity_ids(),
                &hidden.entity_types(),
                &hidden.graph_list(),
            ],
        )
        .await?;
    Ok(row.map(|r| (r.get(0), r.get(1))))
}

/// An entity that refers to another.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Referrer {
    /// The referring entity.
    pub id: String,
    /// The roles it refers in, as bits.
    pub roles: i16,
    /// Its type.
    pub entity_type: String,
}

/// The entities this viewer may read that refer to any of `targets`, by ID after `after`,
/// at most `limit`, less the targets themselves.
///
/// Each `(tenant, target)` pair is read in index order up to `limit`, and the pages merged,
/// so a target referred to by every entity costs a page and not a sort of all its rows.
///
/// # Errors
///
/// The database's.
pub async fn referrers<C: PgClient>(
    client: &C,
    tenant: &str,
    hidden: &Hidden,
    targets: &[String],
    after: &str,
    limit: i64,
) -> Result<Vec<Referrer>, Error> {
    if hidden.every_entity() || targets.is_empty() {
        return Ok(Vec::new());
    }
    let graph = graph_filter("r.source_id", "$7");
    let rows = client
        .query(
            &format!(
                "SELECT s.source_id, bit_or(s.roles)::smallint, min(s.type)
                 FROM unnest($2::text[]) AS t(target)
                 CROSS JOIN (SELECT DISTINCT x FROM unnest(ARRAY[$1, '']) AS u(x)) AS ten(slug)
                 CROSS JOIN LATERAL (
                   SELECT r.source_id, r.roles, e.type
                   FROM view.entity_ref r
                   JOIN LATERAL (
                     SELECT x.type, x.deleted FROM view.entity x
                     WHERE x.id = r.source_id AND x.tenant IN ($1, '')
                     ORDER BY (x.tenant = $1) DESC LIMIT 1) e ON true
                   WHERE r.tenant = ten.slug AND r.target_id = t.target AND r.source_id > $3
                     AND NOT (r.source_id = ANY($2))
                     AND (r.tenant = $1 OR NOT EXISTS (
                       SELECT 1 FROM view.entity o WHERE o.tenant = $1 AND o.id = r.source_id))
                     AND NOT e.deleted
                     AND NOT (r.source_id = ANY($5)) AND NOT (e.type = ANY($6)) AND {graph}
                   ORDER BY r.source_id
                   LIMIT $4) s
                 GROUP BY s.source_id
                 ORDER BY s.source_id
                 LIMIT $4"
            ),
            &[
                &tenant,
                &targets,
                &after,
                &limit,
                &hidden.entity_ids(),
                &hidden.entity_types(),
                &hidden.graph_list(),
            ],
        )
        .await?;
    Ok(rows
        .iter()
        .map(|r| Referrer {
            id: r.get(0),
            roles: r.get(1),
            entity_type: r.get(2),
        })
        .collect())
}

/// An entity the instance holds, as a link to it is labelled.
#[derive(Debug, Clone)]
pub struct Labelled {
    /// The entity.
    pub id: String,
    /// Whether the row serving it is the shared one, a mirrored entity's.
    pub shared: bool,
    /// Its type.
    pub entity_type: Option<String>,
    /// Every graph that holds a record of it.
    pub graphs: Vec<String>,
    /// Its label, `(language, text)`, in the first language of the chain that has one:
    /// its own before its cluster's.
    pub label: Option<(String, String)>,
}

/// Those of `ids` the instance holds, each with how it is held and its label in the first
/// language of `chain` that has one: the tenant's own row over the shared one, the
/// entity's own label over its cluster's. Every one, whoever asks: the caller decides
/// each with what is returned ([`crate::acl_read::Held::stored`]) before it tells a label.
///
/// # Errors
///
/// The database's.
pub async fn labelled<C: PgClient>(
    client: &C,
    tenant: &str,
    ids: &[String],
    chain: &[String],
) -> Result<Vec<Labelled>, Error> {
    let rows = client
        .query(
            "SELECT a.id, e.tenant = '' AS shared,
                    ARRAY(SELECT s.graph FROM view.entity_source s
                          WHERE s.entity_id = a.id AND s.tenant IN ($1, '')) AS graphs,
                    e.type,
                    t.lang, t.text
             FROM unnest($2::text[]) AS a(id)
             JOIN LATERAL (
               SELECT x.tenant, x.cluster_id, x.canonical_id, x.type FROM view.entity x
               WHERE x.id = a.id AND x.tenant IN ($1, '') AND NOT x.deleted
               ORDER BY (x.tenant = $1) DESC LIMIT 1) e ON true
             LEFT JOIN LATERAL (
               SELECT x.lang, x.text FROM view.term x
               WHERE x.tenant IN ($1, '') AND x.kind = 1 AND x.lang = ANY($3)
                 AND x.entity_id = ANY(
                   ARRAY[a.id, e.canonical_id] || CASE WHEN e.cluster_id IS NULL
                     THEN ARRAY[]::text[]
                     ELSE ARRAY(SELECT m.id FROM view.entity m
                                WHERE m.cluster_id = e.cluster_id AND m.tenant IN ($1, '')
                                  AND NOT m.deleted)
                   END)
               ORDER BY array_position($3, x.lang), (x.entity_id = a.id) DESC,
                        (x.entity_id = e.canonical_id) DESC, (x.tenant = $1) DESC, x.entity_id
               LIMIT 1) t ON true",
            &[&tenant, &ids, &chain],
        )
        .await?;
    Ok(rows
        .iter()
        .map(|r| Labelled {
            id: r.get(0),
            shared: r.get(1),
            graphs: r.get(2),
            entity_type: r.get(3),
            label: r
                .get::<_, Option<String>>(4)
                .zip(r.get::<_, Option<String>>(5)),
        })
        .collect())
}

/// How many entities a graph holds whose ID is `prefix` followed by digits, counted up to
/// `cap`: the size of a mirrored type. `WDQ` must not count `WDQX…` of another type.
///
/// # Errors
///
/// The database's.
pub async fn held_with_prefix<C: PgClient>(
    client: &C,
    tenant: &str,
    graph: &str,
    prefix: &str,
    cap: i64,
) -> Result<i64, Error> {
    Ok(client
        .query_one(
            "SELECT count(*) FROM (SELECT 1 FROM view.entity_source
                                   WHERE tenant = $1 AND graph = $2
                                     AND entity_id LIKE $3 || '%'
                                     AND substr(entity_id, length($3) + 1) ~ '^[0-9]+$'
                                   LIMIT $4) q",
            &[&tenant, &graph, &prefix, &cap],
        )
        .await?
        .get(0))
}

/// Those of `ids` that are held in the mirror partition `partition` (its database form):
/// the rows of `view.mirror_hold` that are not released (01 §5.4; 0006 A66).
///
/// # Errors
///
/// The database's.
pub async fn held<C: PgClient>(
    client: &C,
    partition: i64,
    ids: &[String],
) -> Result<Vec<String>, Error> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    Ok(client
        .query(
            "SELECT entity_id FROM view.mirror_hold
             WHERE partition = $1 AND entity_id = ANY($2) AND NOT released",
            &[&partition, &ids],
        )
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect())
}
