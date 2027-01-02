//! Sitelinks to the tenant's own pages (06 §4.6; 0038 §6): a link to a page here is stored
//! by the page's permanent address, `{base}/page/{page ID}`, the page's node in RDF
//! (02 §5.5), and not by its title.
//!
//! The address is a URL like any other, so the log, `view.sitelink` and the checks of §4.2
//! hold it as they hold every link. What is here is the two ways between it and a title:
//! what a link, as it is written, names ([`resolve`]), and the title and URL the page has
//! now, as the link is read ([`place`]). So a page moves and no record is written.
//!
//! A mirror's link to the tenant's host is a URL, and stays one. It is the same page as an
//! address where the URL's title is that page's (`same_pages`), which is what the lookup
//! and the rule that a local link wins ask (§4.5).

use std::collections::{BTreeMap, BTreeSet};

use scatter_log_postgres::PgClient;
use scatter_normalize::{ValueKey, normalize_url};
use scatter_titles::{FirstLetterOnly, Namespace, Namespaces, Title};
use scatter_wikibase_model::entity::{Entity, Sitelink};
use scatter_wikibase_model::sites::{Site, SiteRegistry, host_and_path};

use triplespace_cache_control::Subject;

use crate::acl_read::Hidden;
use crate::backend::PgCx;
use crate::common::{Partitions, describe};
use crate::link_hosts::LinkRules;
use crate::pages::TenantNames;
use crate::queries::pages::{self, Page};

// What only a link to the tenant's own host runs is boxed: every read of an entity goes
// through here, and its future should not hold the room for it.

/// The namespace of threads, which are pages no sitelink may be to.
const THREAD: i32 = 214;

/// Where a tenant's pages are: its registered base.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Own {
    /// The base, normalized and without a slash at its end.
    base: String,
}

/// What a link to the tenant's own host names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Named {
    /// A page, by its ID.
    Page(u64),
    /// A title, as it is written.
    Title(String),
    /// Nothing that is the address of a page.
    Nothing,
}

fn without_scheme(url: &str) -> &str {
    url.split_once("://").map_or(url, |(_, rest)| rest)
}

impl Own {
    /// The pages of a tenant at `base`; `None` for a base that is no URL.
    #[must_use]
    pub fn at(base: &str) -> Option<Self> {
        let base = normalize_url(base, &["https", "http"]).ok()?;
        Some(Self {
            base: base.trim_end_matches('/').to_string(),
        })
    }

    /// A page's permanent address.
    #[must_use]
    pub fn address(&self, page: u64) -> String {
        format!("{}/page/{page}", self.base)
    }

    /// The link to a page as it is stored, without badges.
    #[must_use]
    pub fn link(&self, page: u64) -> Option<Sitelink> {
        SiteRegistry::default_registry()
            .sitelink_at(&self.address(page), &["https", "http"])
            .ok()
    }

    /// The server's article path, as a site's.
    fn articles(&self) -> Site {
        Site {
            id: String::new(),
            host: without_scheme(&self.base).to_string(),
            path: "/wiki/$1".to_string(),
            language: None,
            group: None,
        }
    }

    /// The URL of a title here.
    #[must_use]
    pub fn url(&self, title: &str) -> String {
        let url = self.articles().url_for_title(title);
        let path = self.path(&url).unwrap_or_default();
        format!("{}{path}", self.base)
    }

    /// A title as a URL has it, decoded.
    fn decoded(&self, title: &str) -> Option<String> {
        let site = self.articles();
        site.title_for_url(&format!("https://{}/wiki/{title}", site.host))
    }

    /// The path of a normalized URL on the tenant's host, under `https` or `http`; `None`
    /// for a URL of another host, or of another port of this one.
    fn path<'a>(&self, url: &'a str) -> Option<&'a str> {
        let rest = without_scheme(url).strip_prefix(without_scheme(&self.base))?;
        rest.starts_with(['/', '?', '#']).then_some(rest)
    }

    /// Whether `url` is a page's permanent address here.
    #[must_use]
    pub fn is_address(&self, url: &str) -> bool {
        self.addressed(url).is_some()
    }

    fn addressed(&self, url: &str) -> Option<u64> {
        self.path(url)?.strip_prefix("/page/")?.parse().ok()
    }

    /// The page whose address the link is, where it is one: what a link is stored as.
    #[must_use]
    pub fn stored(&self, link: &Sitelink) -> Option<u64> {
        let url = SiteRegistry::default_registry().sitelink_url(link)?;
        self.addressed(&url)
    }

    /// Whether `host` is the tenant's.
    #[must_use]
    pub fn hosts(&self, host: &str) -> bool {
        host_and_path(&self.base).0 == host
    }

    /// What a link names, where it is to the tenant's host; `None` where it is not. A title
    /// beside the host, as a site's is given, is one where it is no path.
    fn named_by(&self, sites: &SiteRegistry, link: &Sitelink) -> Option<Named> {
        let known = SiteRegistry::default_registry();
        match known.sitelink_key(link) {
            Some(key) => self.named(sites, crate::resolvers::bare_key(&key)),
            None => (known.site_host(&link.site))
                .filter(|h| self.hosts(h))
                .map(|_| Named::Title(link.title.clone())),
        }
    }

    /// What the normalized `url` names, where it is on the tenant's host; `None` where it is
    /// not. A section named with a page is left aside: the link is to the page.
    #[must_use]
    pub fn named(&self, sites: &SiteRegistry, url: &str) -> Option<Named> {
        let path = self.path(url)?;
        let path = path.split('#').next().unwrap_or(path);
        let (path, query) = path.split_once('?').unwrap_or((path, ""));
        let asked = |name: &str| {
            query
                .split('&')
                .filter_map(|p| p.split_once('='))
                .find(|(k, _)| *k == name)
                .map(|(_, v)| v)
        };
        let id = |v: &str| v.parse().map_or(Named::Nothing, Named::Page);
        if let Some(page) = path.strip_prefix("/page/") {
            return Some(id(page));
        }
        // The tenant's alias for its host may say another article path than the server's.
        let (host, _) = host_and_path(url);
        let aliased = sites.by_host(host).and_then(|s| s.title_for_url(url));
        Some(match path {
            "/w/index.php" | "/index.php" => match (asked("title"), asked("curid")) {
                (Some(t), _) => self
                    .decoded(&t.replace('+', "_"))
                    .map_or(Named::Nothing, Named::Title),
                (None, Some(page)) => id(page),
                (None, None) => Named::Nothing,
            },
            _ => aliased
                .or_else(|| self.decoded(path.strip_prefix("/wiki/")?))
                .map_or(Named::Nothing, Named::Title),
        })
    }
}

/// Whether the namespace's pages may be linked (06 §4.6): a document namespace's, which is
/// neither a talk namespace, nor the threads', nor one whose pages are entities.
fn linkable(ns: &Namespace) -> bool {
    ns.holds_pages(|_| true) && ns.id % 2 == 0 && ns.id != THREAD && !ns.is_entity_namespace()
}

/// The namespaces under the names the tenant writes them by, entity sources' included.
async fn names<C: PgClient>(
    client: &C,
    tenant: &str,
) -> Result<std::sync::Arc<Namespaces>, String> {
    Ok(TenantNames::load(client, tenant).await?.named())
}

/// Whether everyone who may read the tenant may read the page, whatever the tenant's own
/// restriction (09 §4.7): an entity's JSON is one for every reader, so the title of a page
/// that some may not read is in none.
async fn public<C: Partitions>(client: &C, tenant: &str, page: u64) -> Result<bool, String> {
    let chain = crate::acl_read::page_chain(client, tenant, page).await?;
    Ok(crate::inverse::open(&chain))
}

/// The live page with an ID, that everyone may read and a link may be to.
async fn live<C: Partitions>(
    client: &C,
    tenant: &str,
    names: &Namespaces,
    page: u64,
) -> Result<Option<Page>, String> {
    let found = pages::by_id(client, tenant, &Hidden::NONE, page)
        .await
        .map_err(|e| describe(&e))?
        .filter(|p| names.get(p.ns).is_some_and(linkable));
    match found {
        Some(p) if public(client, tenant, p.page_id).await? => Ok(Some(p)),
        _ => Ok(None),
    }
}

/// The pages a name may mean, the nearest first: for a title, the page that has it and,
/// where that is a redirect to a page here, the page it is to.
async fn meant<C: Partitions>(
    client: &C,
    tenant: &str,
    table: &Namespaces,
    named: &Named,
) -> Result<Vec<Page>, String> {
    let title = match named {
        Named::Nothing => return Ok(Vec::new()),
        Named::Page(id) => {
            return Ok(Box::pin(live(client, tenant, table, *id))
                .await?
                .into_iter()
                .collect());
        }
        Named::Title(t) => t,
    };
    let Some(title) = Title::normalize(title, table, &FirstLetterOnly) else {
        return Ok(Vec::new());
    };
    let Some(page) = pages::by_title(client, tenant, &Hidden::NONE, &title)
        .await
        .map_err(|e| describe(&e))?
    else {
        return Ok(Vec::new());
    };
    let mut out: Vec<Page> = Box::pin(live(client, tenant, table, page.page_id))
        .await?
        .into_iter()
        .collect();
    if page.is_redirect && !out.is_empty() {
        let id = i64::try_from(page.page_id).map_err(|e| e.to_string())?;
        let to = pages::redirect_target(client, tenant, id)
            .await
            .map_err(|e| describe(&e))?
            .flatten()
            .and_then(|t| u64::try_from(t).ok());
        if let Some(to) = to {
            out.extend(Box::pin(live(client, tenant, table, to)).await?);
        }
    }
    Ok(out)
}

/// Links that a write names, as they are stored: one to the tenant's own host by the page's
/// address, whatever it was written by, and any other as it is. A title that is a redirect
/// to a page here is that page, so that a page's former title still names it; an address is
/// of the page itself, redirect or not.
///
/// An `Err` among them is the refusal of a link that names no page here that a link may be
/// to and everyone may read, in the same words whichever it is.
///
/// # Errors
///
/// The database's.
// 0038 §6 (A20)
pub async fn resolve<C: Partitions>(
    client: &C,
    tenant: &str,
    rules: &LinkRules,
    links: Vec<Sitelink>,
) -> Result<Vec<Result<Sitelink, String>>, String> {
    let mut table = None;
    let mut out = Vec::with_capacity(links.len());
    for link in links {
        let Some((own, named)) =
            (rules.own.as_ref()).and_then(|own| Some((own, own.named_by(&rules.sites, &link)?)))
        else {
            out.push(Ok(link));
            continue;
        };
        let spaces = match &table {
            Some(spaces) => spaces,
            None => table.insert(Box::pin(names(client, tenant)).await?),
        };
        let page = Box::pin(meant(client, tenant, spaces, &named)).await?.pop();
        out.push(match page.and_then(|p| own.link(p.page_id)) {
            Some(stored) => Ok(Sitelink {
                badges: link.badges,
                ..stored
            }),
            None => Err(missing(&named, &link)),
        });
    }
    Ok(out)
}

fn missing(named: &Named, link: &Sitelink) -> String {
    match named {
        Named::Title(t) => format!(
            "There is no page \"{t}\" on this wiki that an item can link to. Talk pages, \
             threads and entities cannot be linked, nor can a page that not everyone may read."
        ),
        Named::Page(id) => {
            format!("There is no page {id} on this wiki that an item can link to.")
        }
        Named::Nothing => {
            let url = SiteRegistry::default_registry().sitelink_url(link);
            let url = url.as_ref().unwrap_or(&link.title);
            format!("\"{url}\" is not the address of a page on this wiki.")
        }
    }
}

/// A page of the tenant that an entity links to, as the entity is read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placed {
    /// Its page ID.
    pub page: u64,
    /// Its permanent address, its node in RDF.
    pub address: String,
    /// Its title, with the namespace's name.
    pub title: String,
}

/// The tenant's own pages that an entity links to, by the URL each link is given.
pub type Linked = BTreeMap<String, Placed>;

/// Names the tenant's own pages among the links of `entity`, as it is read, by their nodes
/// and titles, which is how RDF says them (02 §5.5), and answers each node with its page's
/// URL.
pub fn nodes(entity: &mut Entity, pages: &Linked) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for link in entity.sitelinks.values_mut() {
        let url = SiteRegistry::default_registry().sitelink_url(link);
        let Some((url, page)) = url.and_then(|u| pages.get_key_value(&u)) else {
            continue;
        };
        link.url = Some(page.address.clone());
        link.title.clone_from(&page.title);
        out.push((page.address.clone(), url.clone()));
    }
    out
}

/// The link to a page under the title and URL it has now, before the tenant's aliases are
/// applied, and the page; `None` for a page that is deleted or that not everyone may read.
async fn now<C: Partitions>(
    client: &C,
    tenant: &str,
    own: &Own,
    names: &Namespaces,
    page: u64,
    link: &Sitelink,
) -> Result<Option<(Sitelink, String, Placed)>, String> {
    let Some(row) = Box::pin(live(client, tenant, names, page)).await? else {
        return Ok(None);
    };
    let Some(title) = Title::in_namespace(row.ns, &row.title, names, &FirstLetterOnly) else {
        return Ok(None);
    };
    let title = title.prefixed(names);
    let known = SiteRegistry::default_registry();
    let Ok(at) = known.sitelink_at(&own.url(&title), &["https", "http"]) else {
        return Ok(None);
    };
    let Some(url) = known.sitelink_url(&at) else {
        return Ok(None);
    };
    let placed = Placed {
        page,
        address: own.address(page),
        title,
    };
    Ok(Some((
        Sitelink {
            badges: link.badges.clone(),
            ..at
        },
        url,
        placed,
    )))
}

/// Gives each link of `entity` to one of the tenant's own pages the title and URL the page
/// has now, and takes out one whose page is deleted or hidden, which comes back with it
/// (06 §4.6). Answers the pages linked. An entity with no such link costs nothing.
///
/// # Errors
///
/// The database's.
// 0038 §6 (A20)
pub async fn place<C: Partitions>(
    client: &C,
    tenant: &str,
    rules: &LinkRules,
    entity: &mut Entity,
) -> Result<Linked, String> {
    let mut out = Linked::new();
    let Some(own) = &rules.own else {
        return Ok(out);
    };
    let stored: Vec<(String, u64)> = entity
        .sitelinks
        .iter()
        .filter_map(|(site, l)| Some((site.clone(), own.stored(l)?)))
        .collect();
    if stored.is_empty() {
        return Ok(out);
    }
    let names = Box::pin(names(client, tenant)).await?;
    for (site, page) in stored {
        let Some(link) = entity.sitelinks.remove(&site) else {
            continue;
        };
        if let Some((link, url, placed)) =
            Box::pin(now(client, tenant, own, &names, page, &link)).await?
        {
            entity.sitelinks.insert(link.site.clone(), link);
            out.insert(url, placed);
        }
    }
    Ok(out)
}

/// One stored link, as [`place`] gives it; any other as it is. `None` where its page is not
/// shown.
///
/// # Errors
///
/// The database's.
pub async fn place_one<C: Partitions>(
    client: &C,
    tenant: &str,
    rules: &LinkRules,
    link: &Sitelink,
) -> Result<Option<Sitelink>, String> {
    let Some((own, page)) = rules
        .own
        .as_ref()
        .and_then(|own| Some((own, own.stored(link)?)))
    else {
        return Ok(Some(link.clone()));
    };
    let names = Box::pin(names(client, tenant)).await?;
    let found = Box::pin(now(client, tenant, own, &names, page, link)).await?;
    Ok(found.map(|(l, _, _)| l))
}

/// The other URLs that are the page each of `keys` is, for those on the tenant's own host,
/// the nearest first: for a title its page's address, and a redirect's target's after it;
/// for an address the title the page has now. Keys of other hosts are not in the answer.
///
/// # Errors
///
/// The database's.
pub(crate) async fn same_pages<C: Partitions>(
    client: &C,
    tenant: &str,
    rules: &LinkRules,
    keys: &[ValueKey],
) -> Result<BTreeMap<ValueKey, Vec<ValueKey>>, String> {
    let mut out = BTreeMap::new();
    let Some(own) = &rules.own else {
        return Ok(out);
    };
    let asked: Vec<(&ValueKey, Named)> = keys
        .iter()
        .filter_map(|k| Some((k, own.named(&rules.sites, crate::resolvers::bare_key(k))?)))
        .collect();
    if asked.is_empty() {
        return Ok(out);
    }
    let names = Box::pin(names(client, tenant)).await?;
    for (key, named) in asked {
        let mut same: Vec<ValueKey> = Vec::new();
        for page in Box::pin(meant(client, tenant, &names, &named)).await? {
            let urls = [Some(own.address(page.page_id)), url_of(own, &names, &page)];
            for url in urls.into_iter().flatten() {
                if let Ok(k) = ValueKey::url(&url, &["https", "http"])
                    && k != *key
                    && !same.contains(&k)
                {
                    same.push(k);
                }
            }
        }
        if !same.is_empty() {
            out.insert(key.clone(), same);
        }
    }
    Ok(out)
}

/// The mirrored links to the tenant's own pages that an item of the tenant's has by another
/// URL, each as its key beside that other, the nearest first: what [`same_pages`] says of
/// those links, for the report that lists what each lost. Every mirrored link to the
/// tenant's host is read, and whose page no item of the tenant's links to is asked of them
/// all at once, so that only the pages both link to are looked at one by one.
///
/// # Errors
///
/// The database's.
pub(crate) async fn same_as_linked<C: Partitions>(
    client: &C,
    tenant: &str,
    rules: &LinkRules,
) -> Result<Vec<(String, String)>, String> {
    let key = |url: &str| ValueKey::url(url, &["https", "http"]).ok();
    let Some(own) = &rules.own else {
        return Ok(Vec::new());
    };
    // An address without its number.
    let Some(address) = key(&own.address(0)) else {
        return Ok(Vec::new());
    };
    let address = address.as_str().trim_end_matches('0');
    let back: String = host_and_path(&own.base).0.chars().rev().collect();
    let mirrored: Vec<(ValueKey, Named)> = client
        .query(
            "SELECT DISTINCT s.url_key FROM view.sitelink s
              WHERE s.tenant IN ($1, '') AND (reverse(s.host) COLLATE \"C\") = $2
                AND s.graph <> 'local'",
            &[&tenant, &back],
        )
        .await
        .map_err(|e| describe(&e))?
        .iter()
        .filter_map(|r| crate::resolvers::stored_key(r.get(0)))
        .filter_map(|k| {
            let named = own.named(&rules.sites, crate::resolvers::bare_key(&k))?;
            Some((k, named))
        })
        .collect();
    if mirrored.is_empty() {
        return Ok(Vec::new());
    }
    let table = Box::pin(names(client, tenant)).await?;
    let mut both: BTreeSet<usize> = BTreeSet::new();
    let (mut at, mut spaces, mut titles) = (Vec::new(), Vec::new(), Vec::new());
    for (n, (_, named)) in mirrored.iter().enumerate() {
        match named {
            Named::Page(_) => {
                both.insert(n);
            }
            Named::Title(t) => {
                if let Some(title) = Title::normalize(t, &table, &FirstLetterOnly) {
                    at.push(i64::try_from(n).map_err(|e| e.to_string())?);
                    spaces.push(title.namespace());
                    titles.push(title.text().to_string());
                }
            }
            Named::Nothing => {}
        }
    }
    let linked = client
        .query(
            "SELECT DISTINCT a.n
               FROM unnest($2::bigint[], $3::int[], $4::text[]) AS a(n, ns, title)
               JOIN view.page p ON p.tenant = $1 AND p.ns = a.ns AND p.title = a.title
                AND NOT p.deleted
               LEFT JOIN view.redirect r ON r.tenant = p.tenant AND r.page_id = p.page_id
               JOIN view.sitelink s ON s.tenant = p.tenant AND s.graph = 'local'
                AND s.url_key IN ($5 || p.page_id, $5 || r.target_page_id)",
            &[&tenant, &at, &spaces, &titles, &address],
        )
        .await
        .map_err(|e| describe(&e))?;
    both.extend(
        linked
            .iter()
            .filter_map(|r| usize::try_from(r.get::<_, i64>(0)).ok()),
    );
    let keys: Vec<ValueKey> = both.iter().map(|n| mirrored[*n].0.clone()).collect();
    let same = Box::pin(same_pages(client, tenant, rules, &keys)).await?;
    let pairs = same.iter().flat_map(|(theirs, others)| {
        let pair = |ours: &ValueKey| (theirs.as_str().to_string(), ours.as_str().to_string());
        others.iter().map(pair)
    });
    Ok(pairs.collect())
}

/// The titles of the live pages that redirect to the title of one of these pages, whether or
/// not that one is live itself.
async fn redirects_to<C: PgClient>(
    client: &C,
    tenant: &str,
    pages: &[i64],
) -> Result<Vec<(i32, String)>, String> {
    Ok(client
        .query(
            "SELECT p.ns, p.title FROM view.page t
               JOIN view.redirect r ON r.tenant = t.tenant AND r.target_ns = t.ns
                AND r.target_title = t.title
               JOIN view.page p ON p.tenant = r.tenant AND p.page_id = r.page_id
                AND NOT p.deleted
              WHERE t.tenant = $1 AND t.page_id = ANY($2)",
            &[&tenant, &pages],
        )
        .await
        .map_err(|e| describe(&e))?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect())
}

/// The URLs of the titles that redirect to the page of each of `keys` that is the address of
/// one here: a mirror's link by such a title is to that page ([`same_pages`] says it of the
/// title), so what an item's link by the address changes is that one's too.
///
/// # Errors
///
/// The database's.
pub(crate) async fn redirecting<C: PgClient>(
    client: &C,
    tenant: &str,
    rules: &LinkRules,
    keys: &[ValueKey],
) -> Result<Vec<(ValueKey, ValueKey)>, String> {
    let Some(own) = &rules.own else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    let mut table = None;
    for key in keys {
        let Some(page) = own.addressed(crate::resolvers::bare_key(key)) else {
            continue;
        };
        let id = i64::try_from(page).map_err(|e| e.to_string())?;
        for (ns, title) in redirects_to(client, tenant, &[id]).await? {
            let names = match &table {
                Some(names) => names,
                None => table.insert(Box::pin(names(client, tenant)).await?),
            };
            let title = Title::in_namespace(ns, &title, names, &FirstLetterOnly);
            let url = title.map(|t| own.url(&t.prefixed(names)));
            if let Some(Ok(k)) = url.map(|u| ValueKey::url(&u, &["https", "http"])) {
                out.push((key.clone(), k));
            }
        }
    }
    Ok(out)
}

/// The tenants whose own pages are on one of `hosts`: each whose registered base is.
///
/// # Errors
///
/// The database's.
pub(crate) async fn tenants_at<C: PgClient>(
    client: &C,
    hosts: &BTreeSet<String>,
) -> Result<Vec<String>, String> {
    if hosts.is_empty() {
        return Ok(Vec::new());
    }
    let bases = crate::queries::registry::tenant_bases(client)
        .await
        .map_err(|e| describe(&e))?;
    let at = |base: &str| Own::at(base).is_some_and(|own| hosts.iter().any(|h| own.hosts(h)));
    Ok(bases
        .into_iter()
        .filter(|(_, base)| base.as_deref().is_some_and(at))
        .map(|(tenant, _)| tenant)
        .collect())
}

fn url_of(own: &Own, names: &Namespaces, page: &Page) -> Option<String> {
    let title = Title::in_namespace(page.ns, &page.title, names, &FirstLetterOnly)?;
    Some(own.url(&title.prefixed(names)))
}

/// What a change to `pages` changes of the entities that link to them: the entities whose
/// link is to one of them by its address, with the other members of their clusters, whose
/// answers the caller makes stale. An entity with a mirror's link to the title a page has,
/// or to one of `former`, the titles one had, or to one that redirects to it, is queued for
/// composition, since the page may now be another's, or no longer (06 §4.5).
///
/// # Errors
///
/// The database's.
pub(crate) async fn linked_to(
    cx: &PgCx,
    tenant: &str,
    changed: &[u64],
    former: &[(i32, String)],
) -> Result<BTreeSet<String>, String> {
    let mut out = BTreeSet::new();
    if tenant.is_empty() || changed.is_empty() {
        return Ok(out);
    }
    let rules = cx.link_rules(tenant).await?;
    let Some(own) = &rules.own else {
        return Ok(out);
    };
    let key = |url: &str| {
        ValueKey::url(url, &["https", "http"])
            .ok()
            .map(|k| k.as_str().to_string())
    };
    let addresses: Vec<String> = changed
        .iter()
        .filter_map(|p| key(&own.address(*p)))
        .collect();
    let rows = cx
        .query(
            "SELECT DISTINCT entity_id FROM view.sitelink WHERE tenant = $1 AND url_key = ANY($2)",
            &[&tenant, &addresses],
        )
        .await
        .map_err(|e| describe(&e))?;
    if rows.is_empty() {
        // No item has a page of these, so a mirror's link to one loses it to nobody.
        return Ok(out);
    }
    for r in &rows {
        let id: String = r.get(0);
        out.extend(crate::identity::members(cx, tenant, &id).await?);
        out.insert(id);
    }
    let names = Box::pin(names(cx, tenant)).await?;
    let ids: Vec<i64> = changed
        .iter()
        .filter_map(|p| i64::try_from(*p).ok())
        .collect();
    let mut titles: Vec<(i32, String)> = cx
        .query(
            "SELECT ns, title FROM view.page WHERE tenant = $1 AND page_id = ANY($2)",
            &[&tenant, &ids],
        )
        .await
        .map_err(|e| describe(&e))?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    titles.extend(former.iter().cloned());
    titles.extend(redirects_to(cx, tenant, &ids).await?);
    let urls: Vec<String> = titles
        .iter()
        .filter_map(|(ns, t)| Title::in_namespace(*ns, t, &names, &FirstLetterOnly))
        .filter_map(|t| key(&own.url(&t.prefixed(&names))))
        .collect();
    let mirrored: Vec<String> = cx
        .query(
            "SELECT DISTINCT entity_id FROM view.sitelink
              WHERE tenant IN ($1, '') AND url_key = ANY($2) AND graph <> 'local'",
            &[&tenant, &urls],
        )
        .await
        .map_err(|e| describe(&e))?
        .iter()
        .map(|r| r.get(0))
        .collect();
    crate::inverse::queue(cx, tenant, &mirrored).await?;
    Ok(out)
}

/// [`linked_to`], for the pages among `subjects`, whose answers changed where they are.
///
/// # Errors
///
/// The database's.
pub(crate) async fn showing(
    cx: &PgCx,
    tenant: &str,
    subjects: &[Subject],
) -> Result<BTreeSet<String>, String> {
    let page = |s: &Subject| match s {
        Subject::Page(id) => Some(*id),
        _ => None,
    };
    let pages: Vec<u64> = subjects.iter().filter_map(page).collect();
    Box::pin(linked_to(cx, tenant, &pages, &[])).await
}

/// Makes stale the answers about the entities that link to a page that moved, and queues
/// them for the update stream: their links have another title and URL, and no record of
/// theirs says so.
///
/// # Errors
///
/// The database's.
// 0038 §6 (A20)
pub(crate) async fn moved(
    cx: &PgCx,
    tenant: &str,
    page: u64,
    former: (i32, String),
    cause: (u64, u64),
) -> Result<(), String> {
    let ids: Vec<String> = Box::pin(linked_to(cx, tenant, &[page], &[former]))
        .await?
        .into_iter()
        .collect();
    if ids.is_empty() {
        return Ok(());
    }
    crate::generation::bump(cx, tenant, &ids, &[]).await?;
    let subjects: Vec<Subject> = ids.iter().map(|id| Subject::Entity(id.clone())).collect();
    let tags = triplespace_cache_control::tags_of(&subjects);
    crate::purges::queue(cx, tenant, &tags, crate::purges::Reason::Move, Some(cause)).await?;
    let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
    crate::rdf_work::queue(cx, tenant, &ids).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(own: &Own, url: &str) -> Option<Named> {
        own.named(SiteRegistry::default_registry(), url)
    }

    // 06 §4.6; 0038 §6: every address of a page here names it, by its ID or its title, and
    // one of another host or port is not here.
    #[test]
    fn a_url_of_the_wikis_own_names_a_page() {
        let own = Own::at("https://wiki.example/").unwrap();
        let title = |t: &str| Some(Named::Title(t.to_string()));
        for (url, is) in [
            ("https://wiki.example/page/12", Some(Named::Page(12))),
            ("http://wiki.example/page/12#a", Some(Named::Page(12))),
            ("https://wiki.example/page/x", Some(Named::Nothing)),
            (
                "https://wiki.example/wiki/Caf%C3%A9_bar#a",
                title("Café bar"),
            ),
            (
                "https://wiki.example/wiki/Project:Foo?x=1",
                title("Project:Foo"),
            ),
            (
                "https://wiki.example/w/index.php?title=A_b&oldid=3",
                title("A b"),
            ),
            (
                "https://wiki.example/w/index.php?curid=7",
                Some(Named::Page(7)),
            ),
            ("https://wiki.example/", Some(Named::Nothing)),
            ("https://wiki.example/wiki/", Some(Named::Nothing)),
            ("https://wiki.example:8443/wiki/A", None),
            ("https://wiki.example.org/wiki/A", None),
            ("https://en.wikipedia.org/wiki/A", None),
        ] {
            assert_eq!(named(&own, url), is, "{url}");
        }
    }

    // A tenant's alias for its own host says where its articles are.
    #[test]
    fn the_wikis_own_alias_says_its_article_path() {
        let own = Own::at("https://wiki.example").unwrap();
        let of = serde_json::json!([{"id": "homewiki", "host": "wiki.example", "path": "/a/$1"}]);
        let (sites, wrong) = SiteRegistry::default_registry().with_own(&of);
        assert!(wrong.is_empty(), "{wrong:?}");
        let is = own.named(&sites, "https://wiki.example/a/Foo_bar");
        assert_eq!(is, Some(Named::Title("Foo bar".into())));
    }

    // 0038 §6 (A20): what is stored is the page's address, under the host.
    #[test]
    fn a_page_is_stored_by_its_address() {
        for base in [
            "https://wiki.example",
            "http://127.0.0.1:8080",
            "http://localhost:8080",
        ] {
            let Some(own) = Own::at(base) else { continue };
            let Some(link) = own.link(12) else { continue };
            assert_eq!(own.stored(&link), Some(12), "{base}");
        }
        let own = Own::at("https://wiki.example").unwrap();
        let link = own.link(12).unwrap();
        assert_eq!(
            (link.site.as_str(), link.title.as_str(), &link.url),
            ("wiki.example", "/page/12", &None)
        );
        assert_eq!(
            own.stored(&Sitelink {
                title: "/wiki/A".into(),
                ..link
            }),
            None
        );
    }

    #[test]
    fn only_document_pages_are_linked() {
        let ok: Vec<i32> = Namespaces::embedded()
            .iter()
            .filter(|n| linkable(n))
            .map(|n| n.id)
            .collect();
        assert!(
            [0, 2, 4, 6, 12, 14].iter().all(|n| ok.contains(n)),
            "{ok:?}"
        );
        let not = [-1, 1, 3, 120, 121, 122, 210, THREAD, 215, 220];
        assert!(!not.iter().any(|n| ok.contains(n)), "{ok:?}");
    }
}
