//! Entities: `view.entity`, `view.term`, `view.entity_ref`, `view.entity_ref_count` and
//! `view.entity_source`.
//!
//! **The entity-visible predicate is [`readable`]**: the four conditions a list of
//! entities puts on a row for a viewer (09 §5.3, §9.2), written once and used by every
//! statement here that lists or finds entities. A handler that has an entity in hand
//! decides it with its chain ([`crate::acl_read::Viewer::entity`]); these are for the
//! lists, whose limits must count visible rows (09 §9.3).

use scatter_log_postgres::PgClient;
use scatter_wikibase_changeset::Retention;
use tokio_postgres::Error;

use crate::acl_read::{Former, Hidden, former_type, held_in, row_of_type, taken_from};
use crate::activity::visibility;
use crate::common::{describe, parse_surrogate_key, surrogate_key};
use crate::revision_state::decode;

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
/// ID or set, not of a hidden type nor what is left of an entity of one
/// ([`crate::acl_read::row_of_type`]), and held by no hidden graph. `ids`, `types` and
/// `graphs` name the parameters that carry [`Hidden::entity_ids`],
/// [`Hidden::entity_types`] and [`Hidden::graph_list`]; the tenant is `$1`.
// implements 0056 §8 (A31)
#[must_use]
pub fn readable(alias: &str, ids: &str, types: &str, graphs: &str) -> String {
    format!(
        "NOT {alias}.deleted AND NOT ({alias}.id = ANY({ids})) AND NOT {} AND {}",
        row_of_type(alias, types),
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

/// Those of a mirror's record keys whose entity some tenant keeps whole through compaction:
/// `retention` `retain` (0013 §3, A125). A key names its entity by ID, or a keyed entity by
/// its surrogate (04 §3.4). The policy is read from the entity's row and from the state of
/// the tenant's local graph: the state is written with the record that sets the policy, the
/// row only when that record is composed (03 §6.2), which can be later; and a state older
/// than `view.graph_state` is in the row alone.
///
/// # Errors
///
/// The database's, or a stored state that does not decode.
pub async fn retained<C: PgClient>(
    client: &C,
    keys: &[String],
) -> Result<std::collections::BTreeSet<String>, String> {
    // Each entity ID the keys name, and its key.
    let mut named: std::collections::BTreeMap<String, String> =
        keys.iter().map(|k| (k.clone(), k.clone())).collect();
    let (types, numbers): (Vec<&str>, Vec<i64>) =
        keys.iter().filter_map(|k| parse_surrogate_key(k)).unzip();
    if !types.is_empty() {
        for r in client
            .query(
                "SELECT m.keyed_type, m.surrogate, m.key
                   FROM unnest($1::text[], $2::bigint[]) AS k(keyed_type, surrogate)
                   JOIN view.keyed_surrogate m
                     ON m.tenant = '' AND m.keyed_type = k.keyed_type AND m.surrogate = k.surrogate
                  WHERE m.key IS NOT NULL",
                &[&types, &numbers],
            )
            .await
            .map_err(|e| describe(&e))?
        {
            let (t, n, key): (&str, i64, &str) = (r.get(0), r.get(1), r.get(2));
            named.insert(format!("{t}:{key}"), surrogate_key(t, n));
        }
    }
    if named.is_empty() {
        return Ok(std::collections::BTreeSet::new());
    }
    let ids: Vec<&str> = named.keys().map(String::as_str).collect();
    // The statement narrows the states to those that hold the word; the state says whether
    // it is the policy.
    let rows = client
        .query(
            "SELECT id, NULL::bytea FROM view.entity WHERE id = ANY($1) AND retention = 'retain'
             UNION ALL
             SELECT s.entity_id, g.state FROM view.entity_source s
               JOIN view.graph_state g
                 ON g.tenant = s.tenant AND g.entity_id = s.entity_id AND g.graph = s.graph
              WHERE s.entity_id = ANY($1) AND s.graph = 'local'
                AND position('\"retain\"'::bytea IN g.state) > 0",
            &[&ids],
        )
        .await
        .map_err(|e| describe(&e))?;
    let mut out = std::collections::BTreeSet::new();
    for r in &rows {
        let retains = match r.get::<_, Option<&[u8]>>(1) {
            None => true,
            Some(state) => decode(state)?.retention == Some(Retention::Retain),
        };
        if retains && let Some(key) = named.get(r.get::<_, &str>(0)) {
            out.insert(key.clone());
        }
    }
    Ok(out)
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

/// The entity of the tenant's own whose page has this ID, deleted or not, or merged into
/// another there ([`crate::identity::alias_of_page`]).
///
/// # Errors
///
/// The database's.
pub async fn own_id_of_page<C: PgClient>(
    client: &C,
    tenant: &str,
    page_id: u64,
) -> Result<Option<String>, Error> {
    let page_id = i64::try_from(page_id).unwrap_or(i64::MAX);
    let row = client
        .query_opt(
            "SELECT id FROM view.entity WHERE tenant = $1 AND page_id = $2",
            &[&tenant, &page_id],
        )
        .await?;
    match row {
        Some(r) => Ok(Some(r.get(0))),
        None => crate::identity::alias_of_page(client, tenant, page_id).await,
    }
}

/// The entity whose page has this ID, the tenant's before a mirrored one, if it is not
/// deleted; else the one the tenant merged into another, whose page is the redirect
/// ([`crate::identity::alias_of_page`]). Whoever asks: the caller decides the entity's
/// chain before it tells it.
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
    match row {
        Some(r) => Ok(Some(r.get(0))),
        None => crate::identity::alias_of_page(client, tenant, page_id).await,
    }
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

/// What of an entity a search matched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Matched {
    /// A label.
    Label,
    /// An alias.
    Alias,
    /// Its ID, or one that stands for it.
    Id,
}

impl Matched {
    /// Wikibase's name for it: `match.type` in `wbsearchentities`.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Label => "label",
            Self::Alias => "alias",
            Self::Id => "entityId",
        }
    }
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
    /// What matched.
    pub matched: Matched,
    /// The language of the text that matched: empty for an ID, which is in none.
    pub lang: String,
    /// The text that matched: of an ID, the one asked for, whichever entity it stands for.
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
/// then the shortest text. A long text is found by the start of it, which is what its row
/// holds (03 §4.3). `except` is an entity to leave out: one the caller lists already.
///
/// The kinds are written out in the statement, not passed to it: `term_prefix` leaves
/// descriptions out (03 §4.3; 0082 A3), and Postgres uses it only for a query it can see
/// asks for none.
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
    except: Option<&str>,
    limit: u32,
    offset: u32,
) -> Result<(Vec<Hit>, bool), Error> {
    if hidden.every_entity() || search.trim().is_empty() {
        return Ok((Vec::new(), false));
    }
    let search = crate::entities::term_start(search);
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
             WHERE c.id IS DISTINCT FROM $12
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
                &except,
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
            matched: if r.get::<_, i16>(3) == 3 {
                Matched::Alias
            } else {
                Matched::Label
            },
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
/// where the viewer may read that, else itself. Its ID, type and page ID.
///
/// # Errors
///
/// The database's.
pub async fn canonical_readable<C: PgClient>(
    client: &C,
    tenant: &str,
    hidden: &Hidden,
    id: &str,
) -> Result<Option<(String, String, i64)>, Error> {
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
                "SELECT r.id, r.type, r.page_id
                 FROM view.entity e
                 JOIN LATERAL (
                   SELECT x.id, x.type, x.page_id FROM view.entity x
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
    Ok(row.map(|r| (r.get(0), r.get(1), r.get(2))))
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
    let typed = row_of_type("e", "$6");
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
                     SELECT x.id, x.type, x.deleted FROM view.entity x
                     WHERE x.id = r.source_id AND x.tenant IN ($1, '')
                     ORDER BY (x.tenant = $1) DESC LIMIT 1) e ON true
                   WHERE r.tenant = ten.slug AND r.target_id = t.target AND r.source_id > $3
                     AND NOT (r.source_id = ANY($2))
                     AND (r.tenant = $1 OR NOT EXISTS (
                       SELECT 1 FROM view.entity o WHERE o.tenant = $1 AND o.id = r.source_id))
                     AND NOT e.deleted
                     AND NOT (r.source_id = ANY($5)) AND NOT {typed} AND {graph}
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
    /// What it was before an erasure.
    pub former: Former,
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
            &format!(
                "SELECT a.id, e.tenant = '' AS shared,
                    ARRAY(SELECT s.graph FROM view.entity_source s
                          WHERE s.entity_id = a.id AND s.tenant IN ($1, '')) AS graphs,
                    e.type,
                    t.lang, t.text, ({}), ({})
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
                former_type("a.id", "$1"),
                taken_from("a.id", "$1")
            ),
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
            former: Former {
                entity_type: r.get(6),
                graphs: r.get(7),
            },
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

/// A property's row as the write path reads it (0129 §1): the tenant that holds it, the
/// tenant's own before the instance's, and its materialized state when one is kept. It is
/// a write's read of a property it validates against, not an answer to a principal.
///
/// # Errors
///
/// The database's.
pub async fn property_row<C: PgClient>(
    client: &C,
    tenant: &str,
    id: &str,
) -> Result<Option<(String, Option<Vec<u8>>)>, Error> {
    Ok(client
        .query_opt(
            "SELECT tenant, resolved FROM view.entity WHERE id = $1 AND (tenant = $2 OR tenant = '') AND type = 'property'
             ORDER BY tenant DESC LIMIT 1",
            &[&id, &tenant],
        )
        .await?
        .map(|r| (r.get(0), r.get(1))))
}

/// One graph that holds a current record for an entity, with the record's offset: the
/// tenant's before the instance's. The write path reads a property's whole state from it.
///
/// # Errors
///
/// The database's.
pub async fn source_of<C: PgClient>(
    client: &C,
    tenant: &str,
    id: &str,
) -> Result<Option<(String, i64)>, Error> {
    Ok(client
        .query_opt(
            "SELECT graph, \"offset\" FROM view.entity_source WHERE entity_id = $1 AND (tenant = $2 OR tenant = '')
             ORDER BY tenant DESC LIMIT 1",
            &[&id, &tenant],
        )
        .await?
        .map(|r| (r.get(0), r.get(1))))
}

/// An ingest's cursor on an entity in a graph, as `view.entity_source` holds it: where
/// the entity's current record is and what the source last sent for it (0013 §4).
#[derive(Debug, Clone)]
pub struct SourceCursor {
    /// The current record's offset, in its database form.
    pub offset: i64,
    /// The source's version of the entity.
    pub upstream_version: Option<String>,
    /// The hash of what the source last sent.
    pub content_hash: Vec<u8>,
    /// When it was last synced.
    pub synced_at: std::time::SystemTime,
    /// The record's size.
    pub size: i32,
}

impl SourceCursor {
    /// The columns, in the order [`Self::read`] takes them from `at`.
    const COLUMNS: &'static str = "\"offset\", upstream_version, content_hash, synced_at, size";

    fn read(r: &tokio_postgres::Row) -> Self {
        Self {
            offset: r.get(0),
            upstream_version: r.get(1),
            content_hash: r.get(2),
            synced_at: r.get(3),
            size: r.get(4),
        }
    }
}

/// The cursor of an entity in a graph of `owner` (the tenant, or `""` for a mirror's).
/// An ingest's read of its own target.
///
/// # Errors
///
/// The database's.
pub async fn cursor<C: PgClient>(
    client: &C,
    owner: &str,
    id: &str,
    graph: &str,
) -> Result<Option<SourceCursor>, Error> {
    Ok(client
        .query_opt(
            &format!(
                "SELECT {} FROM view.entity_source
                 WHERE tenant = $1 AND entity_id = $2 AND graph = $3",
                SourceCursor::COLUMNS
            ),
            &[&owner, &id, &graph],
        )
        .await?
        .map(|r| SourceCursor::read(&r)))
}

/// The cursors of those of `ids` that a graph of `owner` holds, each with its entity's ID.
///
/// # Errors
///
/// The database's.
pub async fn cursors<C: PgClient>(
    client: &C,
    owner: &str,
    ids: &[&str],
    graph: &str,
) -> Result<Vec<(String, SourceCursor)>, Error> {
    Ok(client
        .query(
            &format!(
                "SELECT {}, entity_id
                 FROM view.entity_source WHERE tenant = $1 AND entity_id = ANY($2) AND graph = $3",
                SourceCursor::COLUMNS
            ),
            &[&owner, &ids, &graph],
        )
        .await?
        .iter()
        .map(|r| (r.get(5), SourceCursor::read(r)))
        .collect())
}

/// The ID of every entity a graph of `owner` holds a current record for.
///
/// # Errors
///
/// The database's.
pub async fn ids_in_graph<C: PgClient>(
    client: &C,
    owner: &str,
    graph: &str,
) -> Result<Vec<String>, Error> {
    Ok(client
        .query(
            "SELECT entity_id FROM view.entity_source WHERE tenant = $1 AND graph = $2",
            &[&owner, &graph],
        )
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect())
}

/// The keyed entity each upstream ID of a provider maps to, as `type:key`, aliases left
/// out (`view.keyed_map`; 0115).
///
/// # Errors
///
/// The database's.
pub async fn keyed_owners<C: PgClient>(
    client: &C,
    provider: &str,
) -> Result<Vec<(String, String)>, Error> {
    Ok(client
        .query(
            "SELECT upstream_id, keyed_type || ':' || key FROM view.keyed_map
             WHERE tenant = '' AND provider = $1 AND NOT alias",
            &[&provider],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect())
}

/// The entity that holds an identifier, the tenant's before the instance's
/// (`view.identifier`): how an ingest matches a record to an entity it already has.
///
/// # Errors
///
/// The database's.
pub async fn by_identifier<C: PgClient>(
    client: &C,
    tenant: &str,
    property: &str,
    value_key: &scatter_normalize::ValueKey,
) -> Result<Option<String>, Error> {
    Ok(client
        .query_opt(
            "SELECT entity_id FROM view.identifier
             WHERE (tenant = $1 OR tenant = '') AND property = $2 AND value_key = $3
             ORDER BY tenant DESC LIMIT 1",
            &[&tenant, &property, &value_key.as_str()],
        )
        .await?
        .map(|r| r.get(0)))
}

/// Whether the tenant or the instance holds a row for an entity. An ingest's match of a
/// record to an entity by its ID; it answers no principal.
///
/// # Errors
///
/// The database's.
pub async fn exists<C: PgClient>(client: &C, tenant: &str, id: &str) -> Result<bool, Error> {
    Ok(client
        .query_opt(
            "SELECT 1 FROM view.entity WHERE id = $1 AND (tenant = $2 OR tenant = '') LIMIT 1",
            &[&id, &tenant],
        )
        .await?
        .is_some())
}

/// The surrogate number of a keyed entity (`view.keyed_surrogate`; 0115).
///
/// # Errors
///
/// The database's.
pub async fn keyed_surrogate<C: PgClient>(
    client: &C,
    keyed_type: &str,
    key: &str,
) -> Result<Option<i64>, Error> {
    Ok(client
        .query_opt(
            "SELECT surrogate FROM view.keyed_surrogate WHERE tenant = '' AND keyed_type = $1 AND key = $2",
            &[&keyed_type, &key],
        )
        .await?
        .map(|r| r.get(0)))
}

/// Which of a key's states an act writes again ([`to_put_back`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Earlier {
    /// The state the record at this offset left: a rollback's.
    At(i64),
    /// The state before the record at this offset: a revert's.
    Before(i64),
    /// The newest: what an act compares or adds to.
    Newest,
}

/// A stored state as an act that writes it again finds it ([`to_put_back`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PutBack {
    /// The key has no state there: nothing was written under it by then.
    Absent,
    /// The state there is not held: a page's text that is erased, or that its source
    /// withheld (0006 A78).
    NotHeld,
    /// It is held and hidden, on the revision or on the record that holds a move's text
    /// (09 §6.3): nobody writes it again, one who may read it among them (0126 A67).
    Hidden,
    /// It is held and shown: an encoded entity state, or a page's text.
    Shown(Vec<u8>),
}

/// A state of a key that an act means to write again as a new record: a rollback, a job's
/// revert, an import that puts a page's own revision back in front of older ones, an edit
/// that adds to a page's text (0126 A67). A state of an entity whose change set is erased
/// is folded without it (01 §5.3), so what is found there is the state that is left.
///
/// Call it in the unit of work that writes the record, after the lock on the partition:
/// an erasure takes that lock, so it is over or waits for the caller, and a hiding, which
/// does not, is over or waits for the rows this locks, the state's own and that of the
/// record that holds a move's text. Read before the lock, the state could be one erased or
/// hidden by the time it is written.
///
/// # Errors
///
/// The database's.
pub async fn to_put_back(
    cx: &crate::PgCx,
    tenant: &str,
    key: &str,
    partition: i64,
    which: Earlier,
) -> Result<PutBack, Error> {
    let (from, below) = match which {
        Earlier::At(offset) => (offset, i64::MAX),
        Earlier::Before(offset) => (i64::MAX, offset),
        Earlier::Newest => (i64::MAX, i64::MAX),
    };
    let Some(row) = cx
        .query_opt(
            concat!(
                "SELECT ",
                crate::stored_state!("r"),
                ", r.\"offset\", r.text_offset FROM view.entity_revision r
                 WHERE r.tenant = $1 AND r.entity_id = $2 AND r.partition = $3
                   AND r.\"offset\" <= $4 AND r.\"offset\" < $5
                 ORDER BY r.\"offset\" DESC LIMIT 1"
            ),
            &[&tenant, &key, &partition, &from, &below],
        )
        .await?
    else {
        return Ok(PutBack::Absent);
    };
    let Some(state) = row.get::<_, Option<Vec<u8>>>(0) else {
        return Ok(PutBack::NotHeld);
    };
    let holders: Vec<i64> = std::iter::once(row.get::<_, i64>(1))
        .chain(row.get::<_, Option<i64>>(2))
        .collect();
    Ok(if content_hidden(cx, tenant, partition, &holders).await? {
        PutBack::Hidden
    } else {
        PutBack::Shown(state)
    })
}

/// Whether the content of one of these records of a partition is hidden from anyone: what
/// an act that would say it again asks first, a page's text here and its title in the
/// revert of a move (0126 A67, A77). The rows are locked, so that a hiding is over or
/// waits for the caller, as [`to_put_back`] says.
///
/// # Errors
///
/// The database's.
pub async fn content_hidden(
    cx: &crate::PgCx,
    tenant: &str,
    partition: i64,
    offsets: &[i64],
) -> Result<bool, Error> {
    Ok(cx
        .query(
            "SELECT visibility FROM view.activity
             WHERE tenant = $1 AND partition = $2 AND \"offset\" = ANY($3)
             ORDER BY \"offset\" FOR SHARE",
            &[&tenant, &partition, &offsets],
        )
        .await?
        .iter()
        .any(|r| r.get::<_, i16>(0) & visibility::CONTENT != 0))
}

/// Whether a key has a state from before a record: whether it was written under before
/// the act that wrote the record. Nothing is locked.
///
/// # Errors
///
/// The database's.
pub async fn has_earlier<C: PgClient>(
    client: &C,
    tenant: &str,
    key: &str,
    partition: i64,
    offset: i64,
) -> Result<bool, Error> {
    Ok(client
        .query_opt(
            "SELECT 1 FROM view.entity_revision
             WHERE tenant = $1 AND entity_id = $2 AND partition = $3 AND \"offset\" < $4 LIMIT 1",
            &[&tenant, &key, &partition, &offset],
        )
        .await?
        .is_some())
}

/// Those of `ids` that a graph of the tenant holds a current record for.
///
/// # Errors
///
/// The database's.
pub async fn held_in_graph<C: PgClient>(
    client: &C,
    tenant: &str,
    graph: &str,
    ids: &[&str],
) -> Result<Vec<String>, Error> {
    Ok(client
        .query(
            "SELECT entity_id FROM view.entity_source
             WHERE tenant = $1 AND graph = $2 AND entity_id = ANY($3)",
            &[&tenant, &graph, &ids],
        )
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect())
}

/// A provider's key index as the mirror projected it (`view.keyed_map`), aliases
/// included: each upstream ID with its keyed type, its key and whether it is an alias
/// (0092 §2).
///
/// # Errors
///
/// The database's.
pub async fn keyed_map<C: tokio_postgres::GenericClient>(
    client: &C,
    tenant: &str,
    provider: &str,
) -> Result<Vec<(String, String, String, bool)>, Error> {
    Ok(client
        .query(
            "SELECT upstream_id, keyed_type, key, alias FROM view.keyed_map
             WHERE tenant = $1 AND provider = $2",
            &[&tenant, &provider],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
        .collect())
}

/// The highest upstream version a graph holds, among those that are numbers: the newest
/// revision a follower has written.
///
/// # Errors
///
/// The database's.
pub async fn newest_upstream_version<C: tokio_postgres::GenericClient>(
    client: &C,
    tenant: &str,
    graph: &str,
) -> Result<Option<i64>, Error> {
    Ok(client
        .query_one(
            "SELECT max(upstream_version::bigint) FROM view.entity_source
             WHERE tenant = $1 AND graph = $2 AND upstream_version ~ '^[0-9]{1,18}$'",
            &[&tenant, &graph],
        )
        .await?
        .get(0))
}

/// The entities a graph holds that the crawl's listing did not name, in order, at most
/// `cap` of them. The listing is the caller's temporary table `pg_temp.crawl_listed`
/// (`entity_id`), on the same connection (0092 A16).
///
/// # Errors
///
/// The database's.
pub async fn not_in_crawl_listing<C: PgClient>(
    client: &C,
    tenant: &str,
    graph: &str,
    cap: i64,
) -> Result<Vec<String>, Error> {
    Ok(client
        .query(
            "SELECT s.entity_id FROM view.entity_source s
             WHERE s.tenant = $1 AND s.graph = $2
               AND NOT EXISTS (SELECT 1 FROM pg_temp.crawl_listed l
                               WHERE l.entity_id = s.entity_id)
             ORDER BY s.entity_id LIMIT $3",
            &[&tenant, &graph, &cap],
        )
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect())
}
