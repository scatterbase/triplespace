//! The page set of `action=query` (compat §3; 18 §2.3): `titles=`, `pageids=` or
//! `revids=`, resolved to entity pages and document pages alike, as one `pageid` space
//! covers both (03 §4.5).
//!
//! A title that parses as an entity ID is an entity page, as before document pages; any
//! other is resolved into the page namespaces with the tenant's names. A title written
//! in another form than its canonical one is reported under `normalized`; with
//! `redirects`, a document redirect is followed one hop and reported under `redirects`
//! (10 §2.4). Missing and invalid titles are reported as MediaWiki reports them.

use scatter_wikibase_model::id::EntityId;
use serde_json::{Map, Value, json};
use triplespace_projections::{queries, read};

use crate::api::Ctx;
use crate::entity_json::title_of;
use crate::pages::{self, Page, Site};
use crate::response::ApiError;

/// One page of the request.
#[derive(Debug, Clone)]
pub struct PageAsk {
    /// The entity, for an entity page.
    pub id: Option<EntityId>,
    /// For the page of an entity merged into another, which entity that is, and the page's
    /// latest revision, which is the redirect (04 §4.1).
    pub merged: Option<(EntityId, u64)>,
    /// The page's row, for a document page.
    pub doc: Option<Page>,
    /// The page ID.
    pub page_id: u64,
    /// The namespace.
    pub ns: i64,
    /// The title, prefixed.
    pub title: String,
    /// The revision `revids=` named for it.
    pub only_revid: Option<u64>,
}

impl PageAsk {
    fn document(site: &Site, page: Page, only_revid: Option<u64>) -> Self {
        Self {
            id: None,
            merged: None,
            page_id: page.page_id,
            ns: i64::from(page.ns),
            title: site.prefixed(page.ns, &page.title),
            doc: Some(page),
            only_revid,
        }
    }

    /// The page as `pages` lists it before any `prop` module adds to it: its ID, namespace
    /// and title.
    #[must_use]
    pub fn entry(&self) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("pageid".into(), json!(self.page_id));
        m.insert("ns".into(), json!(self.ns));
        m.insert("title".into(), json!(self.title));
        m
    }

    /// The page's content model.
    #[must_use]
    pub fn content_model(&self) -> String {
        match &self.doc {
            Some(d) => d.model.clone(),
            None => crate::modules::revisions::content_model(self.ns).to_string(),
        }
    }
}

/// What the page set resolved.
#[derive(Debug, Default)]
pub struct PageSet {
    /// The pages found.
    pub pages: Vec<PageAsk>,
    /// Entries for the pages not found, as `pages` lists them.
    pub missing: Vec<Value>,
    /// `{from, to}` for titles given in another form.
    pub normalized: Vec<Value>,
    /// `{from, to}` for redirects followed.
    pub redirects: Vec<Value>,
}

impl PageSet {
    /// Puts `normalized`, `redirects` and the missing pages into the query object.
    pub fn report(&mut self, query: &mut Map<String, Value>) {
        if !self.normalized.is_empty() {
            query.insert(
                "normalized".into(),
                Value::Array(std::mem::take(&mut self.normalized)),
            );
        }
        if !self.redirects.is_empty() {
            query.insert(
                "redirects".into(),
                Value::Array(std::mem::take(&mut self.redirects)),
            );
        }
        if !self.missing.is_empty() {
            query.insert(
                "pages".into(),
                Value::Array(std::mem::take(&mut self.missing)),
            );
        }
    }
}

fn flag(ctx: &Ctx) -> Value {
    if ctx.formatversion == 2 {
        json!(true)
    } else {
        json!("")
    }
}

/// Whether the request names a page set.
#[must_use]
pub fn asked(ctx: &Ctx) -> bool {
    ["titles", "pageids", "revids"]
        .iter()
        .any(|p| !ctx.params.list(p).is_empty())
}

/// Resolves the request's page set.
#[allow(clippy::too_many_lines)]
pub async fn resolve(ctx: &Ctx, site: &Site) -> Result<PageSet, ApiError> {
    let titles = ctx.params.list("titles");
    let pageids = ctx.params.list("pageids");
    let revids = ctx.params.list("revids");
    if !asked(ctx) {
        return Err(ApiError::one_of(&["titles", "pageids", "revids"]));
    }
    let tenant = ctx.tenant.slug.as_str();
    let hidden = pages::hidden(ctx).await?;
    let follow = ctx.params.flag("redirects");
    let mut set = PageSet::default();
    // Each entity asked for, with the entry that answers for it when it is missing or
    // absent: the request's own words (a title, a page ID, a revision ID) and never the
    // entity's ID, which a caller who may not read the entity has not been given (09 §5.3).
    let mut entities: Vec<(EntityId, Option<u64>, Value)> = Vec::new();
    let mut docs: Vec<(Page, Option<u64>)> = Vec::new();

    for t in &titles {
        if let Some(id) = pages::entity_of_title(site, t) {
            entities.push((id, None, json!({"title": t, "missing": flag(ctx)})));
            continue;
        }
        let Some(title) = pages::resolve_title(site, t) else {
            set.missing.push(json!({"title": t, "invalid": flag(ctx),
                "invalidreason": "The requested page title is empty or contains only the name of a namespace."}));
            continue;
        };
        let prefixed = site.prefixed(title.namespace(), title.text());
        if prefixed != *t {
            set.normalized.push(json!({"from": t, "to": prefixed}));
        }
        match pages::by_title(ctx.db(), tenant, &hidden, &title).await? {
            Some(p) => docs.push((p, None)),
            None => set
                .missing
                .push(json!({"ns": title.namespace(), "title": prefixed, "missing": flag(ctx)})),
        }
    }
    for p in &pageids {
        let n: i64 = p.parse().map_err(|_| ApiError::bad_value("pageids", p))?;
        let row = queries::entities::id_of_page(ctx.db(), &ctx.tenant.slug, n).await?;
        if let Some(id) = row.and_then(|id| EntityId::parse(&id).ok()) {
            // An entity the caller may not read is absent; its page ID names nothing
            // (09 §5.3).
            let held = crate::pages::held(ctx, id.as_str(), None).await?;
            if crate::pages::entity_readable(ctx, id.as_str(), &held).await? {
                entities.push((id, None, json!({"pageid": n, "missing": flag(ctx)})));
                continue;
            }
            set.missing.push(json!({"pageid": n, "missing": flag(ctx)}));
            continue;
        }
        match pages::by_id(ctx.db(), tenant, &hidden, u64::try_from(n).unwrap_or(0)).await? {
            Some(page) => docs.push((page, None)),
            None => set.missing.push(json!({"pageid": n, "missing": flag(ctx)})),
        }
    }
    for r in &revids {
        let n: u64 = r.parse().map_err(|_| ApiError::bad_value("revids", r))?;
        match queries::activity::target_of_revid(ctx.db(), &ctx.tenant.slug, n).await? {
            Some((Some(1), Some(id))) => match EntityId::parse(&id) {
                Ok(id) => entities.push((id, Some(n), json!({"revid": n, "missing": flag(ctx)}))),
                Err(_) => set.missing.push(json!({"revid": n, "missing": flag(ctx)})),
            },
            Some((Some(2), Some(id))) => {
                match pages::by_id(ctx.db(), tenant, &hidden, id.parse().unwrap_or(0)).await? {
                    Some(page) => docs.push((page, Some(n))),
                    None => set.missing.push(json!({"revid": n, "missing": flag(ctx)})),
                }
            }
            _ => set.missing.push(json!({"revid": n, "missing": flag(ctx)})),
        }
    }

    for (page, only_revid) in docs {
        let page = if follow && page.is_redirect && only_revid.is_none() {
            match queries::pages::follow(ctx.db(), tenant, &hidden, page.page_id).await? {
                Some((to, target)) => {
                    let from = site.prefixed(page.ns, &page.title);
                    let to_title = site.prefixed(to.ns.unwrap_or(0), &to.title);
                    set.redirects.push(json!({"from": from, "to": to_title}));
                    // A target the caller may not read is a target that is missing
                    // (09 §5.3), and is listed as one.
                    let Some(p) = target else {
                        set.missing
                            .push(json!({"ns": to.ns, "title": to_title, "missing": flag(ctx)}));
                        continue;
                    };
                    p
                }
                None => page,
            }
        } else {
            page
        };
        set.pages.push(PageAsk::document(site, page, only_revid));
    }

    for (id, only_revid, missing) in entities {
        let Some(mut ask) = entity_ask(ctx, &id).await? else {
            set.missing.push(missing);
            continue;
        };
        // `redirects=1` follows a merged entity's page as it does a document's. One whose
        // target the caller may not read is not followed: nothing says where it leads.
        if follow
            && only_revid.is_none()
            && let Some((to, _)) = &ask.merged
            && let Some(target) = entity_ask(ctx, to).await?
        {
            set.redirects
                .push(json!({"from": ask.title, "to": target.title}));
            ask = target;
        }
        ask.only_revid = only_revid;
        set.pages.push(ask);
    }
    Ok(set)
}

/// An entity's page, or `None` where the entity does not exist or is deleted. One merged into
/// another has its page still, with the revisions made there, the redirect the last of them
/// (0004 A30).
pub async fn entity_ask(ctx: &Ctx, id: &EntityId) -> Result<Option<PageAsk>, ApiError> {
    let current = read::current(ctx.db(), ctx.app.order(), &ctx.tenant.slug, id)
        .await
        .map_err(ApiError::internal)?;
    // Absent under a restriction the caller does not satisfy, and for a deleted one
    // outside its group (09 §5.3, §6.2).
    let held = crate::pages::held(ctx, id.as_str(), current.as_ref()).await?;
    if !crate::pages::entity_readable(ctx, id.as_str(), &held).await? {
        return Ok(None);
    }
    Ok(match current {
        Some(c) => {
            let (ns, title) = title_of(id, &c.resolved.entity.entity_type);
            Some(PageAsk {
                id: Some(id.clone()),
                merged: None,
                doc: None,
                page_id: c.page_id,
                ns,
                title,
                only_revid: None,
            })
        }
        None => merged_ask(ctx, id).await?,
    })
}

/// The page of an entity merged into another in the tenant's local graph. One merged upstream
/// has no revisions here, and no page.
async fn merged_ask(ctx: &Ctx, id: &EntityId) -> Result<Option<PageAsk>, ApiError> {
    let tenant = ctx.tenant.slug.as_str();
    let registry = ctx.registry().await?;
    let Some(alias) = read::alias(&ctx.reader(), registry, tenant, id)
        .await
        .map_err(ApiError::internal)?
    else {
        return Ok(None);
    };
    let newest = triplespace_projections::revisions::newest(ctx.db(), tenant, id)
        .await
        .map_err(ApiError::internal)?;
    let Some((page_id, revid)) = newest.and_then(|h| Some((h.page_id?, h.revid?))) else {
        return Ok(None);
    };
    let entity_type = scatter_wikibase_model::entity::EntityType::parse(
        id.implied_entity_type().unwrap_or("item"),
    );
    let (ns, title) = title_of(id, &entity_type);
    Ok(Some(PageAsk {
        id: Some(id.clone()),
        merged: Some((alias.target, revid)),
        doc: None,
        page_id,
        ns,
        title,
        only_revid: None,
    }))
}

/// A document page's page.
#[must_use]
pub fn document_ask(site: &Site, page: Page) -> PageAsk {
    PageAsk::document(site, page, None)
}
