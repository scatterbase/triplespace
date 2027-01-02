//! Sitelinks at the Action API (06 §4; 0026 §7; mediawiki-compat §4): a site and title, or
//! a URL, read as the one link they name; the item that has a page; the check that a page
//! is on one item; `wbsetsitelink` and `wblinktitles`.
//!
//! A site is an alias's ID (`enwiki`), with a title, or a host (`museum.example`), with a
//! path; either form is stored as [`SiteRegistry::sitelink_at`] writes it. An alias may be
//! the tenant's own (§4.3): what a caller names is read with it, and the entity a write
//! starts from and leaves is without it, as it is stored. A link to one of the tenant's own
//! pages is stored by the page's permanent address (§4.6;
//! [`triplespace_projections::own_pages`]), whatever it was written by.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use scatter_ingest::sitelinks::Taken;
use scatter_normalize::url::DEFAULT_SCHEMES;
use scatter_normalize::{UrlError, ValueKey};
use scatter_wikibase_changeset::Operation;
use scatter_wikibase_model::entity::{Entity, EntityType, Sitelink};
use scatter_wikibase_model::id::EntityId;
use scatter_wikibase_model::sites::{Site, SiteRegistry};
use scatter_wikibase_resolve::{Contribution, same_page};
use serde_json::{Map, Value, json};
use triplespace_projections::common::{MAX_KEY, Partitions as _};
use triplespace_projections::link_hosts::{HostMode, LinkRules, RefusedBy, host_of, host_of_key};
use triplespace_projections::own_pages::{Own, place_one, resolve};
use triplespace_projections::read::Current;
use triplespace_projections::sitelinks::{Holder, holders};

use super::write::{
    Subject, check_badges, existing, new_subject, save_with, subject_from_id_or_new,
};
use crate::api::Ctx;
use crate::edit::EditMeta;
use crate::response::{ApiError, ApiResponse};

/// The characters no MediaWiki title holds, so that a link to one is to no page.
const NOT_IN_A_TITLE: &[char] = &['#', '<', '>', '[', ']', '{', '}', '|', '\n'];

/// What a caller's sitelinks are read with: the tenant's site aliases, and the URL schemes
/// a sitelink of it may have.
#[derive(Debug, Clone)]
pub(super) struct Reading {
    schemes: Vec<String>,
    rules: Arc<LinkRules>,
    /// The links of an edit to the tenant's own pages, by the URL each was written with: as
    /// each is stored, or why it cannot be.
    own: BTreeMap<ValueKey, Result<Sitelink, String>>,
}

impl Default for Reading {
    /// With the embedded aliases and the schemes a tenant has until it says otherwise.
    fn default() -> Self {
        Self {
            schemes: DEFAULT_SCHEMES.iter().map(ToString::to_string).collect(),
            rules: Arc::default(),
            own: BTreeMap::new(),
        }
    }
}

impl Reading {
    /// The reading of a write on the request's tenant.
    pub(super) async fn of(ctx: &Ctx) -> Result<Self, ApiError> {
        Ok(Self {
            schemes: schemes(ctx).await?,
            rules: rules(ctx).await?,
            own: BTreeMap::new(),
        })
    }

    /// The reading of the `sitelinks` of `wbeditentity`'s `data`, which finds the pages of
    /// the tenant's own among them, so that [`merge`] asks nothing.
    pub(super) async fn of_data(ctx: &Ctx, data: &Value) -> Result<Self, ApiError> {
        let mut reading = Self::of(ctx).await?;
        let links: Vec<Sitelink> = entries(data)
            .iter()
            .filter_map(|e| read(e.site, e.title.filter(|t| !t.is_empty()), e.url, &reading).ok())
            .collect();
        let keys: Vec<_> = links
            .iter()
            .map(|l| reading.sites().sitelink_key(l))
            .collect();
        let stored = resolve(&ctx.client, &ctx.tenant.slug, &reading.rules, links)
            .await
            .map_err(ApiError::internal)?;
        reading.own = keys
            .into_iter()
            .zip(stored)
            .filter_map(|(k, l)| Some((k?, l)))
            .collect();
        Ok(reading)
    }

    /// A link that was read, as it is stored: one of the edit's to a page of the tenant's own
    /// by the page's address.
    fn stored(&self, link: Sitelink) -> Result<Sitelink, ApiError> {
        let own = self
            .sites()
            .sitelink_key(&link)
            .and_then(|k| self.own.get(&k));
        own.cloned().unwrap_or(Ok(link)).map_err(|e| no_page(&e))
    }

    /// The link a site and title, or a URL, name ([`read`]), as it is stored: one to a page
    /// of the tenant's own by the page's permanent address (06 §4.6).
    async fn link(
        &self,
        ctx: &Ctx,
        site: Option<&str>,
        title: Option<&str>,
        url: Option<&str>,
    ) -> Result<Sitelink, ApiError> {
        let link = read(site, title, url, self)?;
        let found = resolve(
            &ctx.client,
            &ctx.tenant.slug,
            &self.rules,
            vec![link.clone()],
        );
        let stored = found.await.map_err(ApiError::internal)?.pop();
        stored.unwrap_or(Ok(link)).map_err(|e| no_page(&e))
    }

    fn sites(&self) -> &SiteRegistry {
        &self.rules.sites
    }
}

/// How the tenant reads sitelinks, asking Postgres: what a write goes by.
pub(super) async fn rules(ctx: &Ctx) -> Result<Arc<LinkRules>, ApiError> {
    ctx.client
        .link_rules(&ctx.tenant.slug)
        .await
        .map_err(ApiError::internal)
}

/// [`rules`] for a read, from L0 where it has them.
pub(crate) async fn rules_read(ctx: &Ctx) -> Result<Arc<LinkRules>, ApiError> {
    ctx.reader()
        .link_rules(&ctx.tenant.slug)
        .await
        .map_err(ApiError::internal)
}

/// The URL schemes a sitelink of the tenant may have (`sitelinks.schemes`; 06 §4.1).
async fn schemes(ctx: &Ctx) -> Result<Vec<String>, ApiError> {
    let (settings, _) =
        triplespace_accounts::settings::load(ctx.db(), Some(&ctx.tenant.slug)).await?;
    Ok(schemes_of(&settings))
}

/// The schemes the settings of a tenant name.
fn schemes_of(settings: &triplespace_accounts::settings::Snapshot) -> Vec<String> {
    let set: Vec<String> = settings
        .value("sitelinks.schemes")
        .as_ref()
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();
    if set.is_empty() {
        DEFAULT_SCHEMES.iter().map(ToString::to_string).collect()
    } else {
        set
    }
}

/// What `siprop=triplespace` says of a tenant's sitelinks (18 §2.2): the schemes a link may
/// have, what its own list of hosts does, and how many site aliases it reads, its own
/// included.
// 0026 §7 (A24)
pub(super) fn report(settings: &triplespace_accounts::settings::Snapshot) -> Value {
    let mode = settings
        .value("sitelinks.mode")
        .and_then(|v| v.as_str().map(HostMode::parse))
        .unwrap_or_default();
    let aliases = settings.value("sitelinks.aliases").unwrap_or_default();
    let shipped = SiteRegistry::default_registry();
    let (own, _) = shipped.with_own(&aliases);
    json!({
        "schemes": schemes_of(settings),
        "mode": match mode {
            HostMode::Allow => "allow",
            HostMode::Deny => "deny",
        },
        "alias_count": shipped.sites().len() + own.sites().len(),
    })
}

/// A title in the form the site's MediaWiki has it: spaces for underscores, one between
/// words, the first letter upper-cased unless the site's titles are case-sensitive.
fn site_title(sites: &SiteRegistry, site: &Site, title: &str) -> String {
    let mut main = scatter_titles::Namespaces::embedded()
        .get(0)
        .expect("the registry has a main namespace")
        .clone();
    if sites.case_sensitive(&site.id) {
        main.case = Some("case-sensitive".into());
    }
    scatter_titles::first_letter(&main, title)
}

fn refused(url: &str, e: &UrlError, schemes: &[String]) -> ApiError {
    match e {
        UrlError::Scheme(s) => ApiError::says(
            "ts-sitelink-scheme",
            "ts-apierror-sitelink-scheme",
            &[&s, &schemes.join(", ")],
        ),
        e => ApiError::says("param-illegal", "ts-apierror-sitelink-url", &[&url, &e]),
    }
}

/// The refusal of a link to the tenant's own host that is to no page an item can link to.
// 0038 §6 (A20)
fn no_page(why: &str) -> ApiError {
    ApiError::says(
        "ts-sitelink-no-page",
        "ts-apierror-sitelink-no-page",
        &[&why],
    )
}

fn unknown_site(site: &str) -> ApiError {
    ApiError::says(
        "not-recognized-site",
        "wikibase-api-not-recognized-siteid",
        &[&site],
    )
}

/// The link a site and title, or a URL, name, in the form it is stored in, without badges.
/// A URL beside a site and title is what an echoed link carries: it is followed where it
/// says the same, and the title otherwise.
fn read(
    site: Option<&str>,
    title: Option<&str>,
    url: Option<&str>,
    reading: &Reading,
) -> Result<Sitelink, ApiError> {
    let (sites, schemes) = (reading.sites(), &reading.schemes);
    let allowed: Vec<&str> = schemes.iter().map(String::as_str).collect();
    let at = |u: &str| {
        sites
            .sitelink_at(u, &allowed)
            .map(|l| sites.stored(l))
            .map_err(|e| refused(u, &e, schemes))
    };
    let host = site
        .map(|s| sites.site_host(s).ok_or_else(|| unknown_site(s)))
        .transpose()?;
    let link = match (site.zip(host), title, url) {
        (Some((site, host)), Some(title), url) => {
            let written = match sites.by_host(&host) {
                // A host named as such takes a path, where what is given is one.
                Some(alias) if site == alias.id || !title.starts_with('/') => {
                    let title = site_title(sites, alias, title);
                    if title.is_empty() || title.contains(NOT_IN_A_TITLE) {
                        return Err(ApiError::says(
                            "no-external-page",
                            "wikibase-api-no-external-page",
                            &[&alias.id, &title],
                        ));
                    }
                    sites.stored(Sitelink {
                        site: alias.id.clone(),
                        title,
                        badges: Vec::new(),
                        url: None,
                    })
                }
                // The tenant's own articles are where its server has them.
                None if let Some(own) = own_host(&reading.rules, &host)
                    && !title.starts_with('/') =>
                {
                    at(&own.url(title))?
                }
                _ => at(&format!(
                    "https://{host}/{}",
                    title.strip_prefix('/').unwrap_or(title)
                ))?,
            };
            match url.map(&at) {
                Some(Ok(l)) if l.site == written.site && l.title == written.title => l,
                _ => written,
            }
        }
        (site, None, Some(url)) => {
            let link = at(url)?;
            if let Some((site, host)) = site
                && sites.site_host(&link.site) != Some(host)
            {
                return Err(ApiError::says(
                    "inconsistent-site",
                    "wikibase-api-inconsistent-site",
                    &[&url, &site],
                ));
            }
            link
        }
        (None, _, Some(url)) => at(url)?,
        (Some(_), None, None) => return Err(ApiError::missing_param("title")),
        (None, _, None) => {
            return Err(ApiError::says(
                "not-recognized-site",
                "ts-apierror-sitelink-incomplete",
                &[],
            ));
        }
    };
    if sites
        .sitelink_key(&link)
        .is_none_or(|k| k.as_str().len() > MAX_KEY)
    {
        return Err(ApiError::says(
            "param-illegal",
            "ts-apierror-sitelink-too-long",
            &[&MAX_KEY],
        ));
    }
    Ok(link)
}

/// Where the tenant's own pages are, if `host` is its own.
fn own_host<'a>(rules: &'a LinkRules, host: &str) -> Option<&'a Own> {
    rules.own.as_ref().filter(|o| o.hosts(host))
}

/// A link as it is served: with its `url`, whether or not it is stored with one (06 §4.3).
#[must_use]
pub fn served(link: &Sitelink) -> Sitelink {
    let mut link = link.clone();
    if link.url.is_none() {
        link.url = SiteRegistry::default_registry().sitelink_url(&link);
    }
    link
}

/// A stored link as it is served on a wiki with the site aliases `sites`.
#[must_use]
pub fn shown(link: &Sitelink, sites: &SiteRegistry) -> Sitelink {
    sites.aliased(link).unwrap_or_else(|| served(link))
}

/// [`shown`], for a link as it is stored, which one of the tenant's own pages is by its
/// address (06 §4.6): under the title the page has now, or the address where the page is
/// deleted or not everyone may read it.
async fn told(ctx: &Ctx, rules: &LinkRules, link: &Sitelink) -> Result<Sitelink, ApiError> {
    let now = place_one(&ctx.client, &ctx.tenant.slug, rules, link)
        .await
        .map_err(ApiError::internal)?;
    Ok(shown(now.as_ref().unwrap_or(link), &rules.sites))
}

/// An entry of the `sitelinks` of `wbeditentity`'s `data`, and the page it names.
struct Entry<'a> {
    given: &'a Value,
    site: Option<&'a str>,
    title: Option<&'a str>,
    url: Option<&'a str>,
}

fn entries(data: &Value) -> Vec<Entry<'_>> {
    let of: Vec<(Option<&str>, &Value)> = match data {
        Value::Array(a) => a.iter().map(|v| (None, v)).collect(),
        Value::Object(o) => o.iter().map(|(k, v)| (Some(k.as_str()), v)).collect(),
        _ => Vec::new(),
    };
    of.into_iter()
        .map(|(key, entry)| {
            let text = |k: &str| entry.get(k).and_then(Value::as_str);
            let url = text("url");
            Entry {
                given: entry,
                site: text("site").or(if url.is_some() { None } else { key }),
                title: text("title"),
                url,
            }
        })
        .collect()
}

/// Merges the `sitelinks` of `wbeditentity`'s `data` into the entity's links: one link per
/// host, each entry replacing, changing or removing the one it has. An entry without
/// `badges` keeps those of the link it changes, and one without a title its title.
pub(super) fn merge(
    links: &mut Map<String, Value>,
    data: &Value,
    reading: &Reading,
) -> Result<(), ApiError> {
    let sites = reading.sites();
    let mut named: BTreeSet<String> = BTreeSet::new();
    for Entry {
        given: entry,
        site,
        title,
        url,
    } in entries(data)
    {
        let remove = entry.get("remove").is_some() || title == Some("");
        // A mirror's site ID that nothing here knows stands as it is, and can be let go.
        if let Some(site) = site
            && sites.site_host(site).is_none()
            && let Some(old) = links.get(site)
        {
            if remove {
                links.remove(site);
                continue;
            }
            if old.get("title").and_then(Value::as_str) == title {
                continue;
            }
        }
        let read_site = if remove && url.is_none() {
            let site = site.ok_or_else(|| unknown_site(""))?;
            sites.site_host(site).ok_or_else(|| unknown_site(site))?
        } else if title.is_none() && url.is_none() {
            let site = site.ok_or_else(|| unknown_site(""))?;
            sites.site_host(site).ok_or_else(|| unknown_site(site))?
        } else {
            let link = read(site, title.filter(|t| !t.is_empty()), url, reading)?;
            sites
                .site_host(&link.site)
                .ok_or_else(|| unknown_site(&link.site))?
        };
        let on_host = |v: &Value| {
            serde_json::from_value::<Sitelink>(v.clone())
                .ok()
                .filter(|l| host_of(sites, l).as_ref() == Some(&read_site))
        };
        let old: Option<Sitelink> = links.values().find_map(on_host);
        if remove {
            links.retain(|_, v| on_host(v).is_none());
            continue;
        }
        if !named.insert(read_site.clone()) {
            return Err(ApiError::says(
                "sitelink-conflict",
                "ts-apierror-sitelink-twice",
                &[&read_site],
            ));
        }
        let mut link = match (&old, title, url) {
            (Some(old), None, None) => old.clone(),
            (Some(old), Some(t), u)
                if t == old.title && (u.is_none() || served(old).url.as_deref() == u) =>
            {
                old.clone()
            }
            // What was sent back as it was read, under the wiki's own alias.
            (Some(old), Some(t), u) if sent_back(sites, old, (site, t, u)) => old.clone(),
            (None, None, None) => return Err(no_such_sitelink(&read_site)),
            (old, _, _) => {
                // The page the item is linked to already, by another name for its site: the
                // link stands as it is stored, and stays the mirror's where it is one. One to
                // a page of the wiki's own is asked about by its URL first, since a mirror's
                // link stays one (06 §4.6).
                let is = |link: &Sitelink| {
                    old.as_ref()
                        .filter(|old| sites.sitelink_key(old) == sites.sitelink_key(link))
                        .cloned()
                };
                let link = read(site, title, url, reading)?;
                if let Some(old) = is(&link) {
                    old
                } else {
                    let link = reading.stored(link)?;
                    is(&link).unwrap_or(link)
                }
            }
        };
        link.badges = match entry.get("badges").and_then(Value::as_array) {
            Some(b) => b
                .iter()
                .filter_map(Value::as_str)
                .map(super::entities::parse_id)
                .collect::<Result<_, _>>()?,
            None => old.map(|o| o.badges).unwrap_or_default(),
        };
        links.retain(|_, v| on_host(v).is_none());
        links.insert(
            link.site.clone(),
            serde_json::to_value(&link).map_err(ApiError::internal)?,
        );
    }
    Ok(())
}

/// Whether an entry with a site, a title and maybe a URL is the link `old` as the entity's
/// JSON gives it. A title is read into its site's form, in which a mirror may not have
/// stored it: `/wiki/foo` is shown as `foo`, which is read as the page `Foo`.
// 0026 §7 (A26)
fn sent_back(
    sites: &SiteRegistry,
    old: &Sitelink,
    (site, title, url): (Option<&str>, &str, Option<&str>),
) -> bool {
    let shown = shown(old, sites);
    site == Some(shown.site.as_str())
        && title == shown.title
        && url.is_none_or(|u| shown.url.as_deref() == Some(u))
}

fn no_such_sitelink(site: &str) -> ApiError {
    ApiError::says(
        "no-such-sitelink",
        "wikibase-api-no-such-sitelink",
        &[&site],
    )
}

/// What each graph but the item's own local one says of the page `link` is to, as a link of
/// the subject to that site: whose badges are not this wiki's to take away.
fn from_others<'a>(
    subject: &'a Subject,
    link: &'a Sitelink,
) -> impl Iterator<Item = (&'a Contribution, &'a Sitelink)> {
    let before = subject.before.iter();
    before
        .flat_map(|b| &b.contributions)
        .filter(|c| c.graph != "local" || c.entity.id != subject.id)
        .filter_map(|c| Some((c, c.entity.sitelinks.get(&link.site)?)))
        .filter(|(_, l)| same_page(l, link))
}

/// The badges the item's own local link has, where it is to the page `link` is to.
fn local_badges<'a>(subject: &'a Subject, link: &Sitelink) -> &'a [EntityId] {
    let local = subject.before.as_ref().and_then(|b| b.local());
    local
        .and_then(|e| e.sitelinks.get(&link.site))
        .filter(|l| same_page(l, link))
        .map_or(&[], |l| &l.badges)
}

/// The badges of `link`, as an edit wants it, that the local graph is to hold: those it holds
/// already, `held`, and those no other graph gives the page. The others are shown with them
/// (06 §4.5), and go when their graph lets them go, which a copy here would prevent.
// 0026 §4 (A23)
fn own_badges(subject: &Subject, link: &Sitelink, held: &BTreeSet<&EntityId>) -> Vec<EntityId> {
    let given: BTreeSet<&EntityId> = from_others(subject, link)
        .flat_map(|(_, l)| &l.badges)
        .collect();
    let own = link.badges.iter();
    own.filter(|b| held.contains(b) || !given.contains(b))
        .cloned()
        .collect()
}

/// The refusal of badges that leave out one another graph gives the page: it would be shown
/// all the same, and success would be a false answer (0026 A13, A23).
async fn refuse_foreign_badges(
    ctx: &Ctx,
    subject: &Subject,
    host: &str,
    link: &Sitelink,
) -> Result<(), ApiError> {
    let mut missing: Vec<(&Contribution, &EntityId)> = from_others(subject, link)
        .flat_map(|(c, l)| l.badges.iter().map(move |b| (c, b)))
        .filter(|(_, b)| !link.badges.contains(b))
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    // An item that is the same thing as a badge asked for is that badge (06 §4.1).
    let ids: Vec<String> = missing
        .iter()
        .map(|(_, b)| *b)
        .chain(&link.badges)
        .map(ToString::to_string)
        .collect();
    let canon = ctx
        .client
        .canonical_map(&ctx.tenant.slug, &ids)
        .await
        .map_err(ApiError::internal)?;
    let of = |b: &EntityId| canon.get(b.as_str()).map_or(b.to_string(), Clone::clone);
    let asked: BTreeSet<String> = link.badges.iter().map(of).collect();
    missing.retain(|(_, b)| !asked.contains(&of(b)));
    let Some((from, badge)) = missing.first() else {
        return Ok(());
    };
    let badges: BTreeSet<&str> = missing.iter().map(|(_, b)| b.as_str()).collect();
    Err(ApiError::says("ts-foreign-sitelink", "ts-apierror-foreign-badge", &[&badge, &host, &from.graph, &from.entity.id])
    .with(
        "foreign",
        json!({"graph": from.graph, "entity": from.entity.id.as_str(), "host": host, "badges": badges}),
    ))
}

/// The check every write of an entity's links passes (06 §4.2, §4.4): `after`'s new and moved
/// links are to hosts the farm's and the tenant's lists permit, else `ts-sitelink-denied`,
/// naming the list; and to pages no other item has, in the tenant's resolved view, a mirror's items
/// included; else `sitelink-conflict`, naming the item where the caller may read it. The
/// items the subject is the same thing as, by its cluster or by a `same-as` among `extra`,
/// share its pages. A link the edit leaves as it stands is stored as it stands, and is not
/// asked about: what a sync brought may already clash with it (06 §4.5).
///
/// A link is left with the badges that are the tenant's to store, and an edit that changes
/// none of those leaves the link as it stands ([`own_badges`]).
///
/// Two edits that give one page to two items at the same moment can both pass, as in
/// Wikibase; the lookup then gives the page to one of them ([`holders`]).
pub(super) async fn settle(
    ctx: &Ctx,
    subject: &Subject,
    after: &mut Entity,
    extra: &[Operation],
) -> Result<(), ApiError> {
    let mut moved: BTreeMap<ValueKey, Sitelink> = BTreeMap::new();
    let mut added: Vec<Sitelink> = Vec::new();
    let was = subject
        .before
        .as_ref()
        .map(|c| &c.resolved.entity.sitelinks);
    // Both states are as they are stored, which the embedded aliases say all of.
    let known = SiteRegistry::default_registry();
    for (site, link) in &mut after.sitelinks {
        if was.and_then(|w| w.get(site)) == Some(link) {
            continue;
        }
        let key = known.sitelink_key(link);
        let held: BTreeSet<&EntityId> = local_badges(subject, link).iter().collect();
        let own = own_badges(subject, link, &held);
        if let Some(old) = was.and_then(|w| w.get(site))
            && known.sitelink_key(old) == key
            && (key.is_some() || old.title == link.title)
        {
            if old.title == link.title && own.iter().collect::<BTreeSet<_>>() == held {
                *link = old.clone();
            } else {
                link.badges = own;
            }
            continue;
        }
        link.badges = own;
        added.push(link.clone());
        if let Some(key) = key {
            moved.insert(key, link.clone());
        }
    }
    if added.is_empty() {
        return Ok(());
    }
    let rules = rules(ctx).await?;
    for link in &added {
        if let Some(host) = host_of(&rules.sites, link)
            && let Some(by) = rules.lists.refuses(&host)
        {
            let link = told(ctx, &rules, link).await?;
            return Err(denied(&link, &host, by, rules.lists.mode()));
        }
    }
    if moved.is_empty() {
        return Ok(());
    }
    let mut same: BTreeSet<String> = BTreeSet::from([subject.id.to_string()]);
    let mut clusters = Vec::new();
    clusters.extend(subject.before.as_ref().and_then(|c| c.cluster.clone()));
    for id in extra.iter().filter_map(Operation::link_ids).flatten() {
        same.insert(id.to_string());
        clusters.extend(
            ctx.client
                .membership(&ctx.tenant.slug, id.as_str())
                .await
                .map_err(ApiError::internal)?,
        );
    }
    same.extend(clusters.into_iter().flat_map(|m| m.members));
    let keys: Vec<ValueKey> = moved.keys().cloned().collect();
    for (key, held) in found(ctx, &keys).await? {
        let Some(other) = held.iter().find(|h| !same.contains(&h.entity_id)) else {
            continue;
        };
        let Some(link) = moved.get(&key) else {
            continue;
        };
        let link = told(ctx, &rules, link).await?;
        return Err(conflict(&link, other.shown.as_deref()));
    }
    Ok(())
}

/// The refusal of a link to a host that a list does not permit (06 §4.4), naming the list.
// 0026 §3 (A18)
fn denied(link: &Sitelink, host: &str, by: RefusedBy, mode: HostMode) -> ApiError {
    let key = match (by, mode) {
        (RefusedBy::Farm, _) => "ts-apierror-sitelink-denied-farm",
        (RefusedBy::Wiki, HostMode::Allow) => "ts-apierror-sitelink-denied-wiki",
        (RefusedBy::Wiki, HostMode::Deny) => "ts-apierror-sitelink-denied-unlisted",
    };
    ApiError::says("ts-sitelink-denied", key, &[&host]).with(
        "denied",
        json!({"host": host, "site": link.site, "title": link.title, "list": by.setting()}),
    )
}

/// The refusal of a link, as it is served, to a page that another item has. An item the
/// caller may not read is not named (09 §5.3); the page is taken all the same.
fn conflict(link: &Sitelink, shown: Option<&str>) -> ApiError {
    let url = &link.url;
    let page = format!("{}:{}", link.site, link.title);
    match shown {
        Some(id) => ApiError::says(
            "sitelink-conflict",
            "wikibase-validator-sitelink-conflict",
            &[&page, &id],
        )
        .with(
            "conflict",
            json!({"entity": id, "site": link.site, "title": link.title, "url": url}),
        ),
        None => ApiError::says(
            "sitelink-conflict",
            "ts-apierror-sitelink-conflict",
            &[&page],
        )
        .with(
            "conflict",
            json!({"site": link.site, "title": link.title, "url": url}),
        ),
    }
}

/// [`conflict`], for a link that a write below this crate found taken, a rollback's.
pub(super) async fn refusal(ctx: &Ctx, taken: &Taken) -> Result<ApiError, ApiError> {
    let rules = rules(ctx).await?;
    let by = match rules.sites.sitelink_key(&taken.link) {
        Some(key) => found(ctx, &[key])
            .await?
            .into_values()
            .flatten()
            .find(|h| h.entity_id == taken.by)
            .and_then(|h| h.shown),
        None => None,
    };
    Ok(conflict(
        &told(ctx, &rules, &taken.link).await?,
        by.as_deref(),
    ))
}

/// [`holders`], for this request's caller.
async fn found(ctx: &Ctx, keys: &[ValueKey]) -> Result<BTreeMap<ValueKey, Vec<Holder>>, ApiError> {
    let hidden = crate::pages::hidden(ctx).await?;
    holders(
        &ctx.client,
        ctx.app.order(),
        &ctx.tenant.slug,
        &hidden,
        keys,
    )
    .await
    .map_err(ApiError::internal)
}

/// The sites `sitefilter` keeps the sitelinks of, by host: an alias's ID and its host name
/// the same one. Empty for every site.
pub(crate) struct SiteFilter {
    hosts: BTreeSet<String>,
    rules: Arc<LinkRules>,
}

impl SiteFilter {
    /// The filter the request's `sitefilter` gives.
    pub(crate) async fn of(ctx: &Ctx) -> Result<Self, ApiError> {
        let named = ctx.params.list("sitefilter");
        let rules = if named.is_empty() {
            Arc::default()
        } else {
            rules_read(ctx).await?
        };
        let hosts = named
            .iter()
            .map(|s| (rules.sites.site_host(s)).ok_or_else(|| ApiError::bad_value("sitefilter", s)))
            .collect::<Result<_, _>>()?;
        Ok(Self { hosts, rules })
    }

    /// Takes the other sites' links out of an entity's JSON.
    pub(crate) fn apply(&self, entity: &mut Value) {
        if self.hosts.is_empty() {
            return;
        }
        if let Some(Value::Object(links)) = entity.get_mut("sitelinks") {
            let host = |site: &str| self.rules.sites.site_host(site);
            links.retain(|site, _| host(site).is_some_and(|h| self.hosts.contains(&h)));
        }
    }
}

/// A page asked for by site and title.
#[derive(Debug, Clone)]
pub(crate) struct Asked {
    /// The site as given.
    pub(crate) site: String,
    /// The title as given, or as normalized.
    pub(crate) title: String,
    /// How the tenant asked reads sitelinks.
    rules: Arc<LinkRules>,
}

impl Asked {
    /// The page, its site named by `parameter`.
    pub(crate) fn new(
        rules: &Arc<LinkRules>,
        parameter: &str,
        site: &str,
        title: &str,
    ) -> Result<Self, ApiError> {
        if rules.sites.site_host(site).is_none() {
            return Err(ApiError::bad_value(parameter, site));
        }
        Ok(Self {
            site: site.to_string(),
            title: title.trim().to_string(),
            rules: rules.clone(),
        })
    }

    /// The title in the form the site has it, where the site is an alias. Nothing is asked
    /// of the site itself, so a redirect there is not followed.
    pub(crate) fn normalized(mut self) -> Self {
        if let Some(alias) = self.rules.sites.by_id(&self.site) {
            self.title = site_title(&self.rules.sites, alias, &self.title);
        }
        self
    }

    /// The keys the page may be held under. A page of a host is asked for without its
    /// scheme, so either is meant.
    fn keys(&self) -> Vec<ValueKey> {
        let sites = &self.rules.sites;
        let Some(host) = sites.site_host(&self.site) else {
            return Vec::new();
        };
        if let Some(alias) = sites.by_host(&host)
            && (self.site == alias.id || !self.title.starts_with('/'))
        {
            return ValueKey::url(&alias.url_for_title(&self.title), DEFAULT_SCHEMES)
                .into_iter()
                .collect();
        }
        if let Some(own) = own_host(&self.rules, &host)
            && !self.title.starts_with('/')
        {
            let key = ValueKey::url(&own.url(&self.title), DEFAULT_SCHEMES);
            return key.into_iter().collect();
        }
        let path = self.title.strip_prefix('/').unwrap_or(&self.title);
        DEFAULT_SCHEMES
            .iter()
            .filter_map(|s| ValueKey::url(&format!("{s}://{host}/{path}"), DEFAULT_SCHEMES).ok())
            .collect()
    }
}

/// The item that has each page, as the caller is shown it: `None` where none has it or the
/// caller may read none that does, and for a page on a host no item here may link to (06
/// §4.4).
pub(crate) async fn items_of(
    ctx: &Ctx,
    asked: &[Asked],
) -> Result<Vec<Option<EntityId>>, ApiError> {
    let keys: Vec<Vec<ValueKey>> = asked.iter().map(Asked::keys).collect();
    let mut all: Vec<ValueKey> = keys.iter().flatten().cloned().collect();
    all.sort();
    all.dedup();
    let rules = rules_read(ctx).await?;
    all.retain(|k| rules.lists.refuses(&host_of_key(k)).is_none());
    let found = found(ctx, &all).await?;
    Ok(keys
        .iter()
        .map(|keys| {
            keys.iter()
                .filter_map(|k| found.get(k))
                .flatten()
                .find_map(|h| h.shown.as_deref())
                .and_then(|id| EntityId::parse(id).ok())
        })
        .collect())
}

/// The item a write names by `site` and `title`.
pub(super) async fn subject_of(ctx: &Ctx, site: &str, title: &str) -> Result<EntityId, ApiError> {
    let asked = Asked::new(&rules(ctx).await?, "site", site, title)?.normalized();
    items_of(ctx, std::slice::from_ref(&asked))
        .await?
        .pop()
        .flatten()
        .ok_or_else(|| {
            ApiError::says(
                "no-such-entity-link",
                "wikibase-api-no-such-entity-link",
                &[&site, &title],
            )
        })
}

/// The link of an entity to a host, whatever it is keyed by; the one a write gives it,
/// where a mirror's stands beside that under its upstream's own name for the site.
#[must_use]
pub fn on_host<'a>(
    sites: &SiteRegistry,
    links: &'a BTreeMap<String, Sitelink>,
    host: &str,
) -> Option<&'a Sitelink> {
    links
        .values()
        .filter(|l| host_of(sites, l).as_deref() == Some(host))
        .min_by_key(|l| sites.site_host(&l.site).is_none())
}

/// Gives `entity` a link in place of the one it has to that host.
fn put(sites: &SiteRegistry, entity: &mut Entity, host: &str, link: Sitelink) {
    entity
        .sitelinks
        .retain(|_, l| host_of(sites, l).as_deref() != Some(host));
    entity.sitelinks.insert(link.site.clone(), link);
}

/// `{"entity": {id, type, lastrevid, sitelinks}, "success": 1}`: the partial entity
/// Wikibase answers a sitelink write with.
fn link_response(id: &EntityId, lastrevid: Option<u64>, links: &Map<String, Value>) -> ApiResponse {
    let mut entity = json!({"id": id.as_str(), "type": "item", "sitelinks": links});
    if let Some(r) = lastrevid {
        entity["lastrevid"] = json!(r);
    }
    ApiResponse::ok(json!({"entity": entity, "success": 1}))
}

fn not_item(id: &str) -> ApiError {
    ApiError::says("not-item", "wikibase-api-not-item", &[&id])
}

/// The refusal to remove a link the local graph does not have: nothing here can take a
/// mirror's link out of the resolved view (0026 A13).
fn foreign_link(sites: &SiteRegistry, subject: &Subject, host: &str) -> Option<ApiError> {
    let before = subject.before.as_ref()?;
    if before
        .local()
        .is_some_and(|l| on_host(sites, &l.sitelinks, host).is_some())
    {
        return None;
    }
    let from = before
        .contributions
        .iter()
        .find(|c| on_host(sites, &c.entity.sitelinks, host).is_some())?;
    Some(
        ApiError::says(
            "ts-foreign-sitelink",
            "ts-apierror-foreign-sitelink",
            &[&host, &from.graph, &from.entity.id],
        )
        .with(
            "foreign",
            json!({"graph": from.graph, "entity": from.entity.id.as_str(), "host": host}),
        ),
    )
}

/// `wbsetsitelink`: sets, changes or removes one sitelink of an item (0026 §7). The page is
/// `linksite` with `linktitle`, a title or a path, or Triplespace's `linkurl` alone;
/// `badges` replaces the badges, and without it the link keeps the ones it has. An empty
/// `linktitle`, or neither a page nor `badges`, removes the link.
pub(super) async fn wbsetsitelink(ctx: &Ctx, meta: &EditMeta) -> Result<ApiResponse, ApiError> {
    let reading = Reading::of(ctx).await?;
    let sites = reading.sites();
    let title = ctx.params.get("linktitle");
    let url = ctx.params.get("linkurl").filter(|u| !u.trim().is_empty());
    let site = match url {
        Some(_) => ctx.params.get("linksite"),
        None => Some(ctx.params.required("linksite")?),
    };
    if let Some(site) = site
        && sites.site_host(site).is_none()
    {
        return Err(ApiError::bad_value("linksite", site));
    }
    let badges: Option<Vec<EntityId>> = match ctx.params.get("badges") {
        Some(_) => Some(
            ctx.params
                .list("badges")
                .iter()
                .map(|b| super::entities::parse_id(b))
                .collect::<Result<_, _>>()?,
        ),
        None => None,
    };
    check_badges(ctx, badges.as_deref().unwrap_or_default()).await?;
    // What the page is, or `None` to remove the link or change its badges alone.
    let page = match (title, url) {
        (None | Some(""), None) => None,
        (title, url) => {
            let title = title.filter(|t| !t.is_empty());
            Some(reading.link(ctx, site, title, url).await?)
        }
    };
    let host = page
        .as_ref()
        .map(|l| l.site.as_str())
        .or(site)
        .and_then(|s| sites.site_host(s))
        .ok_or_else(|| ApiError::missing_param("linksite"))?;
    if ctx.params.get("new").is_some_and(|n| n != "item") {
        return Err(not_item(ctx.params.get("new").unwrap_or_default()));
    }
    let (subject, _) = subject_from_id_or_new(ctx).await?;
    let change = match page {
        None if title.is_some() || badges.is_none() => Change::Remove,
        page => Change::Set {
            page,
            badges: badges.map_or(Badges::Kept, Badges::Are),
        },
    };
    let named = site.unwrap_or(&host);
    let written = write_one(ctx, meta, &reading.rules, &subject, (&host, named), change).await?;
    let mut links = Map::new();
    if let Some(link) = &written.link {
        links.insert(link.site.clone(), json!(link));
    } else if let Some(old) = &written.was {
        links.insert(
            old.site.clone(),
            json!({"site": old.site, "title": old.title, "removed": ""}),
        );
    }
    Ok(link_response(&subject.id, written.lastrevid, &links))
}

/// The badges a write gives a link.
enum Badges {
    /// Those it has already.
    Kept,
    /// None of the wiki's own.
    Cleared,
    /// These, and no other.
    Are(Vec<EntityId>),
}

/// What a write makes of an item's one link to a host.
enum Change {
    /// The link is to `page`, or to the page it is to already, with `badges`.
    Set {
        page: Option<Sitelink>,
        badges: Badges,
    },
    /// The item has no link to the host.
    Remove,
}

/// What a write of an item's one link to a host left.
#[derive(Debug, Clone)]
pub struct Written {
    /// The item.
    pub id: EntityId,
    /// Its latest local revision.
    pub lastrevid: Option<u64>,
    /// The link that stands now, as it is served: after a removal, a mirror's that the
    /// local one had hidden. One that was set and that no reader is shown, its page being
    /// deleted or its host refused, is here as it is stored.
    pub link: Option<Sitelink>,
    /// The link that stood before, as it was served.
    pub was: Option<Sitelink>,
}

/// Makes `change` to the link of `subject` to `host`, which the caller called `named`.
async fn write_one(
    ctx: &Ctx,
    meta: &EditMeta,
    rules: &LinkRules,
    subject: &Subject,
    (host, named): (&str, &str),
    change: Change,
) -> Result<Written, ApiError> {
    let sites = &rules.sites;
    if subject.base.entity_type != EntityType::Item {
        return Err(not_item(subject.id.as_str()));
    }
    let old = on_host(sites, &subject.base.sitelinks, host).cloned();
    let mut after = subject.base.clone();
    match change {
        Change::Remove => {
            if old.is_some()
                && let Some(e) = foreign_link(sites, subject, host)
            {
                return Err(e);
            }
            after
                .sitelinks
                .retain(|_, l| host_of(sites, l).as_deref() != Some(host));
        }
        Change::Set { page, badges } => {
            let mut link = match (page, &old) {
                (Some(page), _) => page,
                (None, Some(old)) => old.clone(),
                (None, None) => return Err(no_such_sitelink(named)),
            };
            match badges {
                Badges::Are(said) => {
                    link.badges = said;
                    refuse_foreign_badges(ctx, subject, host, &link).await?;
                }
                Badges::Kept => {
                    link.badges = old.as_ref().map(|o| o.badges.clone()).unwrap_or_default();
                }
                Badges::Cleared => link.badges = Vec::new(),
            }
            put(sites, &mut after, host, link);
        }
    }
    let was = match &old {
        Some(old) => Some(told(ctx, rules, old).await?),
        None => None,
    };
    let (lastrevid, now) = save_with(ctx, subject, &after, meta, Vec::new()).await?;
    let stands = now
        .as_ref()
        .and_then(|c| on_host(sites, &c.resolved.entity.sitelinks, host));
    // One the local graph holds and no reader is shown, its page being deleted or its host
    // refused, was not removed (0026 A27).
    let kept = now
        .as_ref()
        .and_then(Current::local)
        .and_then(|l| on_host(sites, &l.sitelinks, host));
    let link = match (stands, kept) {
        (Some(link), _) => Some(served(link)),
        (None, Some(link)) => Some(told(ctx, rules, link).await?),
        (None, None) => None,
    };
    Ok(Written {
        id: subject.id.clone(),
        lastrevid,
        link,
        was,
    })
}

/// The host `site` names on the request's tenant, by an alias's ID or as itself.
///
/// # Errors
///
/// `not-recognized-site`; the database's.
pub async fn host_named(ctx: &Ctx, site: &str) -> Result<String, ApiError> {
    rules_read(ctx)
        .await?
        .sites
        .site_host(site)
        .ok_or_else(|| unknown_site(site))
}

/// Gives the item `id` the link to `site`, an alias's ID or a host, that `title` or `url`
/// names, in place of any it has: what `PUT /entity/{id}/sitelinks/{host}` does
/// (18 §3.2). The link has the `badges` given, beside those another graph gives the page,
/// and no other; badges given must name those (A23). The other parameters of a write
/// (`summary`, `baserevid`, `tags`, `bot`, `batch`) are the request's.
///
/// # Errors
///
/// As `wbsetsitelink`; `param-illegal` for neither a title nor a URL, and
/// `inconsistent-site` for a URL on another host.
pub async fn put_link(
    ctx: &Ctx,
    id: &str,
    site: &str,
    (title, url): (Option<&str>, Option<&str>),
    badges: Option<&[String]>,
) -> Result<Written, ApiError> {
    let meta = super::write::allowed(ctx).await?;
    let reading = Reading::of(ctx).await?;
    let sites = reading.sites();
    let host = sites.site_host(site).ok_or_else(|| unknown_site(site))?;
    let said: Option<Vec<EntityId>> = badges
        .map(|b| b.iter().map(|b| super::entities::parse_id(b)).collect())
        .transpose()?;
    check_badges(ctx, said.as_deref().unwrap_or_default()).await?;
    let page = reading.link(ctx, Some(site), title, url).await?;
    let subject = existing(ctx, super::entities::parse_id(id)?).await?;
    let change = Change::Set {
        page: Some(page),
        badges: said.map_or(Badges::Cleared, Badges::Are),
    };
    Box::pin(write_one(
        ctx,
        &meta,
        &reading.rules,
        &subject,
        (&host, site),
        change,
    ))
    .await
}

/// Takes the link to `site` from the item `id`: what `DELETE /entity/{id}/sitelinks/{host}`
/// does (18 §3.2).
///
/// # Errors
///
/// As `wbsetsitelink`, and `no-such-sitelink` where the item has none.
pub async fn remove_link(ctx: &Ctx, id: &str, site: &str) -> Result<Written, ApiError> {
    let meta = super::write::allowed(ctx).await?;
    let rules = rules(ctx).await?;
    let sites = &rules.sites;
    let host = sites.site_host(site).ok_or_else(|| unknown_site(site))?;
    let subject = existing(ctx, super::entities::parse_id(id)?).await?;
    if subject.base.entity_type == EntityType::Item
        && on_host(sites, &subject.base.sitelinks, &host).is_none()
    {
        return Err(no_such_sitelink(site));
    }
    Box::pin(write_one(
        ctx,
        &meta,
        &rules,
        &subject,
        (&host, site),
        Change::Remove,
    ))
    .await
}

/// The item that has the page `url`, as the caller may see it, and the page's normalized
/// URL: what `GET /sitelinks/resolve` answers (18 §3.2). Of the items that hold it, the
/// first that the caller may read, as `items_of` has it. Where none of those has the page
/// under the scheme given, the one that has it under `http` or `https` does.
///
/// # Errors
///
/// `ts-sitelink-scheme` or `param-illegal` for what no sitelink can be; the database's.
pub async fn item_at(ctx: &Ctx, url: &str) -> Result<(String, Option<String>), ApiError> {
    let reading = Reading::of(ctx).await?;
    let schemes: Vec<&str> = reading.schemes.iter().map(String::as_str).collect();
    let key = ValueKey::url(url, &schemes).map_err(|e| refused(url, &e, &reading.schemes))?;
    let normal = triplespace_projections::resolvers::bare_key(&key).to_string();
    if reading.rules.lists.refuses(&host_of_key(&key)).is_some() {
        return Ok((normal, None));
    }
    let other = match normal.split_once("://") {
        Some(("https", rest)) => Some(format!("http://{rest}")),
        Some(("http", rest)) => Some(format!("https://{rest}")),
        _ => None,
    };
    let keys: Vec<ValueKey> = std::iter::once(key)
        .chain(other.and_then(|u| ValueKey::url(&u, DEFAULT_SCHEMES).ok()))
        .collect();
    let found = found(ctx, &keys).await?;
    let item = keys
        .iter()
        .filter_map(|k| found.get(k))
        .flatten()
        .find_map(|h| h.shown.clone());
    Ok((normal, item))
}

/// `wblinktitles`: puts two pages of two sites on one item (0012 A106). Where one of them
/// is on an item the other joins it, and where neither is a new item is made of both.
pub(super) async fn wblinktitles(ctx: &Ctx, meta: &EditMeta) -> Result<ApiResponse, ApiError> {
    let reading = Reading::of(ctx).await?;
    let sites = reading.sites();
    let page = async |site: &str, title: &str| -> Result<(Asked, Sitelink), ApiError> {
        let (s, t) = (ctx.params.required(site)?, ctx.params.required(title)?);
        let asked = Asked::new(&reading.rules, site, s, t)?.normalized();
        let link = reading.link(ctx, Some(s), Some(t), None).await?;
        Ok((asked, link))
    };
    let (from, from_link) = page("fromsite", "fromtitle").await?;
    let (to, to_link) = page("tosite", "totitle").await?;
    if from_link.site == to_link.site {
        return Err(ApiError::says(
            "param-illegal",
            "ts-apierror-link-within-site",
            &[],
        ));
    }
    let items = items_of(ctx, &[from, to]).await?;
    let (subject, added) = match (&items[0], &items[1]) {
        (None, None) => (
            new_subject(ctx, EntityType::Item, None).await?,
            vec![from_link, to_link],
        ),
        (Some(id), None) => (existing(ctx, id.clone()).await?, vec![to_link]),
        (None, Some(id)) => (existing(ctx, id.clone()).await?, vec![from_link]),
        (Some(a), Some(b)) if a == b => {
            return Err(ApiError::says(
                "common-item",
                "wikibase-api-common-item",
                &[&a],
            ));
        }
        (Some(a), Some(b)) => {
            return Err(ApiError::says(
                "no-common-item",
                "wikibase-api-no-common-item",
                &[&a, &b],
            ));
        }
    };
    let mut after = subject.base.clone();
    let mut links = Map::new();
    for link in added {
        let host = sites
            .site_host(&link.site)
            .ok_or_else(|| unknown_site(&link.site))?;
        if let Some(old) = on_host(sites, &after.sitelinks, &host) {
            let old = told(ctx, &reading.rules, old).await?;
            // The item has another page of that site: linking the two would unlink it.
            return Err(ApiError::says(
                "sitelink-conflict",
                "ts-apierror-sitelink-other-page",
                &[&subject.id, &format!("{}:{}", old.site, old.title)],
            )
            .with(
                "conflict",
                json!({"entity": subject.id.as_str(), "site": old.site, "title": old.title}),
            ));
        }
        let given = told(ctx, &reading.rules, &link).await?;
        links.insert(given.site.clone(), json!(given));
        put(sites, &mut after, &host, link);
    }
    let (lastrevid, _) = save_with(ctx, &subject, &after, meta, Vec::new()).await?;
    Ok(link_response(&subject.id, lastrevid, &links))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn as_shipped() -> Reading {
        Reading::default()
    }

    fn with_foo() -> Reading {
        let own = json!([{"id": "foowiki", "host": "foo.example"},
                         {"id": "barwiki_x", "host": "bar.example", "case": "case-sensitive"}]);
        Reading {
            rules: Arc::new(LinkRules::new(
                triplespace_projections::link_hosts::HostLists::default(),
                &own,
            )),
            ..Reading::default()
        }
    }

    fn code(e: ApiError) -> String {
        e.code
    }

    /// 0026 §2: one link however it is asked for, and what is no link is refused by name.
    #[test]
    fn a_site_and_title_or_a_url_name_one_link() {
        let of = |s: Option<&str>, t: Option<&str>, u: Option<&str>| read(s, t, u, &as_shipped());
        let adams = of(Some("enwiki"), Some("douglas_Adams"), None).unwrap();
        assert_eq!(
            (adams.site.as_str(), adams.title.as_str()),
            ("enwiki", "Douglas Adams")
        );
        for (s, t, u) in [
            (Some("en.wikipedia.org"), Some("/wiki/Douglas_Adams"), None),
            (Some("en.wikipedia.org"), Some("Douglas Adams"), None),
            (
                None,
                None,
                Some("https://en.wikipedia.org/wiki/Douglas_Adams"),
            ),
            (
                Some("enwiki"),
                None,
                Some("https://en.wikipedia.org/wiki/Douglas_Adams"),
            ),
        ] {
            assert_eq!(of(s, t, u).unwrap(), adams, "{s:?} {t:?} {u:?}");
        }
        // A Wiktionary's titles keep their first letter.
        let word = of(Some("enwiktionary"), Some("berlin"), None).unwrap();
        assert_eq!(word.title, "berlin");
        // An echoed link keeps the scheme its URL has.
        let plain = of(None, None, Some("http://museum.example/7")).unwrap();
        assert_eq!(
            of(Some(&plain.site), Some(&plain.title), plain.url.as_deref()).unwrap(),
            plain
        );
        for (s, t, u, c) in [
            (Some("nosuchwiki"), Some("X"), None, "not-recognized-site"),
            (None, Some("X"), None, "not-recognized-site"),
            (Some("enwiki"), Some("A#b"), None, "no-external-page"),
            (
                Some("dewiki"),
                None,
                Some("https://en.wikipedia.org/wiki/X"),
                "inconsistent-site",
            ),
            (
                None,
                None,
                Some("ftp://museum.example/7"),
                "ts-sitelink-scheme",
            ),
            (None, None, Some("museum"), "param-illegal"),
        ] {
            assert_eq!(code(of(s, t, u).unwrap_err()), c, "{s:?} {t:?} {u:?}");
        }
        let long = format!("https://museum.example/{}", "x".repeat(MAX_KEY));
        assert_eq!(
            code(of(None, None, Some(&long)).unwrap_err()),
            "param-illegal"
        );
    }

    /// 06 §4.3; 0026 §2 (A21): a tenant's own alias names a page as an embedded one does,
    /// and the link is stored by its host.
    #[test]
    fn a_tenants_own_alias_names_a_page() {
        let own = with_foo();
        let of = |s: &str, t: Option<&str>, u: Option<&str>| read(Some(s), t, u, &own);
        let page = of("foowiki", Some("a_b"), None).unwrap();
        assert_eq!(
            (page.site.as_str(), page.title.as_str(), &page.url),
            ("foo.example", "/wiki/A_b", &None)
        );
        for (s, t, u) in [
            ("foo.example", Some("A b"), None),
            ("foo.example", Some("/wiki/A_b"), None),
            ("foowiki", None, Some("https://foo.example/wiki/A_b")),
            ("foowiki", Some("A b"), Some("https://foo.example/wiki/A_b")),
        ] {
            assert_eq!(of(s, t, u).unwrap(), page, "{s} {t:?} {u:?}");
        }
        assert_eq!(
            of("barwiki_x", Some("a b"), None).unwrap().title,
            "/wiki/a_b"
        );
        assert_eq!(
            code(of("barwiki_x", None, Some("https://foo.example/wiki/A")).unwrap_err()),
            "inconsistent-site"
        );
        let served = shown(&page, own.sites());
        assert_eq!(
            (served.site.as_str(), served.title.as_str()),
            ("foowiki", "A b")
        );
        // What was served can be sent back, changed, and taken away.
        let mut links = json!({"foo.example": {"site": "foo.example", "title": "/wiki/A_b",
                                               "badges": ["Q7"]}});
        let links = links.as_object_mut().unwrap();
        let before = links.clone();
        let mut echo = json!({"foowiki": served});
        echo["foowiki"].as_object_mut().unwrap().remove("badges");
        merge(links, &echo, &own).unwrap();
        assert_eq!(*links, before);
        merge(links, &json!([{"site": "foowiki", "title": "C"}]), &own).unwrap();
        assert_eq!(links["foo.example"]["title"], "/wiki/C");
        merge(links, &json!([{"site": "foowiki", "remove": ""}]), &own).unwrap();
        assert!(links.is_empty());
    }

    /// 18 §2.3: `wbeditentity`'s entries replace, change and remove links by host.
    #[test]
    fn an_edit_merges_links_by_host() {
        let mut links = json!({
            "enwiki": {"site": "enwiki", "title": "A", "badges": ["Q7"]},
            "nosuchwiki": {"site": "nosuchwiki", "title": "Kept", "badges": []},
        });
        let links = links.as_object_mut().unwrap();
        merge(
            links,
            &json!([{"site": "enwiki", "title": "B"}, {"url": "https://museum.example/7"},
                    {"site": "nosuchwiki", "title": "Kept"}]),
            &as_shipped(),
        )
        .unwrap();
        assert_eq!(
            Value::Object(links.clone()),
            json!({
                "enwiki": {"site": "enwiki", "title": "B", "badges": ["Q7"]},
                "museum.example": {"site": "museum.example", "title": "/7", "badges": []},
                "nosuchwiki": {"site": "nosuchwiki", "title": "Kept", "badges": []},
            })
        );
        merge(
            links,
            &json!({"enwiki": {"site": "enwiki", "badges": []},
                    "museum.example": {"site": "museum.example", "remove": ""},
                    "nosuchwiki": {"site": "nosuchwiki", "title": ""}}),
            &as_shipped(),
        )
        .unwrap();
        assert_eq!(
            Value::Object(links.clone()),
            json!({"enwiki": {"site": "enwiki", "title": "B", "badges": []}})
        );
        // The same title at another URL of the host is another page.
        links.insert(
            "museum.example".into(),
            json!({"site": "museum.example", "title": "/7", "badges": []}),
        );
        let http =
            json!([{"site": "museum.example", "title": "/7", "url": "http://museum.example/7"}]);
        merge(links, &http, &as_shipped()).unwrap();
        assert_eq!(links["museum.example"]["url"], "http://museum.example/7");
        let twice = json!([{"site": "enwiki", "title": "C"},
                           {"url": "https://en.wikipedia.org/wiki/D"}]);
        assert_eq!(
            code(merge(links, &twice, &as_shipped()).unwrap_err()),
            "sitelink-conflict"
        );
    }
}
