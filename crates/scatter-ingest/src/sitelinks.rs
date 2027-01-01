//! The check of 06 §4.2, that a page is on one item and an item has one page of a host,
//! for what does not come through the Action API: a bulk job's operations
//! ([`crate::batch`]; 0026 A15), and what a surface puts back with [`taken`], a rollback or
//! the inverse of a job's record (0026 A14).
//!
//! A job's own records are not composed when its next block is checked (03 §6.2), so the
//! view alone does not say who has a page while a job runs. [`Moves`] is what the job has
//! done to the links of the entities it wrote, and is asked before the view.

use std::collections::{BTreeMap, BTreeSet};

use scatter_providers::Registry;
use scatter_wikibase_changeset::{Operation, SitelinkPatch};
use scatter_wikibase_model::entity::Sitelink;
use scatter_wikibase_model::id::Subject;
use scatter_wikibase_model::sites::{SiteRegistry, host_and_path};

use crate::IngestError;
use crate::store::{IngestStore, PageHolder};

/// A sitelink that cannot be given to an entity, since another has its page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Taken {
    /// The link.
    pub link: Sitelink,
    /// The item that has the page, whoever may read it: what tells it to a reader asks
    /// first (09 §5.3).
    pub by: String,
}

/// A link's identity: its normalized URL's key (0129 §2), and the host in it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Page {
    key: String,
    host: String,
}

fn page(link: &Sitelink) -> Option<Page> {
    let key = SiteRegistry::default_registry().sitelink_key(link)?;
    let text = key.as_str();
    let url = text.split_once('\u{1f}').map_or(text, |(_, url)| url);
    Some(Page {
        host: host_and_path(url).0.to_string(),
        key: text.to_string(),
    })
}

fn patched(site: &str, patch: &SitelinkPatch) -> Sitelink {
    Sitelink {
        site: site.to_string(),
        title: patch.title.clone(),
        badges: patch.badges.clone(),
        url: patch.url.clone(),
    }
}

/// The links an operation gives its entity.
fn given(op: &Operation) -> Vec<Sitelink> {
    match op {
        Operation::Create { entity, .. } => entity.sitelinks.values().cloned().collect(),
        Operation::Add {
            sitelinks, entity, ..
        } => sitelinks
            .iter()
            .map(|(site, patch)| patched(site, patch))
            .chain(
                entity
                    .iter()
                    .flat_map(|e| e.sitelinks.values().cloned().collect::<Vec<_>>()),
            )
            .collect(),
        _ => Vec::new(),
    }
}

fn subject(op: &Operation) -> Option<String> {
    match op.subject() {
        Some(Subject::Entity(id)) => Some(id.to_string()),
        _ => None,
    }
}

/// Gives `settle` the links an operation gives its entity, a whole state's and then the
/// others, and puts what it answers in their place.
fn relink(
    op: &mut Operation,
    settle: &mut dyn FnMut(Vec<Sitelink>) -> Result<Vec<Sitelink>, String>,
) -> Result<(), String> {
    let (entity, sitelinks) = match op {
        Operation::Create { entity, .. } | Operation::CreateOrAdd { entity, .. } => {
            (Some(entity), None)
        }
        Operation::Add {
            sitelinks, entity, ..
        } => (entity.as_mut(), Some(sitelinks)),
        _ => (None, None),
    };
    if let Some(entity) = entity {
        let links = std::mem::take(&mut entity.sitelinks);
        entity.sitelinks = settle(links.into_values().collect())?
            .into_iter()
            .map(|l| (l.site.clone(), l))
            .collect();
    }
    if let Some(sitelinks) = sitelinks {
        let links = sitelinks.iter().map(|(s, p)| patched(s, p)).collect();
        *sitelinks = settle(links)?
            .into_iter()
            .map(|l| {
                (
                    l.site,
                    SitelinkPatch {
                        title: l.title,
                        badges: l.badges,
                        url: l.url,
                    },
                )
            })
            .collect();
    }
    Ok(())
}

/// Puts a job's links to the tenant's own pages in the form they are stored in, each by the
/// page's permanent address (06 §4.6), asking the store of all of them at once. An operation
/// with a link that can be to no page becomes its refusal.
// 0038 §6 (A20)
pub(crate) async fn to_own_pages<S: IngestStore>(
    store: &S,
    cx: &mut S::Cx,
    tenant: &str,
    ops: &mut [(usize, Result<Operation, String>)],
) -> Result<(), IngestError> {
    let mut links: Vec<Sitelink> = Vec::new();
    for op in ops.iter_mut().filter_map(|(_, op)| op.as_mut().ok()) {
        let mut note = |l: Vec<Sitelink>| {
            links.extend(l.iter().cloned());
            Ok(l)
        };
        relink(op, &mut note).map_err(IngestError::Adapter)?;
    }
    if links.is_empty() {
        return Ok(());
    }
    let mut stored = store.own_pages(cx, tenant, links).await?.into_iter();
    for (_, slot) in ops {
        let Ok(op) = slot else { continue };
        let mut wrong = None;
        let mut take = |l: Vec<Sitelink>| {
            let mut out = Vec::with_capacity(l.len());
            for link in stored.by_ref().take(l.len()) {
                match link {
                    Ok(link) => out.push(link),
                    Err(e) => wrong = Some(e),
                }
            }
            Ok(out)
        };
        relink(op, &mut take).map_err(IngestError::Adapter)?;
        if let Some(e) = wrong {
            *slot = Err(format!("{e} (ts-sitelink-no-page)"));
        }
    }
    Ok(())
}

/// Puts a job's links under the sites they are stored by (06 §4.3): a host with an alias
/// under the alias, and any other in its A-label form. So `en.wikipedia.org` and `enwiki`
/// are one site to what is applied, as they are to a reader. `sites` has the tenant's own
/// aliases, which a job may name a site by and nothing is stored under.
///
/// # Errors
///
/// The host, where the operation gives its entity two links to it.
pub(crate) fn one_per_host(op: &mut Operation, sites: &SiteRegistry) -> Result<(), String> {
    let mut settle = |links: Vec<Sitelink>| -> Result<Vec<Sitelink>, String> {
        let mut hosts = BTreeSet::new();
        let mut out = Vec::with_capacity(links.len());
        for link in links {
            let link = stored(sites.stored(link));
            if let Some(Page { host, .. }) = page(&link)
                && !hosts.insert(host.clone())
            {
                return Err(format!(
                    "it gives the item two links to {host}; it can have one (sitelink-conflict)"
                ));
            }
            out.push(link);
        }
        Ok(out)
    };
    relink(op, &mut settle)?;
    if let Operation::Remove { sitelinks, .. } = op {
        let known = SiteRegistry::default_registry();
        for site in sitelinks {
            if let Some(host) = sites.site_host(site) {
                *site = known.by_host(&host).map_or(host, |alias| alias.id.clone());
            }
        }
    }
    Ok(())
}

/// The site IDs an operation names.
fn named(op: &Operation) -> Vec<&String> {
    match op {
        Operation::Create { entity, .. } | Operation::CreateOrAdd { entity, .. } => {
            entity.sitelinks.values().map(|l| &l.site).collect()
        }
        Operation::Add {
            sitelinks, entity, ..
        } => {
            let whole = entity.iter().flat_map(|e| e.sitelinks.values());
            sitelinks.keys().chain(whole.map(|l| &l.site)).collect()
        }
        Operation::Remove { sitelinks, .. } => sitelinks.iter().collect(),
        _ => Vec::new(),
    }
}

/// Whether an operation names a site that is no host and has no embedded alias.
pub(crate) fn names_unknown_site(op: &Operation) -> bool {
    let sites = SiteRegistry::default_registry();
    named(op).iter().any(|s| sites.site_host(s).is_none())
}

/// The hosts an operation as written gives its entity links to, by the aliases `sites`.
pub(crate) fn hosts(op: &Operation, sites: &SiteRegistry) -> BTreeSet<String> {
    let links = match op {
        Operation::CreateOrAdd { entity, .. } => entity.sitelinks.values().cloned().collect(),
        op => given(op),
    };
    links
        .into_iter()
        .map(|l| sites.stored(l))
        .filter_map(|l| {
            page(&l)
                .map(|p| p.host)
                .or_else(|| sites.site_host(&l.site))
        })
        .collect()
}

/// A link under the site it is stored by; one under an alias already, or under a site ID
/// nobody registered, as it is.
fn stored(mut link: Sitelink) -> Sitelink {
    let sites = SiteRegistry::default_registry();
    if sites.by_id(&link.site).is_some() {
        return link;
    }
    let Some(host) = sites.site_host(&link.site) else {
        return link;
    };
    link.site = host;
    if sites.by_host(&link.site).is_some()
        && let Some(url) = sites.sitelink_url(&link)
        && let Some(scheme) = url.split(':').next()
        && let Ok(under) = sites.sitelink_at(&url, &[scheme])
    {
        return Sitelink {
            badges: link.badges,
            ..under
        };
    }
    link
}

/// What a job has done to one entity's links.
#[derive(Debug, Clone, Default)]
struct Left {
    /// The job wrote the entity's whole local state, so a host not in `hosts` has no link
    /// of it.
    whole: bool,
    /// Per host, the page the job left the entity's link on, or that it has none.
    hosts: BTreeMap<String, Option<String>>,
}

/// What a job has done to the links of the entities it wrote, which the view does not show
/// until the records are composed.
#[derive(Debug, Default)]
pub struct Moves {
    left: BTreeMap<String, Left>,
    /// The entities the job left on each page.
    on: BTreeMap<String, BTreeSet<String>>,
    /// The `same-as` links of the job, both ways, whichever line they are on.
    same: BTreeMap<String, BTreeSet<String>>,
    /// What `left` held of the entities written since [`Self::keep`].
    undo: BTreeMap<String, Option<Left>>,
}

impl Moves {
    /// For a job of `ops`, whose `same-as` links hold for all of it: two items a job says
    /// are one thing share a page, in whichever order it says so.
    pub(crate) fn of<'a>(ops: impl IntoIterator<Item = &'a Operation>) -> Self {
        let mut moves = Self::default();
        for op in ops {
            if let Operation::SameAs { ids, .. } = op {
                for a in ids {
                    for b in ids.iter().filter(|b| *b != a) {
                        moves
                            .same
                            .entry(a.to_string())
                            .or_default()
                            .insert(b.to_string());
                    }
                }
            }
        }
        moves
    }

    /// Takes `entity` off the pages `left` has it on, or puts it on them.
    fn index(&mut self, entity: &str, put: bool) {
        let pages: Vec<String> = self
            .left
            .get(entity)
            .into_iter()
            .flat_map(|l| l.hosts.values().flatten().cloned())
            .collect();
        for page in pages {
            let on = self.on.entry(page.clone()).or_default();
            if put {
                on.insert(entity.to_string());
            } else {
                on.remove(entity);
            }
            if on.is_empty() {
                self.on.remove(&page);
            }
        }
    }

    /// Notes what `op` does to its entity's links.
    fn note(&mut self, op: &Operation) {
        let Some(entity) = subject(op) else { return };
        let links = given(op);
        let whole = matches!(
            op,
            Operation::Create { .. }
                | Operation::Add {
                    overwrite: true,
                    ..
                }
        );
        let removed: &[String] = match op {
            Operation::Remove { sitelinks, .. } => sitelinks,
            _ => &[],
        };
        if links.is_empty() && removed.is_empty() && !whole {
            return;
        }
        let was = self.left.get(&entity).cloned();
        self.undo.entry(entity.clone()).or_insert(was);
        self.index(&entity, false);
        let left = self.left.entry(entity.clone()).or_default();
        if whole {
            left.whole = true;
            left.hosts.clear();
        }
        for p in links.iter().filter_map(page) {
            left.hosts.insert(p.host, Some(p.key));
        }
        for site in removed {
            if let Some(host) = SiteRegistry::default_registry().site_host(site) {
                left.hosts.insert(host, None);
            }
        }
        self.index(&entity, true);
    }

    /// The operations noted are written.
    pub(crate) fn keep(&mut self) {
        self.undo.clear();
    }

    /// The operations noted since [`Self::keep`] were rolled back.
    pub(crate) fn forget(&mut self) {
        for (entity, was) in std::mem::take(&mut self.undo) {
            self.index(&entity, false);
            match was {
                Some(left) => {
                    self.left.insert(entity.clone(), left);
                }
                None => {
                    self.left.remove(&entity);
                }
            }
            self.index(&entity, true);
        }
    }

    /// Whether `holder` still has `page`, which the view says it has. What a local record
    /// takes away is the local graph's link alone; a link it puts in another's place is
    /// the entity's whatever graph the other was from (06 §4.5).
    fn still(&self, holder: &PageHolder, page: &Page) -> bool {
        let Some(left) = self.left.get(&holder.entity) else {
            return true;
        };
        match left.hosts.get(&page.host) {
            Some(Some(now)) => *now == page.key,
            Some(None) => !holder.local,
            None => !(left.whole && holder.local),
        }
    }

    /// The entities that have `page`: those the view names, in its order, without those
    /// the job moved off it, and those the job put on it.
    fn holders(&self, page: &Page, view: &[PageHolder]) -> Vec<String> {
        let mut out: Vec<String> = view
            .iter()
            .filter(|h| self.still(h, page))
            .map(|h| h.entity.clone())
            .collect();
        for e in self.on.get(&page.key).into_iter().flatten() {
            if !out.contains(e) {
                out.push(e.clone());
            }
        }
        out
    }

    /// The first link `ops` would give an entity to a page that another has, a mirror's
    /// items included, with the place in `ops` of the operation that gives it. What the
    /// operations before it do is noted ([`Self::note`]), for the caller to keep or forget.
    ///
    /// A link the entity has already is not asked about, nor a page an item that is the same
    /// thing as it has: a member of its cluster, or one a `same-as` of the job names.
    ///
    /// # Errors
    ///
    /// The store's.
    pub(crate) async fn admit<S: IngestStore>(
        &mut self,
        store: &S,
        cx: &mut S::Cx,
        tenant: &str,
        registry: &Registry,
        ops: &[&Operation],
    ) -> Result<Option<(usize, Taken)>, IngestError> {
        let asked: Vec<Vec<(Page, Sitelink)>> = ops
            .iter()
            .map(|op| {
                let links = subject(op).map(|_| given(op)).unwrap_or_default();
                links
                    .into_iter()
                    .filter_map(|l| Some((page(&l)?, l)))
                    .collect()
            })
            .collect();
        let links: Vec<Sitelink> = asked.iter().flatten().map(|(_, l)| l.clone()).collect();
        let mut view = if links.is_empty() {
            Vec::new()
        } else {
            store.sitelink_holders(cx, tenant, registry, &links).await?
        }
        .into_iter();
        for (i, (op, asked)) in ops.iter().zip(asked).enumerate() {
            if let Some(entity) = subject(op) {
                let mut same: Option<BTreeSet<String>> = None;
                for (page, link) in asked {
                    let held = self.holders(&page, &view.next().unwrap_or_default());
                    if held.is_empty() || held.contains(&entity) {
                        continue;
                    }
                    if same.is_none() {
                        same = Some(self.same_as(store, cx, tenant, &entity).await?);
                    }
                    if let Some(by) = held
                        .into_iter()
                        .find(|h| !same.as_ref().is_some_and(|s| s.contains(h)))
                    {
                        return Ok(Some((i, Taken { link, by })));
                    }
                }
            }
            self.note(op);
        }
        Ok(None)
    }

    /// Everything that is the same thing as `entity`: what the job links it to, and what
    /// each of those is in a cluster with.
    async fn same_as<S: IngestStore>(
        &self,
        store: &S,
        cx: &mut S::Cx,
        tenant: &str,
        entity: &str,
    ) -> Result<BTreeSet<String>, IngestError> {
        let mut same = BTreeSet::from([entity.to_string()]);
        let mut next = vec![entity.to_string()];
        while let Some(id) = next.pop() {
            for other in self.same.get(&id).into_iter().flatten() {
                if same.insert(other.clone()) {
                    next.push(other.clone());
                }
            }
            // A member's cluster is this one, so it is read again only for its links.
            for other in store.cluster_of(cx, tenant, &id).await? {
                if same.insert(other.clone()) && self.same.contains_key(&other) {
                    next.push(other);
                }
            }
        }
        Ok(same)
    }
}

/// The first link `ops` would give an entity to a page that another item of the tenant's
/// resolved view has, a mirror's items included (06 §4.2), as one edit: a rollback's, or
/// the inverse of a job's record. A link the entity has already is not asked about, nor one
/// that its cluster shares.
///
/// It reads what is composed, in the unit of work that writes `ops`: of an edit of another
/// item that is not composed yet it knows nothing, as no edit's check does (0026 A11).
///
/// # Errors
///
/// The store's.
pub async fn taken<S: IngestStore>(
    store: &S,
    cx: &mut S::Cx,
    tenant: &str,
    registry: &Registry,
    ops: &[Operation],
) -> Result<Option<Taken>, IngestError> {
    let ops: Vec<&Operation> = ops.iter().collect();
    Ok(Moves::default()
        .admit(store, cx, tenant, registry, &ops)
        .await?
        .map(|(_, t)| t))
}
