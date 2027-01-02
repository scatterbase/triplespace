//! `view.sitelink` (03 §4.3; 0026 §6, A11): an entity's sitelinks by the normalized URL each
//! names, written with its terms and identifiers when it is composed, and the lookup of the
//! entity that has a page.
//!
//! A URL belongs to one item (06 §4.2). A local write keeps to that ([`holders`] is what it
//! asks), but a sync brings what its upstream holds, in the order it arrives, so two
//! entities can hold one URL for a time. Composition never fails on it: both rows stand, and
//! which entity has the page is decided at the read, the local graph's link first and then
//! the provider order (06 §4.5). The answer therefore does not depend on which was composed
//! first, and an entity whose link lost has the page again when the other lets go of it.
//!
//! The entity whose link lost does not show it ([`drop_lost`]): the resolved view leaves the
//! link out, and the row stays. Its composition depends on another entity's links, so a
//! change to who holds a URL queues the composition of the others that hold it
//! (`contested`), as a projected statement queues its target ([`crate::inverse`]). A
//! mirrored entity that loses a page to a tenant's own link gets the tenant's row by it
//! (03 §7), and no other tenant is told anything.

use std::collections::{BTreeMap, BTreeSet};

use scatter_log_postgres::PgClient;
use scatter_normalize::ValueKey;
use scatter_wikibase_model::entity::{Entity, Sitelink};
use scatter_wikibase_model::id::EntityId;
use scatter_wikibase_model::sites::{SiteRegistry, host_and_path};
use scatter_wikibase_resolve::Contribution;

use crate::acl_read::Hidden;
use crate::backend::PgCx;
use crate::common::{MAX_KEY, Partitions};
use crate::entities::{EntityProjection, GraphOrder};

/// What a URL and the ID of the entity that holds it come to at most, in bytes. A URL may be
/// [`MAX_KEY`] long, and a local write of a longer one is refused, so that every entity whose
/// ID is of an ordinary length has a row for each of its links; nothing but the tenant is
/// beside the two in an index entry.
const MAX_ROW: usize = MAX_KEY + 500;

/// The graph of a tenant's own assertions.
const LOCAL: &str = "local";

fn sql(e: &tokio_postgres::Error) -> String {
    crate::common::describe(e)
}

/// One row, short of the tenant and the entity it is written under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// The normalized URL (0129 §2).
    pub key: ValueKey,
    /// Its host.
    pub host: String,
    /// The host's alias, where it has one.
    pub site_id: Option<String>,
    /// The title as the link has it.
    pub title: String,
    /// Badge item IDs.
    pub badges: Vec<String>,
    /// The graph the link is from.
    pub graph: String,
}

/// An entity's rows, from its resolved state and the contributions it was resolved from. A
/// link that names no URL (a site ID nobody registered, with no `url`) has none, and of two
/// links that name one URL the earlier graph's is kept.
#[must_use]
pub fn rows(entity: &Entity, contributions: &[Contribution]) -> Vec<Row> {
    let sites = SiteRegistry::default_registry();
    let mut found: BTreeMap<ValueKey, (usize, Row)> = BTreeMap::new();
    for (site, link) in &entity.sitelinks {
        let Some(key) = sites.sitelink_key(link).filter(|k| {
            let key = k.as_str().len();
            key <= MAX_KEY && key + entity.id.as_str().len() <= MAX_ROW
        }) else {
            continue;
        };
        // The first graph that says anything of a site wins it (05 §1.5).
        let Some((order, from)) = contributions
            .iter()
            .enumerate()
            .find(|(_, c)| c.entity.sitelinks.contains_key(site))
        else {
            continue;
        };
        let host = host_and_path(crate::resolvers::bare_key(&key))
            .0
            .to_string();
        let row = Row {
            site_id: sites.by_host(&host).map(|s| s.id.clone()),
            key: key.clone(),
            host,
            title: link.title.clone(),
            badges: link.badges.iter().map(|b| b.as_str().to_string()).collect(),
            graph: from.graph.clone(),
        };
        match found.get(&key) {
            Some((held, _)) if *held <= order => {}
            _ => {
                found.insert(key, (order, row));
            }
        }
    }
    found.into_values().map(|(_, r)| r).collect()
}

/// An entity that holds a URL as a sitelink.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Holder {
    /// The entity whose link it is.
    pub entity_id: String,
    /// What the viewer is told holds it: the canonical member of the entity's cluster, or
    /// the entity where the viewer may not read that; `None` where they may read neither.
    pub shown: Option<String>,
    /// The graph whose link it is.
    pub graph: String,
}

impl Holder {
    /// Whether the link is the tenant's own, not a mirror's or a source's.
    #[must_use]
    pub fn local(&self) -> bool {
        self.graph == LOCAL
    }
}

/// The entities that hold each of `keys` as a sitelink in the tenant's resolved view, the
/// one that has the page first (06 §4.5): the local graph's link, then the mirrors' in
/// provider order, then the lowest ID. A shared row stands only where the tenant has not
/// overlaid its entity (03 §7), and a deleted entity holds nothing. An entity `hidden`
/// hides is there with nothing `shown`, since a write must not give its page to another: a
/// reader is told of none. A key nothing holds is not in the answer.
///
/// A page of the tenant's own is one page by its address and by its title (06 §4.6): what
/// holds it by either holds each, and a title's own page comes before the one it redirects
/// to.
///
/// # Errors
///
/// The database's.
pub async fn holders<C: Partitions>(
    client: &C,
    order: &EntityProjection,
    tenant: &str,
    hidden: &Hidden,
    keys: &[ValueKey],
) -> Result<BTreeMap<ValueKey, Vec<Holder>>, String> {
    let mut found: BTreeMap<ValueKey, Vec<Holder>> = BTreeMap::new();
    if keys.is_empty() {
        return Ok(BTreeMap::new());
    }
    let same = same_pages(client, tenant, keys).await?;
    let asked: Vec<&str> = keys
        .iter()
        .chain(same.values().flatten())
        .map(ValueKey::as_str)
        .collect();
    let rows = client
        .query(
            &format!(
                "SELECT s.url_key, s.entity_id, s.graph, r.id
                 FROM view.sitelink s
                 JOIN view.entity e ON e.tenant = s.tenant AND e.id = s.entity_id AND NOT e.deleted
                 LEFT JOIN LATERAL (
                   SELECT x.id FROM view.entity x
                   WHERE {member} AND x.tenant IN ($1, '') AND x.id IN (e.canonical_id, e.id)
                     AND {named}
                   ORDER BY (x.id = e.canonical_id) DESC, (x.tenant = $1) DESC
                   LIMIT 1) r ON true
                 WHERE s.tenant IN ($1, '') AND s.url_key = ANY($2)
                   AND (s.tenant = $1 OR NOT EXISTS (
                     SELECT 1 FROM view.entity o WHERE o.tenant = $1 AND o.id = s.entity_id))",
                member = crate::queries::entities::readable("e", "$3", "$4", "$5"),
                named = crate::queries::entities::readable("x", "$3", "$4", "$5"),
            ),
            &[
                &tenant,
                &asked,
                &hidden.entity_ids(),
                &hidden.entity_types(),
                &hidden.graph_list(),
            ],
        )
        .await
        .map_err(|e| sql(&e))?;
    for r in &rows {
        let Some(key) = crate::resolvers::stored_key(r.get(0)) else {
            continue;
        };
        let holder = Holder {
            entity_id: r.get(1),
            shown: r
                .get::<_, Option<String>>(3)
                .filter(|_| !hidden.every_entity()),
            graph: r.get(2),
        };
        found.entry(key).or_default().push(holder);
    }
    let mut out = BTreeMap::new();
    let asked: BTreeSet<&ValueKey> = keys.iter().collect();
    for key in asked {
        // How near the URL a link names is to the one asked for.
        let mut near: BTreeMap<String, usize> = BTreeMap::new();
        let mut held: Vec<Holder> = Vec::new();
        let others = same.get(key).into_iter().flatten();
        for (n, k) in std::iter::once(key).chain(others).enumerate() {
            for h in found.get(k).into_iter().flatten() {
                if !held.contains(h) {
                    near.entry(h.entity_id.clone()).or_insert(n);
                    held.push(h.clone());
                }
            }
        }
        if held.is_empty() {
            continue;
        }
        if held.len() > 1 {
            let first = EntityId::parse(&held[0].entity_id).map_err(|e| e.to_string())?;
            let graphs = order.graph_order(client, tenant, &first).await?;
            held.sort_by_key(|h| {
                (
                    !h.local(),
                    graphs.rank(&h.graph),
                    near.get(&h.entity_id).copied(),
                    h.entity_id.len(),
                    h.entity_id.clone(),
                )
            });
        }
        out.insert(key.clone(), held);
    }
    Ok(out)
}

/// [`crate::own_pages::same_pages`] on `tenant`, which asks for nothing where no key is on
/// the tenant's host and on the shared view, which has none.
async fn same_pages<C: Partitions>(
    client: &C,
    tenant: &str,
    keys: &[ValueKey],
) -> Result<BTreeMap<ValueKey, Vec<ValueKey>>, String> {
    if tenant.is_empty() || keys.is_empty() {
        return Ok(BTreeMap::new());
    }
    let rules = client.link_rules(tenant).await?;
    Box::pin(crate::own_pages::same_pages(client, tenant, &rules, keys)).await
}

/// Takes out of `entity`, the resolved state of `contributions` on `tenant`, each link whose
/// page another entity has by a graph that comes before the link's own (06 §4.5): a mirror's
/// link that a local one beats, or one of a provider the instance ranks lower. `members` are
/// the entities it is the same thing as, itself among them, which share its pages.
///
/// - A local link is never taken out: a write is asked first (06 §4.2).
/// - Two links of one graph both stay. A sync brings the item a page moved to before the one
///   it left, and what each holds is what the mirror says of it.
/// - An entity that not everyone may read takes no page from another, so that no reader
///   learns of it from a link that is missing (09 §5.3). A deleted one holds none.
///
/// One index probe for an entity with a link that is not local; the rest is read only where
/// another entity holds one of its pages.
///
/// 0026 §4 (A16).
///
/// # Errors
///
/// The database's.
pub async fn drop_lost<C: Partitions>(
    client: &C,
    order: &EntityProjection,
    tenant: &str,
    entity: &mut Entity,
    contributions: &[Contribution],
    members: &[String],
) -> Result<(), String> {
    let sites = SiteRegistry::default_registry();
    // Each link that may lose: its site, its page, and the graph it is from.
    let mut may_lose: Vec<(String, ValueKey, String)> = Vec::new();
    for (site, link) in &entity.sitelinks {
        let Some(from) = contributions
            .iter()
            .find(|c| c.entity.sitelinks.contains_key(site))
            .filter(|c| c.graph != LOCAL)
        else {
            continue;
        };
        if let Some(key) = sites
            .sitelink_key(link)
            .filter(|k| k.as_str().len() <= MAX_KEY)
        {
            may_lose.push((site.clone(), key, from.graph.clone()));
        }
    }
    if may_lose.is_empty() {
        return Ok(());
    }
    let keys: Vec<ValueKey> = may_lose.iter().map(|(_, k, _)| k.clone()).collect();
    let same = same_pages(client, tenant, &keys).await?;
    let asked: Vec<&str> = keys
        .iter()
        .chain(same.values().flatten())
        .map(ValueKey::as_str)
        .collect();
    let others: BTreeSet<(String, String)> = client
        .query(
            "SELECT s.url_key, s.graph FROM view.sitelink s
              WHERE s.tenant IN ($1, '') AND s.url_key = ANY($2) AND s.entity_id <> ALL($3)",
            &[&tenant, &asked, &members],
        )
        .await
        .map_err(|e| sql(&e))?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    may_lose.retain(|(_, key, graph)| {
        let is = |k: &str| {
            k == key.as_str()
                || same
                    .get(key)
                    .is_some_and(|s| s.iter().any(|x| x.as_str() == k))
        };
        others.iter().any(|(k, g)| is(k) && g != graph)
    });
    if may_lose.is_empty() {
        return Ok(());
    }
    let keys: Vec<ValueKey> = may_lose.iter().map(|(_, k, _)| k.clone()).collect();
    let held = holders(client, order, tenant, &Hidden::NONE, &keys).await?;
    let graphs = order.graph_order(client, tenant, &entity.id).await?;
    for (site, key, graph) in may_lose {
        let held = held.get(&key).map_or(&[][..], Vec::as_slice);
        if loses(client, tenant, &graphs, &graph, held, members).await? {
            entity.sitelinks.remove(&site);
        }
    }
    Ok(())
}

/// Whether a link that `graph` gives an entity loses its page to one of `held`, who has the
/// page too: by the rules of [`drop_lost`].
async fn loses<C: Partitions>(
    client: &C,
    tenant: &str,
    graphs: &GraphOrder,
    graph: &str,
    held: &[Holder],
    members: &[String],
) -> Result<bool, String> {
    for other in held {
        let before = other.local() || graphs.rank(&other.graph) < graphs.rank(graph);
        if other.graph == graph || !before || members.contains(&other.entity_id) {
            continue;
        }
        let id = EntityId::parse(&other.entity_id).map_err(|e| e.to_string())?;
        if tenant.is_empty() || crate::inverse::public(client, tenant, &id).await? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The ranges of a host written backwards that are `host` itself and, with `beneath`, every
/// host beneath it, as `(from, to)` with `to` left out: what the `sitelink_host_back` index
/// is read by.
pub(crate) fn host_ranges(host: &str, beneath: bool) -> Vec<(String, String)> {
    let back: String = host.chars().rev().collect();
    // No host holds a space, and `/` is the character after the dot.
    let mut ranges = vec![(back.clone(), format!("{back} "))];
    if beneath {
        ranges.push((format!("{back}."), format!("{back}/")));
    }
    ranges
}

/// A sitelink as [`linked`] lists it: the entity, and the link as it is stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Linked {
    /// The entity that has the link.
    pub entity_id: String,
    /// Its type.
    pub entity_type: String,
    /// The host the link is to.
    pub host: String,
    /// The link, in the form its URL gives it.
    pub link: Sitelink,
}

/// Where a page of [`linked`] ends: the host and the entity of its last row.
pub type After = (String, String);

/// The sitelinks of the tenant's resolved view to `host` and, with `beneath`, to every host
/// beneath it, as `viewer` may read them, and where the page ends if there is more: in the
/// order of the host written backwards and then of the entity, so that the hosts of one
/// domain stand together. An item is listed by its own ID, once for each link.
///
/// A link that no reader is shown is left out after the page is read: to a host the
/// tenant's lists refuse (06 §4.4), or to a page that another item has (§4.5). A page may
/// so hold fewer than `limit`, or nothing, with more to come; what one page costs is
/// bounded by its size whatever it leaves out.
///
/// # Errors
///
/// The database's.
// 0026 §7
pub async fn linked<C: Partitions>(
    client: &C,
    order: &EntityProjection,
    tenant: &str,
    hidden: &Hidden,
    (host, beneath): (&str, bool),
    after: Option<&After>,
    limit: i64,
) -> Result<(Vec<Linked>, Option<After>), String> {
    let rules = client.link_rules(tenant).await?;
    if hidden.every_entity() || (!beneath && rules.lists.refuses(host).is_some()) {
        return Ok((Vec::new(), None));
    }
    let (lows, highs): (Vec<String>, Vec<String>) = host_ranges(host, beneath).into_iter().unzip();
    let back: String = after.map_or_else(String::new, |(h, _)| h.chars().rev().collect());
    let id = after.map_or("", |(_, id)| id.as_str());
    // A page is whole entities: two graphs can each give one a link to a host. Whether the
    // tenant has its own row is asked as a value, one probe for each row read: an `EXISTS`
    // may be planned as a hash of every entity the tenant has.
    let rows = client
        .query(
            &format!(
                "SELECT p.host, p.entity_id, p.type, p.links
                   FROM (SELECT DISTINCT x FROM unnest(ARRAY[$1, '']) AS u(x)) AS ten(slug)
                  CROSS JOIN unnest($2::text[], $3::text[]) AS g(low, high)
                  CROSS JOIN LATERAL (
                    SELECT min(s.host) AS host, s.entity_id, min(e.type) AS type,
                           jsonb_agg(jsonb_build_array(s.url_key, s.graph, to_jsonb(s.badges))
                                     ORDER BY s.url_key) AS links
                      FROM view.sitelink s
                      JOIN view.entity e ON e.tenant = s.tenant AND e.id = s.entity_id
                     WHERE s.tenant = ten.slug
                       AND (reverse(s.host) COLLATE \"C\") >= g.low
                       AND (reverse(s.host) COLLATE \"C\") < g.high
                       AND ((reverse(s.host) COLLATE \"C\"), s.entity_id) > ($4, $5)
                       AND (s.tenant = $1 OR (
                         SELECT true FROM view.entity o
                          WHERE o.tenant = $1 AND o.id = s.entity_id) IS NULL)
                       AND {}
                     GROUP BY (reverse(s.host) COLLATE \"C\"), s.entity_id
                     ORDER BY (reverse(s.host) COLLATE \"C\"), s.entity_id
                     LIMIT $6) p
                  ORDER BY (reverse(p.host) COLLATE \"C\"), p.entity_id
                  LIMIT $6",
                crate::queries::entities::readable("e", "$7", "$8", "$9"),
            ),
            &[
                &tenant,
                &lows,
                &highs,
                &back,
                &id,
                &(limit + 1),
                &hidden.entity_ids(),
                &hidden.entity_types(),
                &hidden.graph_list(),
            ],
        )
        .await
        .map_err(|e| sql(&e))?;
    let size = usize::try_from(limit).unwrap_or(usize::MAX);
    let next = (rows.len() > size)
        .then(|| rows.get(size.checked_sub(1)?))
        .flatten()
        .map(|r| (r.get(0), r.get(1)));
    let mut found: Vec<(ValueKey, String, Linked)> = Vec::new();
    for r in rows.iter().take(size) {
        let host: String = r.get(0);
        if rules.lists.refuses(&host).is_some() {
            continue;
        }
        let links: Vec<(String, String, Vec<String>)> =
            serde_json::from_value(r.get(3)).map_err(|e| e.to_string())?;
        for (key, graph, badges) in links {
            let Some((key, mut link)) = crate::resolvers::stored_key(&key).and_then(|k| {
                let link = at_key(&k)?;
                Some((k, link))
            }) else {
                continue;
            };
            link.badges = badges
                .iter()
                .filter_map(|b| EntityId::parse(b).ok())
                .collect();
            // One of the tenant's own pages is under the title it has now, and is left out
            // while it is deleted or hidden (06 §4.6).
            let Some(link) = crate::own_pages::place_one(client, tenant, &rules, &link).await?
            else {
                continue;
            };
            let row = Linked {
                entity_id: r.get(1),
                entity_type: r.get(2),
                host: host.clone(),
                link,
            };
            found.push((key, graph, row));
        }
    }
    Ok((standing(client, order, tenant, found).await?, next))
}

/// Those of `found`, each with its page and the graph that gives it, that do not lose the
/// page to another entity, by the rules of [`drop_lost`].
async fn standing<C: Partitions>(
    client: &C,
    order: &EntityProjection,
    tenant: &str,
    found: Vec<(ValueKey, String, Linked)>,
) -> Result<Vec<Linked>, String> {
    let keys: Vec<ValueKey> = (found.iter().filter(|(_, g, _)| g != LOCAL))
        .map(|(k, _, _)| k.clone())
        .collect();
    let held = holders(client, order, tenant, &Hidden::NONE, &keys).await?;
    let mut out = Vec::with_capacity(found.len());
    for (key, graph, row) in found {
        let others = held.get(&key).map_or(&[][..], Vec::as_slice);
        if graph != LOCAL && others.len() > 1 {
            let id = EntityId::parse(&row.entity_id).map_err(|e| e.to_string())?;
            let graphs = order.graph_order(client, tenant, &id).await?;
            let mut members = crate::identity::members(client, tenant, id.as_str()).await?;
            members.push(row.entity_id.clone());
            if loses(client, tenant, &graphs, &graph, others, &members).await? {
                continue;
            }
        }
        out.push(row);
    }
    Ok(out)
}

/// The link a page's normalized URL makes, as it is stored, without badges.
fn at_key(key: &ValueKey) -> Option<Sitelink> {
    let url = crate::resolvers::bare_key(key);
    let scheme = url.split(':').next()?;
    SiteRegistry::default_registry()
        .sitelink_at(url, &[scheme])
        .ok()
}

/// The links [`drop_lost`] takes out because of a tenant's own, for the report
/// `SitelinkConflicts` (06 §4.5; 21 §3.2): each item whose link lost, the page, and the
/// tenant's item that has it, in the order of the pages' URLs. It is a live query over the
/// tenant's own links, in the public form of every report (0047 §4.5): an item hidden from
/// an anonymous reader is on neither side of a row. A page on a host the tenant's lists
/// refuse is not in it: no item there shows a link to one (06 §4.4).
///
/// A page of the tenant's own is named by its address in the tenant's link and by a title in
/// the mirror's (§4.6), so the two rows have no key in common: they are put together by
/// [`crate::own_pages::same_as_linked`]. The URL listed is the mirror's in every row.
///
/// # Errors
///
/// The database's.
pub(crate) async fn lost<C: Partitions>(
    client: &C,
    tenant: &str,
    public: &crate::reports::Public,
    offset: i64,
    limit: i64,
) -> Result<Vec<crate::reports::Row>, String> {
    // The namespace of items.
    const ITEM: i32 = 120;
    if public.local_graph {
        return Ok(Vec::new());
    }
    let rules = crate::link_hosts::of(client, tenant).await?;
    let (farm, own, listed) = crate::link_hosts::params(&rules.lists);
    let (theirs, ours): (Vec<String>, Vec<String>) =
        Box::pin(crate::own_pages::same_as_linked(client, tenant, &rules))
            .await?
            .into_iter()
            .unzip();
    let shown = |alias: &str| {
        format!(
            "NOT {alias}.deleted AND NOT ({alias}.id = ANY($4)) AND NOT {}",
            crate::acl_read::row_of_type(alias, "$5")
        )
    };
    // Each pair of a tenant's own link and the mirrored one to its page; `to` joins the two.
    let pairs = |columns: &str, to: &str| {
        format!(
            "SELECT {columns}
             FROM view.sitelink own
             JOIN view.entity w ON w.tenant = $1 AND w.id = own.entity_id AND {winner}
             JOIN {to} AND lost.tenant IN ($1, '')
               AND lost.entity_id <> own.entity_id AND lost.graph <> 'local'
             JOIN view.entity l ON l.tenant = lost.tenant AND l.id = lost.entity_id AND {loser}
             WHERE own.tenant = $1 AND own.graph = 'local' AND NOT {refused}
               AND (w.cluster_id IS NULL OR l.cluster_id IS DISTINCT FROM w.cluster_id)
               AND (lost.tenant = $1 OR NOT EXISTS (
                 SELECT 1 FROM view.entity o WHERE o.tenant = $1 AND o.id = lost.entity_id))",
            winner = shown("w"),
            loser = shown("l"),
            refused = crate::link_hosts::refused_sql("own.host", 6),
        )
    };
    let columns = "lost.entity_id AS loser, own.entity_id AS holder, lost.url_key";
    let rows = client
        .query(
            &format!(
                "SELECT p.loser, p.holder, p.url_key FROM (
                   {same_url}
                   UNION ALL
                   (SELECT DISTINCT ON (q.url_key, q.loser) q.loser, q.holder, q.url_key
                    FROM ({same_page}) q ORDER BY q.url_key, q.loser, q.near)) p
                 ORDER BY p.url_key, p.loser OFFSET $2 LIMIT $3",
                same_url = pairs(columns, "view.sitelink lost ON lost.url_key = own.url_key"),
                same_page = pairs(
                    &format!("{columns}, same.near"),
                    "unnest($9::text[], $10::text[]) WITH ORDINALITY AS same(theirs, ours, near)
                       ON same.ours = own.url_key
                     JOIN view.sitelink lost ON lost.url_key = same.theirs"
                ),
            ),
            &[
                &tenant,
                &offset,
                &limit,
                &public.entities,
                &public.entity_types,
                &farm,
                &own,
                &listed,
                &theirs,
                &ours,
            ],
        )
        .await
        .map_err(|e| sql(&e))?;
    Ok(rows
        .iter()
        .map(|r| crate::reports::Row {
            ns: ITEM,
            title: r.get(0),
            value: shown_url(r.get(2)),
            extra: serde_json::json!({
                "target": {"ns": ITEM, "title": r.get::<_, String>(1)}
            }),
        })
        .collect())
}

/// The URL a row's `url_key` says, as a report shows it.
pub(crate) fn shown_url(stored: &str) -> String {
    crate::resolvers::stored_key(stored).map_or_else(
        || stored.to_string(),
        |k| crate::resolvers::bare_key(&k).to_string(),
    )
}

/// A row of `view.sitelink` as [`contested`] is given it: the entity, its URL's key, and the
/// graph the link is from.
pub(crate) type Held = (String, String, String);

/// Queues the composition of every entity whose links may be shown or not by `changed`, the
/// rows of `tenant` that were added or taken (06 §4.5): each other entity that holds one of
/// their URLs by another graph's link. Composing one changes no row, so the queue drains.
///
/// - A change to a shared row reaches the shared rows, which every tenant reads, and the
///   tenants' own of the other entity. Where a tenant's own link is to the page, each shared
///   entity that links to it is composed on that tenant, the one of the changed row among
///   them: what the shared view now shows of each, the tenant must not. The entity itself is
///   queued on the shared view too, since a block composes its entities without asking who
///   else holds their pages. A page of a tenant's own is known by another key there, and is
///   asked about apart (`contested_at_home`).
/// - A change to a tenant's row reaches that tenant alone: every row of its own, and a shared
///   entity where the change is to a local link, which is what gives the tenant a row of it.
///   `hiding` asks for the shared ones whatever changed: what one tenant hides, the shared
///   view still counts.
pub(crate) async fn contested(
    cx: &PgCx,
    tenant: &str,
    changed: &[Held],
    hiding: bool,
) -> Result<(), String> {
    if changed.is_empty() {
        return Ok(());
    }
    let shared = tenant.is_empty();
    let mut by_key: BTreeMap<&str, Vec<&Held>> = BTreeMap::new();
    for row in changed {
        by_key.entry(row.1.as_str()).or_default().push(row);
    }
    // A page of the tenant's own, which its items name by its address, is a mirror's by its
    // title, or by one that redirects to it (06 §4.6).
    let stored: Vec<ValueKey> = by_key
        .keys()
        .filter_map(|k| crate::resolvers::stored_key(k))
        .collect();
    let mut same = BTreeMap::new();
    if !shared {
        let rules = cx.link_rules(tenant).await?;
        same = Box::pin(crate::own_pages::same_pages(cx, tenant, &rules, &stored)).await?;
        let more = crate::own_pages::redirecting(cx, tenant, &rules, &stored).await?;
        for (address, title) in more {
            same.entry(address).or_default().push(title);
        }
    }
    for (key, others) in &same {
        let rows = by_key.get(key.as_str()).cloned().unwrap_or_default();
        for other in others {
            by_key
                .entry(other.as_str())
                .or_default()
                .extend(rows.iter().copied());
        }
    }
    let keys: Vec<&str> = by_key.keys().copied().collect();
    // The tenants' rows are found by an index of their own (`sitelink_tenants`).
    let rows = if shared {
        cx.query(
            "SELECT s.url_key, s.tenant, s.entity_id, s.graph FROM view.sitelink s
              WHERE s.tenant = '' AND s.url_key = ANY($1)
             UNION ALL
             SELECT s.url_key, s.tenant, s.entity_id, s.graph FROM view.sitelink s
              WHERE s.tenant <> '' AND s.url_key = ANY($1)",
            &[&keys],
        )
        .await
    } else {
        cx.query(
            "SELECT s.url_key, s.tenant, s.entity_id, s.graph FROM view.sitelink s
              WHERE s.tenant IN ($2, '') AND s.url_key = ANY($1)",
            &[&keys, &tenant],
        )
        .await
    }
    .map_err(|e| sql(&e))?;
    let rows: Vec<(&str, &str, &str, &str)> = rows
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
        .collect();
    let mut due: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for &(key, on, other, graph) in &rows {
        for (entity, _, from) in by_key.get(key).into_iter().flatten() {
            if entity == other || from == graph {
                continue;
            }
            let at = if shared { on } else { tenant };
            let reached = shared || on == tenant || from == LOCAL || hiding;
            if graph != LOCAL && reached {
                due.entry(at).or_default().insert(other);
            }
            if shared && on.is_empty() {
                due.entry(at).or_default().insert(entity);
            }
            if shared && graph == LOCAL {
                let linked = rows.iter().filter(|(k, t, _, _)| *k == key && t.is_empty());
                let linked = linked.map(|(_, _, id, _)| *id).filter(|id| *id != other);
                due.entry(at)
                    .or_default()
                    .extend(linked.chain([entity.as_str()]));
            }
        }
    }
    for (at, ids) in due {
        let ids: Vec<String> = ids.into_iter().map(str::to_string).collect();
        crate::inverse::queue(cx, at, &ids).await?;
    }
    if shared {
        Box::pin(contested_at_home(cx, &by_key, &stored)).await?;
    }
    Ok(())
}

/// [`contested`], for what a change to the shared rows changes on a tenant whose own page one
/// of `keys` is a link to: by its title, where the tenant's item names it by its address (06
/// §4.6), so that the tenant's row has another key than the changed one. Both entities are
/// composed on that tenant, the shared one to give it a row there, in which its link is left
/// out. No other tenant is asked about, since a link to this one's host is a page of its own
/// for nobody else.
// 0026 §4 (A25)
async fn contested_at_home(
    cx: &PgCx,
    changed: &BTreeMap<&str, Vec<&Held>>,
    keys: &[ValueKey],
) -> Result<(), String> {
    let hosts: BTreeSet<String> = keys.iter().map(crate::link_hosts::host_of_key).collect();
    for tenant in crate::own_pages::tenants_at(cx, &hosts).await? {
        let same = same_pages(cx, &tenant, keys).await?;
        let others: Vec<&str> = same.values().flatten().map(ValueKey::as_str).collect();
        if others.is_empty() {
            continue;
        }
        let rows = cx
            .query(
                "SELECT s.url_key, s.entity_id, s.graph FROM view.sitelink s
                  WHERE s.tenant IN ($2, '') AND s.url_key = ANY($1)",
                &[&others, &tenant],
            )
            .await
            .map_err(|e| sql(&e))?;
        let mut due: BTreeSet<String> = BTreeSet::new();
        for (key, others) in &same {
            for (entity, _, from) in changed.get(key.as_str()).into_iter().flatten() {
                for r in &rows {
                    let (at, other, graph): (&str, &str, &str) = (r.get(0), r.get(1), r.get(2));
                    if entity == other || from == graph || !others.iter().any(|k| k.as_str() == at)
                    {
                        continue;
                    }
                    due.insert(entity.clone());
                    if graph != LOCAL {
                        due.insert(other.to_string());
                    }
                }
            }
        }
        let due: Vec<String> = due.into_iter().collect();
        crate::inverse::queue(cx, &tenant, &due).await?;
    }
    Ok(())
}

/// Queues the composition of the entities that hold a page one of `ids` holds, when who may
/// read those changed on `tenant`: an entity not everyone may read takes no page from another
/// ([`drop_lost`]), and a deleted one has none.
///
/// # Errors
///
/// The database's.
pub(crate) async fn readers_changed(cx: &PgCx, tenant: &str, ids: &[String]) -> Result<(), String> {
    if tenant.is_empty() || ids.is_empty() {
        return Ok(());
    }
    let held: Vec<Held> = cx
        .query(
            "SELECT DISTINCT entity_id, url_key, graph FROM view.sitelink
              WHERE tenant IN ($1, '') AND entity_id = ANY($2)",
            &[&tenant, &ids],
        )
        .await
        .map_err(|e| sql(&e))?
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect();
    contested(cx, tenant, &held, true).await
}

/// The entities a set holds on `tenant`, for [`readers_changed`].
///
/// # Errors
///
/// The database's.
pub(crate) async fn set_entities(cx: &PgCx, tenant: &str, set: u64) -> Result<Vec<String>, String> {
    let set = i64::try_from(set).map_err(|e| e.to_string())?;
    Ok(cx
        .query(
            "SELECT id FROM view.set_member WHERE tenant = $1 AND set_id = $2 AND kind = 'entity'",
            &[&tenant, &set],
        )
        .await
        .map_err(|e| sql(&e))?
        .iter()
        .map(|r| r.get(0))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn of(graph: &str, links: &serde_json::Value) -> Contribution {
        let entity = Entity::from_value(json!({"type": "item", "id": "Q1", "labels": {},
            "descriptions": {}, "aliases": {}, "claims": {}, "sitelinks": links}))
        .unwrap()
        .entity;
        Contribution {
            graph: graph.into(),
            entity,
            upstream_id: None,
        }
    }

    /// 03 §4.3; 0026 §6 (A11): a row per link that names a URL, under the graph that gave
    /// it; none for a site ID without an alias or a URL past the index's reach, and one for
    /// two links that name one URL.
    #[test]
    fn a_link_is_a_row_of_the_url_it_names() {
        let local = of(
            "local",
            &json!({
                "enwiki": {"site": "enwiki", "title": "Douglas Adams", "badges": ["Q7"]},
                "museum.example": {"site": "museum.example", "title": "/object/7", "badges": []},
                "nosuchwiki": {"site": "nosuchwiki", "title": "X", "badges": []},
                "long.example": {"site": "long.example", "title": format!("/{}", "x".repeat(3000)), "badges": []},
            }),
        );
        let mirror = of(
            "mirror/wikidata",
            &json!({
                "enwiki": {"site": "enwiki", "title": "Other", "badges": []},
                "en.wikipedia.org": {"site": "en.wikipedia.org", "title": "/wiki/Douglas_Adams", "badges": []},
                "dewiki": {"site": "dewiki", "title": "Douglas Adams", "badges": []},
            }),
        );
        let both = [local, mirror];
        let resolved = scatter_wikibase_resolve::resolve(&both, &BTreeMap::new()).unwrap();
        let got: Vec<(String, String, Option<String>, String)> = rows(&resolved.entity, &both)
            .into_iter()
            .map(|r| {
                (
                    crate::resolvers::bare_key(&r.key).to_string(),
                    r.host,
                    r.site_id,
                    r.graph,
                )
            })
            .collect();
        let row = |u: &str, h: &str, s: Option<&str>, g: &str| {
            (
                u.to_string(),
                h.to_string(),
                s.map(String::from),
                g.to_string(),
            )
        };
        assert_eq!(
            got,
            [
                row(
                    "https://de.wikipedia.org/wiki/Douglas_Adams",
                    "de.wikipedia.org",
                    Some("dewiki"),
                    "mirror/wikidata"
                ),
                row(
                    "https://en.wikipedia.org/wiki/Douglas_Adams",
                    "en.wikipedia.org",
                    Some("enwiki"),
                    "local"
                ),
                row(
                    "https://museum.example/object/7",
                    "museum.example",
                    None,
                    "local"
                ),
            ]
        );
    }
}
