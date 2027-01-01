//! Sitelinks at the Action API (06 §4; 0026 §7; mediawiki-compat §4): a site and title, or
//! a URL, read as the one link they name; the item that has a page; the check that a page
//! is on one item; `wbsetsitelink` and `wblinktitles`.
//!
//! A site is an alias's ID (`enwiki`), with a title, or a host (`museum.example`), with a
//! path; either form is stored as [`SiteRegistry::sitelink_at`] writes it. What is not
//! here: a tenant's own aliases (§4.3) and links to the tenant's own pages by page ID
//! (§4.6), neither of which is built.

use std::collections::{BTreeMap, BTreeSet};

use scatter_ingest::sitelinks::Taken;
use scatter_normalize::url::DEFAULT_SCHEMES;
use scatter_normalize::{UrlError, ValueKey};
use scatter_wikibase_changeset::Operation;
use scatter_wikibase_model::entity::{Entity, EntityType, Sitelink};
use scatter_wikibase_model::id::EntityId;
use scatter_wikibase_model::sites::{Site, SiteRegistry};
use serde_json::{Map, Value, json};
use triplespace_projections::common::Partitions as _;
use triplespace_projections::link_hosts::{HostMode, RefusedBy, host_of, host_of_key};
use triplespace_projections::sitelinks::{Holder, MAX_KEY, holders};

use super::write::{
    Subject, check_badges, existing, new_subject, save_with, subject_from_id_or_new,
};
use crate::api::Ctx;
use crate::edit::EditMeta;
use crate::response::{ApiError, ApiResponse};

/// The characters no MediaWiki title holds, so that a link to one is to no page.
const NOT_IN_A_TITLE: &[char] = &['#', '<', '>', '[', ']', '{', '}', '|', '\n'];

fn sites() -> &'static SiteRegistry {
    SiteRegistry::default_registry()
}

/// The URL schemes a sitelink of the tenant may have (`sitelinks.schemes`; 06 §4.1).
pub(super) async fn schemes(ctx: &Ctx) -> Result<Vec<String>, ApiError> {
    let (settings, _) =
        triplespace_accounts::settings::load(ctx.db(), Some(&ctx.tenant.slug)).await?;
    let set: Vec<String> = settings
        .value("sitelinks.schemes")
        .as_ref()
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();
    Ok(if set.is_empty() {
        DEFAULT_SCHEMES.iter().map(ToString::to_string).collect()
    } else {
        set
    })
}

/// A title in the form the site's MediaWiki has it: spaces for underscores, one between
/// words, the first letter upper-cased unless the site's titles are case-sensitive, as the
/// Wiktionaries' and the Lojban Wikipedia's are.
fn site_title(site: &Site, title: &str) -> String {
    let mut main = scatter_titles::Namespaces::embedded()
        .get(0)
        .expect("the registry has a main namespace")
        .clone();
    if site.group.as_deref() == Some("wiktionary") || site.id == "jbowiki" {
        main.case = Some("case-sensitive".into());
    }
    scatter_titles::first_letter(&main, title)
}

fn refused(url: &str, e: &UrlError, schemes: &[String]) -> ApiError {
    match e {
        UrlError::Scheme(s) => ApiError::new(
            "ts-sitelink-scheme",
            format!(
                "A sitelink here may not be a \"{s}\" URL, only one of: {}.",
                schemes.join(", ")
            ),
        ),
        e => ApiError::new(
            "param-illegal",
            format!("\"{url}\" cannot be a sitelink: {e}."),
        ),
    }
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
    schemes: &[String],
) -> Result<Sitelink, ApiError> {
    let allowed: Vec<&str> = schemes.iter().map(String::as_str).collect();
    let at = |u: &str| {
        sites()
            .sitelink_at(u, &allowed)
            .map_err(|e| refused(u, &e, schemes))
    };
    let host = site
        .map(|s| sites().site_host(s).ok_or_else(|| unknown_site(s)))
        .transpose()?;
    let link = match (site.zip(host), title, url) {
        (Some((site, host)), Some(title), url) => {
            let written = match sites().by_host(&host) {
                // A host named as such takes a path, where what is given is one.
                Some(alias) if site == alias.id || !title.starts_with('/') => {
                    let title = site_title(alias, title);
                    if title.is_empty() || title.contains(NOT_IN_A_TITLE) {
                        return Err(ApiError::says(
                            "no-external-page",
                            "wikibase-api-no-external-page",
                            &[&alias.id, &title],
                        ));
                    }
                    Sitelink {
                        site: alias.id.clone(),
                        title,
                        badges: Vec::new(),
                        url: None,
                    }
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
                && sites().site_host(&link.site) != Some(host)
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
            return Err(ApiError::new(
                "not-recognized-site",
                "A sitelink needs a \"site\" and \"title\", or a \"url\".",
            ));
        }
    };
    if sites()
        .sitelink_key(&link)
        .is_none_or(|k| k.as_str().len() > MAX_KEY)
    {
        return Err(ApiError::new(
            "param-illegal",
            format!("A sitelink's URL may have at most {MAX_KEY} bytes."),
        ));
    }
    Ok(link)
}

/// A link as it is served: with its `url`, whether or not it is stored with one (06 §4.3).
pub(crate) fn served(link: &Sitelink) -> Sitelink {
    let mut link = link.clone();
    if link.url.is_none() {
        link.url = sites().sitelink_url(&link);
    }
    link
}

/// Merges the `sitelinks` of `wbeditentity`'s `data` into the entity's links: one link per
/// host, each entry replacing, changing or removing the one it has. An entry without
/// `badges` keeps those of the link it changes, and one without a title its title.
pub(super) fn merge(
    links: &mut Map<String, Value>,
    data: &Value,
    schemes: &[String],
) -> Result<(), ApiError> {
    let entries: Vec<(Option<&str>, &Value)> = match data {
        Value::Array(a) => a.iter().map(|v| (None, v)).collect(),
        Value::Object(o) => o.iter().map(|(k, v)| (Some(k.as_str()), v)).collect(),
        _ => Vec::new(),
    };
    let mut named: BTreeSet<String> = BTreeSet::new();
    for (key, entry) in entries {
        let text = |k: &str| entry.get(k).and_then(Value::as_str);
        let (title, url) = (text("title"), text("url"));
        let site = text("site").or(if url.is_some() { None } else { key });
        let remove = entry.get("remove").is_some() || title == Some("");
        // A mirror's site ID that nothing here knows stands as it is, and can be let go.
        if let Some(site) = site
            && sites().site_host(site).is_none()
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
            sites().site_host(site).ok_or_else(|| unknown_site(site))?
        } else if title.is_none() && url.is_none() {
            let site = site.ok_or_else(|| unknown_site(""))?;
            sites().site_host(site).ok_or_else(|| unknown_site(site))?
        } else {
            let link = read(site, title.filter(|t| !t.is_empty()), url, schemes)?;
            sites()
                .site_host(&link.site)
                .ok_or_else(|| unknown_site(&link.site))?
        };
        let on_host = |k: &str| sites().site_host(k).as_ref() == Some(&read_site);
        let old: Option<Sitelink> = links
            .iter()
            .find(|(k, _)| on_host(k))
            .and_then(|(_, v)| serde_json::from_value(v.clone()).ok());
        if remove {
            links.retain(|k, _| !on_host(k));
            continue;
        }
        if !named.insert(read_site.clone()) {
            return Err(ApiError::new(
                "sitelink-conflict",
                format!("The edit gives the item two links to {read_site}; it can have one."),
            ));
        }
        let mut link = match (&old, title, url) {
            (Some(old), None, None) => old.clone(),
            (Some(old), Some(t), u)
                if t == old.title && (u.is_none() || served(old).url.as_deref() == u) =>
            {
                old.clone()
            }
            (None, None, None) => return Err(no_such_sitelink(&read_site)),
            _ => read(site, title, url, schemes)?,
        };
        link.badges = match entry.get("badges").and_then(Value::as_array) {
            Some(b) => b
                .iter()
                .filter_map(Value::as_str)
                .map(super::entities::parse_id)
                .collect::<Result<_, _>>()?,
            None => old.map(|o| o.badges).unwrap_or_default(),
        };
        links.retain(|k, _| !on_host(k));
        links.insert(
            link.site.clone(),
            serde_json::to_value(&link).map_err(ApiError::internal)?,
        );
    }
    Ok(())
}

fn no_such_sitelink(site: &str) -> ApiError {
    ApiError::says(
        "no-such-sitelink",
        "wikibase-api-no-such-sitelink",
        &[&site],
    )
}

/// The check every write of an entity's links passes (06 §4.2, §4.4): `after`'s new and moved
/// links are to hosts the farm's and the tenant's lists permit, else `ts-sitelink-denied`,
/// naming the list; and to pages no other item has, in the tenant's resolved view, a mirror's items
/// included; else `sitelink-conflict`, naming the item where the caller may read it. The
/// items the subject is the same thing as, by its cluster or by a `same-as` among `extra`,
/// share its pages. A link the edit leaves as it stands is stored as it stands, and is not
/// asked about: what a sync brought may already clash with it (06 §4.5).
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
    for (site, link) in &mut after.sitelinks {
        let key = sites().sitelink_key(link);
        if let Some(old) = was.and_then(|w| w.get(site))
            && sites().sitelink_key(old) == key
            && (key.is_some() || old.title == link.title)
        {
            if old.title == link.title && old.badges == link.badges {
                *link = old.clone();
            }
            continue;
        }
        added.push(link.clone());
        if let Some(key) = key {
            moved.insert(key, link.clone());
        }
    }
    if !added.is_empty() {
        let lists = ctx
            .client
            .link_hosts(&ctx.tenant.slug)
            .await
            .map_err(ApiError::internal)?;
        for link in &added {
            if let Some(host) = host_of(link)
                && let Some(by) = lists.refuses(&host)
            {
                return Err(denied(link, &host, by, lists.mode()));
            }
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
        return Err(conflict(link, other.shown.as_deref()));
    }
    Ok(())
}

/// The refusal of a link to a host that a list does not permit (06 §4.4), naming the list.
// 0026 §3 (A18)
fn denied(link: &Sitelink, host: &str, by: RefusedBy, mode: HostMode) -> ApiError {
    let why = match (by, mode) {
        (RefusedBy::Farm, _) => format!("No wiki of this farm may link to {host}."),
        (RefusedBy::Wiki, HostMode::Allow) => {
            format!("This wiki does not permit sitelinks to {host}.")
        }
        (RefusedBy::Wiki, HostMode::Deny) => {
            format!("This wiki permits sitelinks to listed hosts only, and {host} is not one.")
        }
    };
    ApiError::new("ts-sitelink-denied", why).with(
        "denied",
        json!({"host": host, "site": link.site, "title": link.title, "list": by.setting()}),
    )
}

/// The refusal of a link to a page that another item has. An item the caller may not read
/// is not named (09 §5.3); the page is taken all the same.
fn conflict(link: &Sitelink, shown: Option<&str>) -> ApiError {
    let url = served(link).url;
    let page = format!("{}:{}", link.site, link.title);
    match shown {
        Some(id) => ApiError::new(
            "sitelink-conflict",
            format!("The sitelink {page} is already used by item {id}. Perhaps the items should be merged."),
        )
        .with("conflict", json!({"entity": id, "site": link.site, "title": link.title, "url": url})),
        None => ApiError::new(
            "sitelink-conflict",
            format!("The sitelink {page} is already used by another item."),
        )
        .with("conflict", json!({"site": link.site, "title": link.title, "url": url})),
    }
}

/// [`conflict`], for a link that a write below this crate found taken, a rollback's.
pub(super) async fn refusal(ctx: &Ctx, taken: &Taken) -> Result<ApiError, ApiError> {
    let shown = match sites().sitelink_key(&taken.link) {
        Some(key) => found(ctx, &[key])
            .await?
            .into_values()
            .flatten()
            .find(|h| h.entity_id == taken.by)
            .and_then(|h| h.shown),
        None => None,
    };
    Ok(conflict(&taken.link, shown.as_deref()))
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
pub(crate) struct SiteFilter(BTreeSet<String>);

impl SiteFilter {
    /// The filter a request's `sitefilter` gives.
    pub(crate) fn of(named: &[String]) -> Result<Self, ApiError> {
        named
            .iter()
            .map(|s| {
                sites()
                    .site_host(s)
                    .ok_or_else(|| ApiError::bad_value("sitefilter", s))
            })
            .collect::<Result<_, _>>()
            .map(Self)
    }

    /// Takes the other sites' links out of an entity's JSON.
    pub(crate) fn apply(&self, entity: &mut Value) {
        if self.0.is_empty() {
            return;
        }
        if let Some(Value::Object(links)) = entity.get_mut("sitelinks") {
            links.retain(|site, _| sites().site_host(site).is_some_and(|h| self.0.contains(&h)));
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
}

impl Asked {
    /// The page, its site named by `parameter`.
    pub(crate) fn new(parameter: &str, site: &str, title: &str) -> Result<Self, ApiError> {
        if sites().site_host(site).is_none() {
            return Err(ApiError::bad_value(parameter, site));
        }
        Ok(Self {
            site: site.to_string(),
            title: title.trim().to_string(),
        })
    }

    /// The title in the form the site has it, where the site is an alias. Nothing is asked
    /// of the site itself, so a redirect there is not followed.
    pub(crate) fn normalized(mut self) -> Self {
        if let Some(alias) = sites().by_id(&self.site) {
            self.title = site_title(alias, &self.title);
        }
        self
    }

    /// The keys the page may be held under. A page of a host is asked for without its
    /// scheme, so either is meant.
    fn keys(&self) -> Vec<ValueKey> {
        let Some(host) = sites().site_host(&self.site) else {
            return Vec::new();
        };
        if let Some(alias) = sites().by_host(&host)
            && (self.site == alias.id || !self.title.starts_with('/'))
        {
            return ValueKey::url(&alias.url_for_title(&self.title), DEFAULT_SCHEMES)
                .into_iter()
                .collect();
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
    let lists = ctx
        .reader()
        .link_hosts(&ctx.tenant.slug)
        .await
        .map_err(ApiError::internal)?;
    all.retain(|k| lists.refuses(&host_of_key(k)).is_none());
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
    let asked = Asked::new("site", site, title)?.normalized();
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

/// The link of an entity to a host, whatever it is keyed by.
fn on_host<'a>(links: &'a BTreeMap<String, Sitelink>, host: &str) -> Option<&'a Sitelink> {
    links
        .iter()
        .find(|(k, _)| sites().site_host(k).as_deref() == Some(host))
        .map(|(_, l)| l)
}

/// Gives `entity` a link in place of the one it has to that host.
fn put(entity: &mut Entity, host: &str, link: Sitelink) {
    entity
        .sitelinks
        .retain(|k, _| sites().site_host(k).as_deref() != Some(host));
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
fn foreign_link(subject: &Subject, host: &str) -> Option<ApiError> {
    let before = subject.before.as_ref()?;
    if before
        .local()
        .is_some_and(|l| on_host(&l.sitelinks, host).is_some())
    {
        return None;
    }
    let from = before
        .contributions
        .iter()
        .find(|c| on_host(&c.entity.sitelinks, host).is_some())?;
    Some(
        ApiError::new(
            "ts-foreign-sitelink",
            format!(
                "The sitelink to {host} comes from {} on {} and cannot be removed here. \
                 It can be replaced with another page of {host}.",
                from.graph, from.entity.id
            ),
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
    let title = ctx.params.get("linktitle");
    let url = ctx.params.get("linkurl").filter(|u| !u.trim().is_empty());
    let site = match url {
        Some(_) => ctx.params.get("linksite"),
        None => Some(ctx.params.required("linksite")?),
    };
    if let Some(site) = site
        && sites().site_host(site).is_none()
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
        (title, url) => Some(read(
            site,
            title.filter(|t| !t.is_empty()),
            url,
            &schemes(ctx).await?,
        )?),
    };
    let host = page
        .as_ref()
        .map(|l| l.site.as_str())
        .or(site)
        .and_then(|s| sites().site_host(s))
        .ok_or_else(|| ApiError::missing_param("linksite"))?;
    if ctx.params.get("new").is_some_and(|n| n != "item") {
        return Err(not_item(ctx.params.get("new").unwrap_or_default()));
    }
    let (subject, _) = subject_from_id_or_new(ctx).await?;
    if subject.base.entity_type != EntityType::Item {
        return Err(not_item(subject.id.as_str()));
    }
    let old = on_host(&subject.base.sitelinks, &host).cloned();
    let mut after = subject.base.clone();
    let removes = page.is_none() && (title.is_some() || badges.is_none());
    if removes {
        if old.is_some()
            && let Some(e) = foreign_link(&subject, &host)
        {
            return Err(e);
        }
        after
            .sitelinks
            .retain(|k, _| sites().site_host(k).as_ref() != Some(&host));
    } else {
        let mut link = match (page, &old) {
            (Some(page), _) => page,
            (None, Some(old)) => old.clone(),
            (None, None) => return Err(no_such_sitelink(site.unwrap_or(&host))),
        };
        link.badges =
            badges.unwrap_or_else(|| old.as_ref().map(|o| o.badges.clone()).unwrap_or_default());
        put(&mut after, &host, link);
    }
    let (lastrevid, now) = save_with(ctx, &subject, &after, meta, Vec::new()).await?;
    // What stands now: after a removal, the mirror's link where the local one hid it.
    let stands = now
        .as_ref()
        .and_then(|c| on_host(&c.resolved.entity.sitelinks, &host));
    let mut links = Map::new();
    if let Some(link) = stands {
        links.insert(link.site.clone(), json!(served(link)));
    } else if let Some(old) = old {
        links.insert(
            old.site.clone(),
            json!({"site": old.site, "title": old.title, "removed": ""}),
        );
    }
    Ok(link_response(&subject.id, lastrevid, &links))
}

/// `wblinktitles`: puts two pages of two sites on one item (0012 A106). Where one of them
/// is on an item the other joins it, and where neither is a new item is made of both.
pub(super) async fn wblinktitles(ctx: &Ctx, meta: &EditMeta) -> Result<ApiResponse, ApiError> {
    let schemes = schemes(ctx).await?;
    let page = |site: &str, title: &str| -> Result<(Asked, Sitelink), ApiError> {
        let (s, t) = (ctx.params.required(site)?, ctx.params.required(title)?);
        let asked = Asked::new(site, s, t)?.normalized();
        let link = read(Some(s), Some(t), None, &schemes)?;
        Ok((asked, link))
    };
    let (from, from_link) = page("fromsite", "fromtitle")?;
    let (to, to_link) = page("tosite", "totitle")?;
    if from_link.site == to_link.site {
        return Err(ApiError::new(
            "param-illegal",
            "The from site can not match the to site.",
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
        let host = sites()
            .site_host(&link.site)
            .ok_or_else(|| unknown_site(&link.site))?;
        if let Some(old) = on_host(&after.sitelinks, &host) {
            // The item has another page of that site: linking the two would unlink it.
            return Err(ApiError::new(
                "sitelink-conflict",
                format!(
                    "Item {} already has a sitelink to {}:{}.",
                    subject.id, old.site, old.title
                ),
            )
            .with(
                "conflict",
                json!({"entity": subject.id.as_str(), "site": old.site, "title": old.title}),
            ));
        }
        links.insert(link.site.clone(), json!(served(&link)));
        put(&mut after, &host, link);
    }
    let (lastrevid, _) = save_with(ctx, &subject, &after, meta, Vec::new()).await?;
    Ok(link_response(&subject.id, lastrevid, &links))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schemes() -> Vec<String> {
        vec!["https".into(), "http".into()]
    }

    fn code(e: ApiError) -> String {
        e.code
    }

    /// 0026 §2: one link however it is asked for, and what is no link is refused by name.
    #[test]
    fn a_site_and_title_or_a_url_name_one_link() {
        let of = |s: Option<&str>, t: Option<&str>, u: Option<&str>| read(s, t, u, &schemes());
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
            &schemes(),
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
            &schemes(),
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
        merge(links, &http, &schemes()).unwrap();
        assert_eq!(links["museum.example"]["url"], "http://museum.example/7");
        let twice = json!([{"site": "enwiki", "title": "C"},
                           {"url": "https://en.wikipedia.org/wiki/D"}]);
        assert_eq!(
            code(merge(links, &twice, &schemes()).unwrap_err()),
            "sitelink-conflict"
        );
    }
}
