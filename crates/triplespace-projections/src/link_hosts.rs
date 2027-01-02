//! Which hosts an item may link to, and what they are called, as a wiki reads it (06 §4.3,
//! §4.4; 0026 §2, §3): the farm's blocklist (`sitelinks.denied_hosts`), the wiki's own list
//! with its mode (`sitelinks.hosts`, `sitelinks.mode`) and the wiki's own site aliases
//! (`sitelinks.aliases`), from `view.registry`.
//!
//! They are applied when an entity is read, and to nothing that is stored: a record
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
use crate::own_pages::Own;

const DENIED: &str = "sitelinks.denied_hosts";
const HOSTS: &str = "sitelinks.hosts";
const MODE: &str = "sitelinks.mode";
const ALIASES: &str = "sitelinks.aliases";

/// How a wiki reads sitelinks: the hosts they may be to, and the sites those hosts are.
#[derive(Debug, Clone)]
pub struct LinkRules {
    /// The lists that decide which hosts a link may be to.
    pub lists: HostLists,
    /// The site aliases: the wiki's own over the embedded ones.
    pub sites: SiteRegistry,
    /// Where the wiki's own pages are, a link to which is stored by page ID (06 §4.6);
    /// `None` on the shared view.
    pub own: Option<Own>,
}

impl Default for LinkRules {
    fn default() -> Self {
        Self::new(HostLists::default(), &Value::Null)
    }
}

impl PartialEq for LinkRules {
    /// The embedded aliases are every wiki's, so the wiki's own are what can differ.
    fn eq(&self, other: &Self) -> bool {
        self.lists == other.lists
            && self.sites.sites() == other.sites.sites()
            && self.own == other.own
    }
}

impl LinkRules {
    /// The rules of `lists` and a wiki's `sitelinks.aliases`. An alias that does not read
    /// was refused as it was set, or has since had its ID or host taken by an embedded one,
    /// and is passed over.
    #[must_use]
    pub fn new(lists: HostLists, aliases: &Value) -> Self {
        Self {
            lists,
            sites: SiteRegistry::default_registry().with_own(aliases).0,
            own: None,
        }
    }

    /// Applies the rules to an entity as it is held: takes out the links to a host the lists
    /// refuse, and puts each other link whose host has an alias under it.
    // 0026 §2 (A21)
    pub fn apply(&self, entity: &mut Entity) {
        self.take_refused(entity);
        // A link already under its host is the one that is moved where an upstream's own
        // name for the site stands beside it, and the other stays as it is.
        let mut links: Vec<(String, Sitelink)> = entity
            .sitelinks
            .iter()
            .filter_map(|(k, l)| Some((k.clone(), self.sites.aliased(l)?)))
            .collect();
        links.sort_by_key(|(k, _)| !k.contains('.'));
        for (key, link) in links {
            if key != link.site && entity.sitelinks.contains_key(&link.site) {
                continue;
            }
            entity.sitelinks.remove(&key);
            entity.sitelinks.insert(link.site.clone(), link);
        }
    }

    /// Takes out of `entity` the links to a host the lists refuse, and gives them back by
    /// site.
    // 0026 §3 (A18)
    pub fn take_refused(&self, entity: &mut Entity) -> BTreeMap<String, Sitelink> {
        if self.lists.is_empty() {
            return BTreeMap::new();
        }
        let refused = |l: &Sitelink| {
            host_of(&self.sites, l).is_some_and(|h| self.lists.refuses(&h).is_some())
        };
        let (out, kept) = std::mem::take(&mut entity.sitelinks)
            .into_iter()
            .partition(|(_, l)| refused(l));
        entity.sitelinks = kept;
        out
    }
}

/// What is wrong with a wiki's own site aliases, if anything.
///
/// ```
/// use triplespace_projections::link_hosts::not_aliases;
/// let of = |host: &str| serde_json::json!([{"id": "foowiki", "host": host}]);
/// assert_eq!(not_aliases(&of("foo.example")), None);
/// assert!(not_aliases(&of("en.wikipedia.org")).unwrap().contains("enwiki"));
/// ```
#[must_use]
pub fn not_aliases(aliases: &Value) -> Option<String> {
    let (_, wrong) = SiteRegistry::default_registry().with_own(aliases);
    wrong.first().map(ToString::to_string)
}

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

/// The host a link is to, by the aliases `sites`; `None` for one that names no URL.
#[must_use]
pub fn host_of(sites: &SiteRegistry, link: &Sitelink) -> Option<String> {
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

/// One registry row that bears on the lists: its tenant, kind, code and value.
type SettingRow = (String, String, String, Value);

/// The rows that bear on the lists, of every tenant where `tenant` is `None`.
async fn rows<C: PgClient>(client: &C, tenant: Option<&str>) -> Result<Vec<SettingRow>, String> {
    Ok(client
        .query(
            "SELECT tenant, kind, code,
                    CASE WHEN kind = 'tenant' THEN coalesce(config->'base', 'null'::jsonb)
                         ELSE coalesce(config->'record'->'value', config->'value', 'null'::jsonb)
                    END
               FROM view.registry
              WHERE (tenant = '' AND (kind, code) IN
                      (('site', $2), ('template', 'site:' || $3), ('template', 'site:' || $4),
                       ('template', 'site:' || $5), ('tenancy', 'config.template'), ('tenancy', 'locked')))
                 OR (tenant = '' AND kind = 'tenant' AND ($1::text IS NULL OR code = $1))
                 OR (tenant <> '' AND ($1::text IS NULL OR tenant = $1) AND kind = 'site'
                     AND code IN ($3, $4, $5) AND NOT instance_act)",
            &[&tenant, &DENIED, &HOSTS, &MODE, &ALIASES],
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

/// The rules `rows` give `tenant`, each setting resolved as 23 §3.1 says: a locked one is the
/// instance's, else the tenant's own record, else the instance's default.
fn resolve(rows: &[SettingRow], tenant: &str) -> LinkRules {
    let at = |t: &str, kind: &str, code: &str| {
        rows.iter()
            .find(|r| r.0 == t && r.1 == kind && r.2 == code)
            .map(|r| &r.3)
    };
    let farm = at("", "site", DENIED).map(strings).unwrap_or_default();
    if tenant.is_empty() {
        let lists = HostLists::new(farm, HostMode::Allow, Vec::new());
        return LinkRules::new(lists, &Value::Null);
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
    let base = at("", "tenant", tenant).and_then(Value::as_str);
    LinkRules {
        own: base.and_then(Own::at),
        ..LinkRules::new(
            HostLists::new(farm, HostMode::parse(mode), own),
            value(ALIASES).unwrap_or(&Value::Null),
        )
    }
}

/// The rules in force on `tenant`; on the shared view (`""`), the farm's list and the
/// embedded aliases alone.
///
/// # Errors
///
/// The database's.
pub async fn of<C: PgClient>(client: &C, tenant: &str) -> Result<LinkRules, String> {
    Ok(resolve(&rows(client, Some(tenant)).await?, tenant))
}

/// Whether a configuration entry bears on any wiki's rules.
pub(crate) fn concerns(kind: &str, code: &str) -> bool {
    match kind {
        "site" => [DENIED, HOSTS, MODE, ALIASES].contains(&code),
        "template" => code
            .strip_prefix("site:")
            .is_some_and(|c| [HOSTS, MODE, ALIASES].contains(&c)),
        "tenancy" => ["config.template", "locked"].contains(&code),
        "tenant" => true,
        _ => false,
    }
}

/// The rules in force on every tenant, and on the shared view under `""`.
///
/// # Errors
///
/// The database's.
pub(crate) async fn every(cx: &PgCx) -> Result<BTreeMap<String, LinkRules>, String> {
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
            let rules = resolve(&rows, &t);
            (t, rules)
        })
        .collect())
}

/// Reaches what was answered under `before`, the rules of [`every`] tenant as they stood
/// until the configuration record at `cause`:
///
/// - each wiki whose rules changed has its L0 epoch moved, so that no process serves the old
///   ones and no `ETag` made under them is current, and its tag purged (03 §9.6);
/// - its update stream begins again where its own list or aliases changed: the stream is read
///   through them, so what the consumers hold was never told of what the list hid, or has
///   the titles the aliases gave (02 §6.4);
/// - where the farm's changed, every entity with a link to a host that was added or taken is
///   queued for the streams, which then say what came and went.
///
/// # Errors
///
/// The database's.
pub(crate) async fn changed(
    cx: &PgCx,
    before: &BTreeMap<String, LinkRules>,
    cause: (u64, u64),
) -> Result<(), String> {
    let now = every(cx).await?;
    for (tenant, was) in before {
        let Some(is) = now.get(tenant).filter(|is| *is != was) else {
            continue;
        };
        if tenant.is_empty() {
            let (old, new) = (was.lists.farm(), is.lists.farm());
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
        let own = |r: &LinkRules| (r.lists.mode(), r.lists.own());
        if own(was) != own(is) || was.sites.sites() != is.sites.sites() || was.own != is.own {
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
    let lists = of(client, tenant).await?.lists;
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
                    AND NOT (e.id = ANY($4)) AND NOT {}
                  WHERE s.tenant = $1 AND s.graph = 'local' AND {}
                  ORDER BY s.url_key, s.entity_id OFFSET $2 LIMIT $3",
                crate::acl_read::row_of_type("e", "$5"),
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
        let a = resolve(&rows, "a").lists;
        assert_eq!(a.refuses("a.example"), Some(RefusedBy::Wiki));
        assert_eq!(a.refuses("b.example"), None);
        assert_eq!(a.refuses("www.spam.example"), Some(RefusedBy::Farm));
        assert!(!resolve(&rows, "b").lists.has_own());
        rows.push(row("", "tenancy", "config.template", json!("defaults")));
        let a = resolve(&rows, "a").lists;
        assert_eq!(
            (a.mode(), a.own()),
            (HostMode::Deny, vec!["a.example".into()])
        );
        let b = resolve(&rows, "b").lists;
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
        assert_eq!(
            resolve(&rows, "a").lists.own(),
            vec!["d.example".to_string()]
        );
        // The shared view has the farm's list alone.
        assert_eq!(resolve(&rows, "").lists, a.of_farm());
    }

    // 0026 §2 (A21): a wiki's aliases are a setting like the lists, and the shared view has
    // none.
    #[test]
    fn a_wikis_aliases_are_read_as_its_lists_are() {
        let site = |id: &str| json!([{"id": id, "host": "foo.example"}]);
        let rows = vec![
            row("a", "site", ALIASES, site("foowiki")),
            row(
                "",
                "template",
                &format!("site:{ALIASES}"),
                site("barwiki_x"),
            ),
            row("", "tenancy", "config.template", json!("defaults")),
        ];
        let id = |t: &str| {
            let r = resolve(&rows, t);
            r.sites.by_host("foo.example").map(|s| s.id.clone())
        };
        assert_eq!(id("a").as_deref(), Some("foowiki"));
        assert_eq!(id("b").as_deref(), Some("barwiki_x"));
        assert_eq!(id(""), None);
        assert!(resolve(&rows, "a") != resolve(&rows, "b"));
    }

    // 06 §4.3; 0026 §2 (A21): the rules are applied to an entity as it is held: a refused
    // link goes, and one of an aliased host is under the alias. Where an upstream's own name
    // for the site stands beside the link by host, the link by host is the alias's.
    #[test]
    fn an_entity_is_read_through_the_rules() {
        let held = json!({"type": "item", "id": "Q1", "labels": {}, "descriptions": {},
            "aliases": {}, "claims": {}, "sitelinks": {
                "foo.example": {"site": "foo.example", "title": "/wiki/A_b", "badges": ["Q7"]},
                "foo_up": {"site": "foo_up", "title": "C", "badges": [], "url": "https://foo.example/wiki/C"},
                "spam.example": {"site": "spam.example", "title": "/", "badges": []},
                "enwiki": {"site": "enwiki", "title": "D", "badges": []}}});
        let mut entity = Entity::from_value(held).unwrap().entity;
        let lists = HostLists::new(vec!["spam.example".into()], HostMode::Allow, Vec::new());
        let aliases = json!([{"id": "foowiki", "host": "foo.example"}]);
        LinkRules::new(lists, &aliases).apply(&mut entity);
        let got: Vec<_> = entity
            .sitelinks
            .iter()
            .map(|(k, l)| (k.as_str(), l.title.as_str(), l.badges.len()))
            .collect();
        assert_eq!(
            got,
            [
                ("enwiki", "D", 0),
                ("foo_up", "C", 0),
                ("foowiki", "A b", 1)
            ]
        );
    }

    #[test]
    fn what_bears_on_the_lists() {
        assert!(concerns("site", DENIED) && concerns("template", "site:sitelinks.mode"));
        assert!(concerns("tenancy", "locked"));
        assert!(!concerns("site", "sitelinks.schemes") && !concerns("role", "instance-of"));
        assert!(!concerns("template", "site:sitelinks.denied_hosts"));
    }
}
