//! Which hosts an item may link to, as a wiki reads it (06 §4.4; 0026 §3): the farm's
//! blocklist (`sitelinks.denied_hosts`) and the wiki's own list with its mode
//! (`sitelinks.hosts`, `sitelinks.mode`), from `view.registry`.
//!
//! The lists are applied when an entity is read, and to nothing that is stored: a record
//! keeps its link, `view.sitelink` its row, L1 the entity as its graphs have it. So a change
//! of a list shows at once for every entity it touches, a looser one as a stricter one, and
//! no row is written for it. What a change must still reach is what was answered before it
//! (`changed`).
//!
//! A write asks the lists of each link it adds or moves. What puts back an earlier state or
//! brings another's (a rollback, a job's revert, a sync, an adoption) is not refused: its
//! link is recorded and is not shown.

use std::collections::{BTreeMap, BTreeSet};

use scatter_log_postgres::PgClient;
use scatter_normalize::{ValueKey, domain};
use scatter_wikibase_model::entity::{Entity, Sitelink};
use scatter_wikibase_model::sites::{SiteRegistry, host_and_path};
pub use scatter_wikibase_resolve::hosts::{HostLists, HostMode, RefusedBy};
use serde_json::Value;

use crate::backend::PgCx;
use crate::common::describe;

const DENIED: &str = "sitelinks.denied_hosts";
const HOSTS: &str = "sitelinks.hosts";
const MODE: &str = "sitelinks.mode";

/// What is wrong with an entry of a list of hosts, if anything: each is a Domain key, as it
/// is matched.
///
/// ```
/// use triplespace_projections::link_hosts::not_a_host;
/// assert_eq!(not_a_host("example.org"), None);
/// assert!(not_a_host("Example.ORG").unwrap().contains("`example.org`"));
/// assert!(not_a_host("https://example.org/").unwrap().contains("not a domain"));
/// ```
#[must_use]
pub fn not_a_host(entry: &str) -> Option<String> {
    if domain::is_key(entry) {
        return None;
    }
    Some(match domain::normalize(entry) {
        Ok(key) => format!("`{entry}` is written `{key}` here"),
        Err(_) => format!(
            "`{entry}` is not a domain: write the host alone, as in `example.org`, which covers \
             every host beneath it"
        ),
    })
}

/// The host a link is to; `None` for one that names no URL.
#[must_use]
pub fn host_of(link: &Sitelink) -> Option<String> {
    let sites = SiteRegistry::default_registry();
    match sites.sitelink_key(link) {
        Some(key) => Some(host_of_key(&key)),
        None => sites.site_host(&link.site),
    }
}

/// The host of a page's normalized URL.
#[must_use]
pub fn host_of_key(key: &ValueKey) -> String {
    host_and_path(crate::resolvers::bare_key(key)).0.to_string()
}

/// Takes out of `entity` the links to a host `lists` refuses, and gives them back by site.
// 0026 §3 (A18)
pub fn take_refused(entity: &mut Entity, lists: &HostLists) -> BTreeMap<String, Sitelink> {
    if lists.is_empty() {
        return BTreeMap::new();
    }
    let refused = |l: &Sitelink| host_of(l).is_some_and(|h| lists.refuses(&h).is_some());
    let (out, kept) = std::mem::take(&mut entity.sitelinks)
        .into_iter()
        .partition(|(_, l)| refused(l));
    entity.sitelinks = kept;
    out
}

/// One registry row that bears on the lists: its tenant, kind, code and value.
type SettingRow = (String, String, String, Value);

/// The rows that bear on the lists, of every tenant where `tenant` is `None`.
async fn rows<C: PgClient>(client: &C, tenant: Option<&str>) -> Result<Vec<SettingRow>, String> {
    Ok(client
        .query(
            "SELECT tenant, kind, code,
                    coalesce(config->'record'->'value', config->'value', 'null'::jsonb)
               FROM view.registry
              WHERE (tenant = '' AND (kind, code) IN
                      (('site', $2), ('template', 'site:' || $3), ('template', 'site:' || $4),
                       ('tenancy', 'config.template'), ('tenancy', 'locked')))
                 OR (tenant <> '' AND ($1::text IS NULL OR tenant = $1) AND kind = 'site'
                     AND code IN ($3, $4) AND NOT instance_act)",
            &[&tenant, &DENIED, &HOSTS, &MODE],
        )
        .await
        .map_err(|e| describe(&e))?
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
        .collect())
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect()
}

/// The lists `rows` give `tenant`, each setting resolved as 23 §3.1 says: a locked one is the
/// instance's, else the tenant's own record, else the instance's default.
fn resolve(rows: &[SettingRow], tenant: &str) -> HostLists {
    let at = |t: &str, kind: &str, code: &str| {
        rows.iter()
            .find(|r| r.0 == t && r.1 == kind && r.2 == code)
            .map(|r| &r.3)
    };
    let farm = at("", "site", DENIED).map(strings).unwrap_or_default();
    if tenant.is_empty() {
        return HostLists::new(farm, HostMode::Allow, Vec::new());
    }
    let template = at("", "tenancy", "config.template").and_then(Value::as_str);
    let locked = at("", "tenancy", "locked").map(strings).unwrap_or_default();
    let value = |key: &str| {
        let code = format!("site:{key}");
        let default = at("", "template", &code).filter(|_| template.is_some_and(|t| t != "none"));
        if template == Some("locks") && locked.contains(&code) {
            return default;
        }
        at(tenant, "site", key).or(default)
    };
    let mode = value(MODE).and_then(Value::as_str).unwrap_or_default();
    let own = value(HOSTS).map(strings).unwrap_or_default();
    HostLists::new(farm, HostMode::parse(mode), own)
}

/// The lists in force on `tenant`; on the shared view (`""`), the farm's alone.
///
/// # Errors
///
/// The database's.
pub async fn of<C: PgClient>(client: &C, tenant: &str) -> Result<HostLists, String> {
    Ok(resolve(&rows(client, Some(tenant)).await?, tenant))
}

/// Whether a configuration entry bears on any wiki's lists.
pub(crate) fn concerns(kind: &str, code: &str) -> bool {
    match kind {
        "site" => [DENIED, HOSTS, MODE].contains(&code),
        "template" => code
            .strip_prefix("site:")
            .is_some_and(|c| [HOSTS, MODE].contains(&c)),
        "tenancy" => ["config.template", "locked"].contains(&code),
        _ => false,
    }
}

/// The lists in force on every tenant, and on the shared view under `""`.
///
/// # Errors
///
/// The database's.
pub(crate) async fn every(cx: &PgCx) -> Result<BTreeMap<String, HostLists>, String> {
    let rows = rows(cx, None).await?;
    let mut tenants: BTreeSet<String> = cx
        .query(
            "SELECT code FROM view.registry WHERE tenant = '' AND kind = 'tenant'",
            &[],
        )
        .await
        .map_err(|e| describe(&e))?
        .iter()
        .map(|r| r.get(0))
        .collect();
    tenants.extend(rows.iter().map(|r| r.0.clone()));
    tenants.insert(String::new());
    Ok(tenants
        .into_iter()
        .map(|t| {
            let lists = resolve(&rows, &t);
            (t, lists)
        })
        .collect())
}

/// Reaches what was answered under `before`, the lists of [`every`] tenant as they stood
/// until the configuration record at `cause`:
///
/// - each wiki whose lists changed has its L0 epoch moved, so that no process serves the old
///   lists and no `ETag` made under them is current, and its tag purged (03 §9.6);
/// - its update stream begins again where its own list changed: the stream is read through
///   the list, so what the consumers hold was never told of what it hid (02 §6.4);
/// - where the farm's changed, every entity with a link to a host that was added or taken is
///   queued for the streams, which then say what came and went.
///
/// # Errors
///
/// The database's.
pub(crate) async fn changed(
    cx: &PgCx,
    before: &BTreeMap<String, HostLists>,
    cause: (u64, u64),
) -> Result<(), String> {
    let now = every(cx).await?;
    for (tenant, was) in before {
        let Some(is) = now.get(tenant).filter(|is| *is != was) else {
            continue;
        };
        if tenant.is_empty() {
            let (old, new) = (was.farm(), is.farm());
            let differ = |a: &[String], b: &[String]| -> Vec<String> {
                a.iter().filter(|h| !b.contains(h)).cloned().collect()
            };
            let hosts = [differ(&old, &new), differ(&new, &old)].concat();
            crate::rdf_work::queue_hosts(cx, &hosts).await?;
            continue;
        }
        crate::common::bump_l0_epoch(cx, tenant).await?;
        let tag = [triplespace_cache_control::Tag::Tenant(tenant.clone())];
        crate::purges::queue(
            cx,
            tenant,
            &tag,
            crate::purges::Reason::Setting,
            Some(cause),
        )
        .await?;
        if (was.mode(), was.own()) != (is.mode(), is.own()) {
            crate::rdf_work::refill(cx, tenant).await?;
        }
    }
    Ok(())
}

/// The SQL that says whether the host in `column` is refused by lists given as the
/// parameters numbered `at`, `at + 1` and `at + 2`, as [`params`] makes them: what
/// [`HostLists::refuses`] says of one host, for a query over many.
pub(crate) fn refused_sql(column: &str, at: usize) -> String {
    let on = |n: usize| {
        format!(
            "EXISTS (SELECT 1 FROM unnest(${n}::text[]) d
                      WHERE {column} = d OR {column} LIKE '%.' || d)"
        )
    };
    format!("({} OR {} = ${}::boolean)", on(at), on(at + 1), at + 2)
}

/// The parameters of [`refused_sql`]: the farm's list, the wiki's, and whether it refuses
/// what is on it.
pub(crate) fn params(lists: &HostLists) -> (Vec<String>, Vec<String>, bool) {
    (lists.farm(), lists.own(), lists.mode() == HostMode::Allow)
}

/// A tenant's own links to a host its lists refuse, for the report `DeniedSitelinks`
/// (06 §4.4; 21 §3.2): each item and the page's URL, in the order of the URLs. It is a live
/// query over the tenant's own links, in the public form of every report (0047 §4.5).
///
/// implements 0026 §3 (A18)
///
/// # Errors
///
/// The database's.
pub(crate) async fn denied<C: PgClient>(
    client: &C,
    tenant: &str,
    public: &crate::reports::Public,
    offset: i64,
    limit: i64,
) -> Result<Vec<crate::reports::Row>, String> {
    // The namespace of items.
    const ITEM: i32 = 120;
    let lists = of(client, tenant).await?;
    if public.local_graph || lists.is_empty() {
        return Ok(Vec::new());
    }
    let (farm, own, listed) = params(&lists);
    let rows = client
        .query(
            &format!(
                "SELECT s.entity_id, s.url_key
                   FROM view.sitelink s
                   JOIN view.entity e ON e.tenant = $1 AND e.id = s.entity_id AND NOT e.deleted
                    AND NOT (e.id = ANY($4)) AND NOT (e.type = ANY($5))
                  WHERE s.tenant = $1 AND s.graph = 'local' AND {}
                  ORDER BY s.url_key, s.entity_id OFFSET $2 LIMIT $3",
                refused_sql("s.host", 6)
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
            ],
        )
        .await
        .map_err(|e| describe(&e))?;
    Ok(rows
        .iter()
        .map(|r| crate::reports::Row {
            ns: ITEM,
            title: r.get(0),
            value: crate::sitelinks::shown_url(r.get(1)),
            extra: serde_json::json!({}),
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row(t: &str, kind: &str, code: &str, v: Value) -> SettingRow {
        (t.into(), kind.into(), code.into(), v)
    }

    // 23 §3.1; 0026 §3 (A18): the lists follow the settings' precedence, and a lock.
    #[test]
    fn the_lists_resolve_as_settings_do() {
        let mut rows = vec![
            row("", "site", DENIED, json!(["spam.example"])),
            row("a", "site", HOSTS, json!(["a.example"])),
            row(
                "",
                "template",
                &format!("site:{HOSTS}"),
                json!(["d.example"]),
            ),
            row("", "template", &format!("site:{MODE}"), json!("deny")),
        ];
        // With no template mode the instance's defaults are not in force.
        let a = resolve(&rows, "a");
        assert_eq!(a.refuses("a.example"), Some(RefusedBy::Wiki));
        assert_eq!(a.refuses("b.example"), None);
        assert_eq!(a.refuses("www.spam.example"), Some(RefusedBy::Farm));
        assert!(!resolve(&rows, "b").has_own());
        rows.push(row("", "tenancy", "config.template", json!("defaults")));
        let a = resolve(&rows, "a");
        assert_eq!(
            (a.mode(), a.own()),
            (HostMode::Deny, vec!["a.example".into()])
        );
        let b = resolve(&rows, "b");
        assert_eq!(
            (b.mode(), b.own()),
            (HostMode::Deny, vec!["d.example".into()])
        );
        // A locked list is the instance's whatever the wiki set.
        rows[4].3 = json!("locks");
        rows.push(row(
            "",
            "tenancy",
            "locked",
            json!([format!("site:{HOSTS}")]),
        ));
        assert_eq!(resolve(&rows, "a").own(), vec!["d.example".to_string()]);
        // The shared view has the farm's list alone.
        assert_eq!(resolve(&rows, ""), a.of_farm());
    }

    #[test]
    fn what_bears_on_the_lists() {
        assert!(concerns("site", DENIED) && concerns("template", "site:sitelinks.mode"));
        assert!(concerns("tenancy", "locked"));
        assert!(!concerns("site", "sitelinks.schemes") && !concerns("role", "instance-of"));
        assert!(!concerns("template", "site:sitelinks.denied_hosts"));
    }
}
