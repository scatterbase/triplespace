//! Entity pages (0010 §2; 0003): an item, property, foreign entity or keyed entity
//! (`Domain:wikipedia.org`), read from the API in the viewer's name.
//!
//! A page is made of regions, and `action=render` serves each region alone (0057 §8):
//!
//! | Region | Content |
//! |---|---|
//! | `terms` | The description and aliases under the title |
//! | `statements/{P}` | One statement group, also for a property the entity does not use |
//! | `statements` | The Statements tab: its groups, its references and "Where this comes from" |
//! | `identifiers` | The Identifiers tab's groups and references |
//! | `sitelinks` | The Sitelinks tab, grouped by host |
//! | (none) | The Statements tab, as `statements` |
//!
//! A group's footnote numbers are the tab's (`notes`), so `statements/{P}` numbers them as
//! the whole tab would; the editor swaps in the whole tab after a save, so that a new
//! reference renumbers every group after it.
//!
//! Each statement group takes the shape `scatter-wikibase-shape` gives it (0003 §3), drawn
//! only on the server, its charts and timelines as SVG (implements 0034 §3 (A16)):
//! Single, Timeline, Series, Table (or a numbered list, or a Matrix), Chips or List, with
//! best values leading, other and deprecated values folded, shared qualifiers stated once
//! and references as endnotes, each numbered once for the tab (§4–5). `shapes` draws them; `chart` draws the
//! Series chart and the Timeline axis as SVG.
//!
//! One page costs three API calls in parallel with the frame's (`wbgetentities` for the
//! entity, its provenance, and `siteinfo`), then one `wbgetentities` per 50 entities it
//! refers to, for their labels and data types.

mod chart;
pub mod diff;
pub mod full;
pub mod history;
pub mod model;
mod notes;
pub mod remote;
mod values;
mod view;

use std::collections::{BTreeMap, BTreeSet};

use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use scatter_wikibase_fusion::badges::BadgeRegistry;
use scatter_wikibase_ids::TriplespaceId as _;
use scatter_wikibase_model::entity::Entity;
use scatter_wikibase_model::id::EntityId;
use scatter_wikibase_model::statement::{Snak, SnakKind, Statement};
use scatter_wikibase_model::value::{DataType, DataValue};
use serde_json::Value;
use triplespace_client::{CacheInfo, ClientError, Provenance, SiteInfo};

use scatter_wikibase_shape::{Role, Roles};

pub use notes::Endnotes;

use triplespace_ui_kit::Site;
use triplespace_ui_kit::codex::MessageKind;
use triplespace_ui_kit::features::Feature;
use triplespace_ui_kit::frame::{Item, Page, Tab, title_url};
use triplespace_ui_kit::i18n::Messages;
use triplespace_ui_kit::pages::{self, Context, ModerationTabs, Peer};

/// The namespaces whose pages are entities, by prefix (`namespaces.toml`: 120, 122,
/// 210, 212, 216, 314).
const ENTITY_NAMESPACES: &[&str] = &[
    "Item:",
    "Property:",
    "Domain:",
    "Keyword:",
    "Notation:",
    "Remote:",
];

/// Whether a title is an entity page's.
#[must_use]
pub fn is_entity_title(title: &str) -> bool {
    ENTITY_NAMESPACES
        .iter()
        .any(|p| title.strip_prefix(p).is_some_and(|rest| !rest.is_empty()))
}

/// The entity type an ID's shape implies; `item` where it implies none.
#[must_use]
pub fn entity_type_of(id: &str) -> String {
    EntityId::parse(id)
        .ok()
        .and_then(|e| e.implied_entity_type().map(str::to_string))
        .unwrap_or_else(|| "item".to_string())
}

/// The page title of an entity (0017 §1; `namespaces.toml`).
#[must_use]
pub fn page_title(id: &str, entity_type: &str) -> String {
    // A keyed entity's namespace is its type's; a source's entity (`mhc:Q1`, 0078 §2)
    // is in its entity type's namespace, as a foreign one is.
    if let Some((t, key)) = id.split_once(':') {
        match t {
            "domain" => return format!("Domain:{key}"),
            "keyword" => return format!("Keyword:{key}"),
            "notation" => return format!("Notation:{key}"),
            "remote" => return format!("Remote:{key}"),
            _ => {}
        }
    }
    match entity_type {
        "property" => format!("Property:{id}"),
        _ => format!("Item:{id}"),
    }
}

/// The URL of an entity's page.
#[must_use]
pub fn entity_href(id: &str, entity_type: &str) -> String {
    format!("/wiki/{}", title_url(&page_title(id, entity_type)))
}

/// The local or foreign ID a concept IRI names: the tenant's own concept base, or a
/// provider's IRI template (`http://www.wikidata.org/entity/{upstream_id}` → `WDQ…`).
#[must_use]
pub fn unit_id(iri: &str, site: &SiteInfo) -> Option<String> {
    if !site.concept_base.is_empty()
        && let Some(id) = iri.strip_prefix(&site.concept_base)
        && EntityId::parse(id).is_ok()
    {
        return Some(id.to_string());
    }
    for p in &site.providers {
        for t in &p.types {
            let Some((head, tail)) = t.iri.split_once("{upstream_id}") else {
                continue;
            };
            let Some(upstream) = iri.strip_prefix(head).and_then(|r| r.strip_suffix(tail)) else {
                continue;
            };
            let Some(rest) = upstream.strip_prefix(&t.upstream_prefix) else {
                continue;
            };
            let id = format!("{}{}{rest}", p.code, t.code);
            if !rest.is_empty() && EntityId::parse(&id).is_ok() {
                return Some(id);
            }
        }
    }
    None
}

/// One badge by its item (19 §1.6): named by the interface message the badge registry
/// gives it, with that message's tip, or else by the item's `label` and `description`, or
/// its ID; with the registry's icon (a tenant's own badge, `tag`), linked to the item,
/// except "Best value", which marks a rank rather than naming an item a reader visits
/// (implements 0114 §4 (A2)).
#[must_use]
pub fn badge_model(
    m: &Messages,
    item: &str,
    label: Option<&str>,
    description: Option<&str>,
) -> triplespace_ui_kit::badge::BadgeModel {
    use scatter_wikibase_fusion::badges::BadgeSource;
    let entry = EntityId::parse(item)
        .ok()
        .and_then(|i| BadgeRegistry::default_registry().get(&i));
    let (text, tip) = match entry.and_then(|b| b.message.as_deref()) {
        Some(key) => {
            let tip_key = format!("{key}-tip");
            (m.get(key), m.has(&tip_key).then(|| m.get(&tip_key)))
        }
        None => (
            label.map_or_else(|| item.to_string(), str::to_string),
            description.map(str::to_string),
        ),
    };
    let best = entry.is_some_and(|b| matches!(b.source, BadgeSource::Rank { .. }));
    triplespace_ui_kit::badge::BadgeModel::new(
        text,
        tip,
        (!best).then(|| entity_href(item, "item")),
        entry.map_or("tag", |b| b.icon.as_str()),
        best,
    )
}

/// The labels and data types of the entities a page refers to.
#[derive(Debug, Clone, Default)]
pub struct Lookup {
    /// Each entity's label in the reader's term chain, with its language.
    labels: BTreeMap<String, (String, String)>,
    /// The entities whose label was fetched from their home site, not stored (0012 A97).
    fetched: BTreeSet<String>,
    /// Each property's data type.
    datatypes: BTreeMap<String, String>,
    /// The `class` badges of the entity and the properties it uses (06 §6.2).
    badges: BTreeMap<String, Vec<String>>,
    /// The descriptions of badge items, for their tooltips (19 §1.6).
    descriptions: BTreeMap<String, String>,
    /// The formatter URL of each property whose external identifiers link by one (06 §1.2).
    formatters: BTreeMap<String, String>,
}

impl Lookup {
    /// From `wbgetentities` results, choosing each label along `chain`.
    #[must_use]
    pub fn from_entities(found: &BTreeMap<String, Value>, chain: &[String]) -> Self {
        let mut out = Self::default();
        for (id, v) in found {
            if let Some(labels) = v["labels"].as_object()
                && let Some((lang, text)) = chain.iter().find_map(|l| {
                    labels
                        .get(l)
                        .and_then(|t| t["value"].as_str())
                        .map(|t| (l.clone(), t.to_string()))
                })
            {
                out.labels.insert(id.clone(), (text, lang));
            }
            if let Some(dt) = v["datatype"].as_str() {
                out.datatypes.insert(id.clone(), dt.to_string());
            }
        }
        out
    }

    /// From the bulk labels route's answer (0012 A70): each entity's label and its
    /// language. A property's data type is read from its statements' snaks.
    #[must_use]
    pub fn from_labels(labels: BTreeMap<String, triplespace_client::entity::Label>) -> Self {
        let fetched = labels
            .iter()
            .filter(|(_, l)| l.is_fetched())
            .map(|(id, _)| id.clone())
            .collect();
        Self {
            labels: labels
                .into_iter()
                .map(|(id, l)| (id, (l.value, l.language)))
                .collect(),
            fetched,
            datatypes: BTreeMap::new(),
            badges: BTreeMap::new(),
            descriptions: BTreeMap::new(),
            formatters: BTreeMap::new(),
        }
    }

    /// Adds formatter URLs, by property.
    pub fn add_formatters(&mut self, formatters: BTreeMap<String, String>) {
        self.formatters.extend(formatters);
    }

    /// A property's formatter URL.
    #[must_use]
    pub fn formatter(&self, property: &str) -> Option<&str> {
        self.formatters.get(property).map(String::as_str)
    }

    /// Adds descriptions, by ID.
    pub fn add_descriptions(&mut self, descriptions: BTreeMap<String, String>) {
        self.descriptions.extend(descriptions);
    }

    /// An entity's description, where the page has it.
    #[must_use]
    pub fn description(&self, id: &str) -> Option<&str> {
        self.descriptions.get(id).map(String::as_str)
    }

    /// Adds the `class` badges the page bundle gives.
    pub fn add_badges(&mut self, badges: BTreeMap<String, Vec<String>>) {
        self.badges.extend(badges);
    }

    /// The badge items an entity or property carries, in drawing order.
    #[must_use]
    pub fn badges(&self, id: &str) -> &[String] {
        self.badges.get(id).map_or(&[], Vec::as_slice)
    }

    /// Adds the data types the page bundle gives for the properties whose snaks do not
    /// say theirs.
    pub fn add_datatypes(&mut self, datatypes: BTreeMap<String, String>) {
        self.datatypes.extend(datatypes);
    }

    /// Adds the page's own entity, which a statement may name (an item that is an
    /// instance of itself), so it shows with its label rather than its ID.
    pub fn add_self(&mut self, entity: &Entity, chain: &[String]) {
        if let Some((lang, text)) = chain
            .iter()
            .find_map(|l| entity.labels.get(l).map(|t| (l.clone(), t.clone())))
        {
            self.labels
                .insert(entity.id.as_str().to_string(), (text, lang));
            self.fetched.remove(entity.id.as_str());
        }
    }

    /// A remote page's title, where that is the label the page has for it (0110 A11): one
    /// fetched from its site, which the site's name goes before. `None` for a stored
    /// label, shown as its editor wrote it.
    #[must_use]
    pub fn fetched_title(&self, id: &str) -> Option<(&str, &str)> {
        self.fetched.contains(id).then(|| self.label(id)).flatten()
    }

    /// An entity's label and its language.
    #[must_use]
    pub fn label(&self, id: &str) -> Option<(&str, &str)> {
        self.labels.get(id).map(|(t, l)| (t.as_str(), l.as_str()))
    }

    /// A property's data type.
    #[must_use]
    pub fn datatype(&self, id: &str) -> Option<&str> {
        self.datatypes.get(id).map(String::as_str)
    }
}

/// What the views render from.
pub struct Render<'a> {
    /// The interface messages.
    pub m: &'a Messages,
    /// The site.
    pub site: &'a SiteInfo,
    /// Labels and data types of what the entity refers to.
    pub lookup: &'a Lookup,
    /// The entity.
    pub entity: &'a Entity,
    /// Where it comes from, if the API said.
    pub provenance: Option<&'a Provenance>,
    /// The role map shape detection reads (0003 §7).
    pub roles: &'a Roles,
    /// Whether the viewer may edit here: signed in, editing offered, and a local entity
    /// (a mirrored one is corrected through overrides, which come later, 0003 §8).
    pub editable: bool,
    /// The references a tab cites, numbered once each across its groups (0003 §5).
    pub notes: Endnotes,
}

/// The role map, as the API reports it (`triplespace.roles`; 06 §1.4): the properties the
/// wiki binds to each role of the statement UI, with Wikidata's in their mirrored form
/// (`WDP585`). The site keeps no copy of its own, so where the API reports none, as a
/// stock Wikibase does, groups take the shapes that need no role (Table, Chips, List). A
/// role the statement UI does not use (06 §1.2) is passed over.
#[must_use]
pub fn site_roles(site: &SiteInfo) -> Roles {
    let mut roles = Roles::empty();
    for (name, properties) in &site.roles {
        if let Some(role) = Role::parse(name) {
            for p in properties {
                roles.add(role, p);
            }
        }
    }
    roles
}

/// The IDs a page needs labels for: properties and entity values in statements,
/// qualifiers and references, units and globes, and sitelink badges.
fn referenced(entity: &Entity, site: &SiteInfo) -> Vec<String> {
    let mut ids = BTreeSet::new();
    let snak = |s: &Snak, ids: &mut BTreeSet<String>| {
        ids.insert(s.property.as_str().to_string());
        if let SnakKind::Value(v) = &s.kind {
            match v {
                DataValue::EntityId(e) => {
                    ids.insert(e.id.as_str().to_string());
                }
                DataValue::Quantity(q) if q.unit != "1" => {
                    if let Some(id) = unit_id(&q.unit, site) {
                        ids.insert(id);
                    }
                }
                DataValue::GlobeCoordinate(g) => {
                    if let Some(id) = unit_id(&g.globe, site) {
                        ids.insert(id);
                    }
                }
                _ => {}
            }
        }
    };
    for st in entity.all_statements() {
        for s in st.snaks() {
            snak(s, &mut ids);
        }
    }
    for link in entity.sitelinks.values() {
        for b in &link.badges {
            ids.insert(b.as_str().to_string());
        }
    }
    ids.remove(entity.id.as_str());
    ids.into_iter().collect()
}

/// The properties whose values on a page are external identifiers, by the data type a snak
/// says or the page bundle gives: those whose formatter URL the page needs.
fn identifier_properties(entity: &Entity, datatypes: &BTreeMap<String, String>) -> Vec<String> {
    let mut out = BTreeSet::new();
    for s in entity.all_statements().flat_map(Statement::snaks) {
        let p = s.property.as_str();
        let datatype = s.datatype.as_ref().map(DataType::id);
        if datatype.or_else(|| datatypes.get(p).map(String::as_str)) == Some("external-id") {
            out.insert(p.to_string());
        }
    }
    out.into_iter().collect()
}

/// The tab a request asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TabName {
    Statements,
    Identifiers,
    Sitelinks,
    Labels,
    History,
}

impl TabName {
    /// `?tab=` picks a tab; `?action=history` is the History tab, MediaWiki's address for
    /// a history.
    fn of(query: &BTreeMap<String, String>) -> Self {
        if query.get("action").is_some_and(|a| a == "history") {
            return Self::History;
        }
        match query.get("tab").map(String::as_str) {
            Some("identifiers") => Self::Identifiers,
            Some("sitelinks") => Self::Sitelinks,
            Some("labels") => Self::Labels,
            _ => Self::Statements,
        }
    }
}

fn tabs(m: &Messages, title: &str, current: TabName, items: bool, history: bool) -> Vec<Tab> {
    let base = format!("/wiki/{}", title_url(title));
    // The Statements tab is the entity's reading, so its key is MediaWiki's `view`.
    let tab = |name: TabName, id: &str, key: &str, href: String| {
        Tab::new(m, id, key, href).current(name == current)
    };
    let mut v = vec![
        tab(
            TabName::Statements,
            "view",
            "ts-tab-statements",
            base.clone(),
        ),
        tab(
            TabName::Identifiers,
            "identifiers",
            "ts-tab-identifiers",
            format!("{base}?tab=identifiers"),
        ),
    ];
    // Only items have sitelinks (wikibase-compat §3.1).
    if items {
        v.push(tab(
            TabName::Sitelinks,
            "sitelinks",
            "ts-tab-sitelinks",
            format!("{base}?tab=sitelinks"),
        ));
    }
    v.push(tab(
        TabName::Labels,
        "labels",
        "ts-tab-labels",
        format!("{base}?tab=labels"),
    ));
    // History joins when the API serves it and the site has built it (Feature::History).
    if history {
        v.push(tab(
            TabName::History,
            "history",
            "ts-tab-history",
            format!("{base}?action=history"),
        ));
    }
    // Links here and Discussion close the row, as on a document page (19 §1.3). An
    // entity's title is canonical (`Item:Q42`), so no site name is needed for its talk.
    v.push(crate::document::links_here_tab(m, title));
    if let Some(talk) =
        crate::document::talk_tab(m, &triplespace_client::SiteInfo::default(), title)
    {
        v.push(talk);
    }
    v
}

/// The overflow menu (19 §1.3): **Protect…** and **Delete…** for their holders.
fn actions(m: &Messages, title: &str, offered: ModerationTabs) -> Vec<Item> {
    let base = format!("/wiki/{}", title_url(title));
    let mut v = Vec::new();
    if offered.protect {
        v.push(
            Item::new(
                m,
                "protect",
                "ts-action-protect",
                format!("{base}?action=protect"),
            )
            .needs("protect"),
        );
    }
    if offered.rollback {
        v.push(
            Item::new(
                m,
                "rollback",
                "ts-action-rollback",
                format!("{base}?action=rollback"),
            )
            .needs("rollback"),
        );
    }
    if offered.delete {
        v.push(
            Item::new(
                m,
                "delete",
                "ts-action-delete",
                format!("{base}?action=delete"),
            )
            .needs("delete"),
        );
    }
    v
}

/// A not-found page for an entity title: the frame, a 404, and the API's reason where it
/// gave one.
fn missing(cx: &Context, headers: &HeaderMap, title: &str) -> Response {
    let title = title.to_string();
    pages::respond(cx, headers, StatusCode::NOT_FOUND, move |m| Page {
        returnto: Some(title.clone()),
        body: cx.message(
            MessageKind::Warning,
            &m.with("ts-entity-missing", &[&title]),
        ),
        title,
        ..Page::default()
    })
}

/// Serves an entity title: the page with a tab, or with `action=render` a region.
#[allow(clippy::too_many_lines)]
pub async fn serve(
    site: &Site,
    headers: &HeaderMap,
    peer: Peer,
    title: String,
    query: &BTreeMap<String, String>,
) -> Response {
    let incoming = pages::incoming(headers, peer);
    let client = site.client();
    // The page bundle: the entity and its provenance in one call (19 §5.1 rule 5).
    // The star is drawn for the entity's own title, which the address names unless it
    // is an alias: its facts come with the session.
    let (cx, fetched) = tokio::join!(
        pages::context_watching(site, &incoming, query, Some(&title)),
        client.page_bundle(&incoming, &title),
    );
    let mut cx = match cx {
        Ok(cx) => cx,
        Err(r) => return r,
    };
    let render = query.get("action").is_some_and(|a| a == "render");
    let fetched = match fetched {
        Ok(f) => f,
        Err(ClientError::Api { code, .. })
            if code == "invalid-entity-id" || code == "no-such-entity" =>
        {
            return if render {
                pages::fragment(&cx, headers, StatusCode::NOT_FOUND, String::new)
            } else {
                missing(&cx, headers, &title)
            };
        }
        Err(e) => return pages::api_failed(&cx, headers, &e),
    };
    cx.inputs.push(fetched.cache.clone());
    let Some(bundle) = fetched.value else {
        if render {
            return pages::fragment(&cx, headers, StatusCode::NOT_FOUND, String::new);
        }
        // A deleted entity shows its deletion (19 §6.3) before it is a 404.
        if let Some(r) =
            crate::moderation::deleted(site, &mut cx, headers, &incoming, &title, None).await
        {
            return r;
        }
        return missing(&cx, headers, &title);
    };
    let mut visibility = bundle.visibility;
    let mut datatypes = bundle.datatypes;
    let mut badges = bundle.badges;
    let redirected_from = bundle.redirected_from;
    let mut provenance = bundle.provenance;
    let parsed = match Entity::from_value(bundle.entity) {
        Ok(p) => p,
        Err(e) => {
            return pages::api_failed(
                &cx,
                headers,
                &ClientError::Unexpected(format!("the entity's JSON: {e}")),
            );
        }
    };
    let mut entity = parsed.entity;
    // The API answers an alias with the entity it stands for: an item merged into another
    // (04 §4.1), or a key-mapped provider's own ID (`Item:XDQ9`; 05 §4.1). The page lives
    // at that entity's own title.
    let own = page_title(entity.id.as_str(), entity.entity_type.name());
    let mut merged_away = false;
    if let Some(from) = redirected_from
        && own != title
    {
        // The revisions of a merged item are its own, and are read where they were made
        // (0004 A30). A key-mapped provider's ID has none: they are the keyed entity's.
        let past = TabName::of(query) == TabName::History || diff::Ask::of(query).is_some();
        let merged = EntityId::parse(&from)
            .ok()
            .filter(|_| entity.id.keyed_parts().is_none());
        match merged {
            Some(from) if past && !render && cx.features.has(Feature::History) => {
                entity = Entity::new(from, entity.entity_type);
                visibility = None;
                datatypes.clear();
                badges.clear();
                provenance = None;
                merged_away = true;
            }
            _ => return pages::redirect_to_with(&cx, &own, query),
        }
    }
    // A diff, a comparison or an old revision (19 §3.7–3.8): MediaWiki's `diff=` and
    // `oldid=` on the entity's title.
    if !render
        && cx.features.has(Feature::History)
        && let Some(ask) = diff::Ask::of(query)
    {
        return diff::serve(
            site,
            cx,
            &incoming,
            headers,
            &entity,
            provenance.as_ref(),
            &ask,
            query,
        )
        .await;
    }
    let chain = cx.m.term_chain();
    let mut ids = referenced(&entity, &cx.site);
    // A remote page's own title, for its heading, where it has no label of its own
    // (0110 A11).
    if remote::url(entity.id.as_str()).is_some()
        && !ids.iter().any(|i| i == entity.id.as_str())
        && !chain.iter().any(|l| entity.labels.contains_key(l))
    {
        ids.push(entity.id.as_str().to_string());
    }
    // A badge's item: named by its label unless the registry gives it a message, and
    // described in its tooltip (06 §6.1; 19 §1.6). The sitelinks' stored badges too.
    let mut describe: Vec<String> = Vec::new();
    let stored = entity
        .sitelinks
        .values()
        .flat_map(|l| l.badges.iter().map(|b| b.as_str().to_string()));
    for item in badges.values().flatten().cloned().chain(stored) {
        let named = EntityId::parse(&item).ok().is_some_and(|id| {
            BadgeRegistry::default_registry()
                .get(&id)
                .is_some_and(|b| b.message.is_some())
        });
        if !named && !describe.contains(&item) {
            describe.push(item.clone());
        }
        if !ids.contains(&item) {
            ids.push(item);
        }
    }
    let formatters = identifier_properties(&entity, &datatypes);
    for p in &formatters {
        if !ids.contains(p) {
            ids.push(p.clone());
        }
    }
    let mut lookup = if ids.is_empty() {
        Lookup::default()
    } else {
        // Every label the page shows, in one call for up to a thousand entities
        // (19 §5.1 rule 5), with the badges' descriptions and the formatter URLs.
        match client
            .terms(&incoming, &ids, &chain, &describe, &formatters)
            .await
        {
            Ok(f) => {
                cx.inputs.push(f.cache);
                let mut lookup = Lookup::from_labels(f.value.labels);
                lookup.add_formatters(f.value.formatters);
                lookup.add_descriptions(
                    f.value
                        .descriptions
                        .into_iter()
                        .map(|(k, l)| (k, l.value))
                        .collect(),
                );
                lookup
            }
            Err(e) => {
                eprintln!("triplespace-ui: labels for {title}: {e}");
                cx.inputs.push(CacheInfo::default());
                Lookup::default()
            }
        }
    };
    lookup.add_self(&entity, &chain);
    lookup.add_datatypes(datatypes);
    lookup.add_badges(badges);
    let history_tab =
        !render && TabName::of(query) == TabName::History && cx.features.has(Feature::History);
    let history = if history_tab {
        let ask = history::Ask::of(query);
        match client
            .history(&incoming, entity.id.as_str(), &ask.query(cx.m.lang()))
            .await
        {
            Ok(f) => {
                cx.inputs.push(f.cache);
                f.value.map(|page| (ask, page))
            }
            Err(e) => return pages::api_failed(&cx, headers, &e),
        }
    } else {
        None
    };
    let roles = site_roles(&cx.site);
    // A mirrored entity is edited too: the editor corrects or replaces what a mirror owns
    // (19 §4.7).
    let editable = cx.user.is_some() && cx.features.has(Feature::Edit) && !merged_away;
    let r = Render {
        m: &cx.m,
        site: &cx.site,
        lookup: &lookup,
        entity: &entity,
        provenance: provenance.as_ref(),
        roles: &roles,
        editable,
        notes: Endnotes::default(),
    };
    if render {
        region(&r, &cx, headers, query)
    } else {
        let watch = triplespace_ui_kit::watch::control(
            site,
            &cx,
            &incoming,
            &page_title(entity.id.as_str(), entity.entity_type.name()),
        )
        .await;
        page(
            &r,
            &cx,
            headers,
            query,
            history.as_ref(),
            visibility.as_ref(),
            watch,
        )
    }
}

/// A part of the entity page the skin draws (19 §5.10): a template of `entity/` and the
/// model it takes.
pub(super) enum Part {
    Statements,
    Identifiers,
    Terms,
    Sitelinks,
    Labels,
    Identity(Option<model::Restricted>),
    GroupAlone(String),
    FullView(full::Ask),
}

/// What each template of `entity/` takes.
#[derive(serde::Serialize)]
#[serde(untagged)]
#[allow(clippy::large_enum_variant)]
enum Ctx {
    Statements {
        heading: String,
        tab: model::StatementsTab,
    },
    Identifiers {
        tab: model::IdentifiersTab,
    },
    Terms {
        terms: model::Terms,
    },
    Sitelinks {
        sitelinks: model::SitelinksModel,
    },
    Labels {
        table: triplespace_ui_kit::codex::TableModel,
    },
    Identity {
        identity: model::Identity,
    },
    Group {
        group: model::GroupModel,
    },
    FullView {
        view: full::FullView,
    },
}

/// Draws a part of the page through the skin ([`Context::draw`]; group 3 switched on
/// 2026-10-30).
pub(super) fn draw(r: &Render<'_>, cx: &Context, part: &Part) -> String {
    let (template, model) = match part {
        Part::Statements => {
            let tab = r.statements_tab_model();
            (
                "entity/statements.html",
                Ctx::Statements {
                    heading: tab.heading.clone(),
                    tab,
                },
            )
        }
        Part::Identifiers => (
            "entity/identifiers.html",
            Ctx::Identifiers {
                tab: r.identifiers_model(),
            },
        ),
        Part::Terms => (
            "entity/terms.html",
            Ctx::Terms {
                terms: r.terms_model(),
            },
        ),
        Part::Sitelinks => (
            "entity/sitelinks.html",
            Ctx::Sitelinks {
                sitelinks: r.sitelinks_model(),
            },
        ),
        Part::Labels => (
            "entity/labels.html",
            Ctx::Labels {
                table: r.labels_model(),
            },
        ),
        Part::Identity(restricted) => (
            "entity/identity.html",
            Ctx::Identity {
                identity: r.identity_model(restricted.clone()),
            },
        ),
        Part::GroupAlone(p) => (
            "entity/group.html",
            Ctx::Group {
                group: r.group_alone_model(p),
            },
        ),
        Part::FullView(ask) => (
            "entity/full.html",
            Ctx::FullView {
                view: r.full_view_model(ask),
            },
        ),
    };
    cx.draw(template, model)
}

/// `action=render`: one region, or the Statements tab without the frame (0057 §8).
fn region(
    r: &Render<'_>,
    cx: &Context,
    headers: &HeaderMap,
    query: &BTreeMap<String, String>,
) -> Response {
    if cx.build_skewed(headers) {
        return pages::build_skew();
    }
    let part = match query.get("region").map(String::as_str) {
        None | Some("statements") => Part::Statements,
        Some("terms") => Part::Terms,
        Some("identifiers") => Part::Identifiers,
        Some("sitelinks") => Part::Sitelinks,
        Some(region) => match region.strip_prefix("statements/") {
            Some(p) if EntityId::parse(p).is_ok() => Part::GroupAlone(p.to_string()),
            _ => return pages::unknown_region(region),
        },
    };
    let html = draw(r, cx, &part);
    pages::fragment(cx, headers, StatusCode::OK, move || html)
}

/// The data the editing components start from (0034 §4): a JSON block beside the
/// content, which the browser reads only when it has script. `</` is escaped so the
/// block cannot end early.
fn edit_data(r: &Render<'_>, cx: &Context, title: &str) -> String {
    // What the editor calls each graph a value may come from: a mirror's provider by its
    // name.
    let sources: BTreeMap<String, &str> = cx
        .site
        .providers
        .iter()
        .map(|p| (format!("mirror/{}", p.slug), p.name.as_str()))
        .collect();
    let data = serde_json::json!({
        "id": r.entity.id.as_str(),
        "type": r.entity.entity_type.name(),
        "title": title,
        "lang": cx.m.lang(),
        "dir": cx.m.dir(),
        "build": cx.build_id(),
        "conceptBase": cx.site.concept_base,
        "roles": cx.site.roles,
        "sources": sources,
        "messages": cx.m.with_prefix("ts-edit-"),
    });
    format!(
        "<script type=\"application/json\" id=\"ts-edit-data\">{}</script>",
        data.to_string().replace("</", "<\\/")
    )
}

/// The page in the frame, with the tab the request asks for.
fn page(
    r: &Render<'_>,
    cx: &Context,
    headers: &HeaderMap,
    query: &BTreeMap<String, String>,
    history: Option<&(history::Ask, triplespace_client::ActivityPage)>,
    visibility: Option<&triplespace_client::Visibility>,
    watch: Option<triplespace_ui_kit::frame::WatchControl>,
) -> Response {
    let entity = r.entity;
    let canonical_title = page_title(entity.id.as_str(), entity.entity_type.name());
    let has_history = cx.features.has(Feature::History);
    let tab = match TabName::of(query) {
        // The address of a feature the site does not offer shows the statements.
        TabName::History if !has_history => TabName::Statements,
        t => t,
    };
    // `?property=` on the Statements tab is one group's full view (19 §4.3).
    let full_view = (tab == TabName::Statements)
        .then(|| full::Ask::of(query))
        .flatten();
    let mut body = match tab {
        TabName::Statements if full_view.is_some() => draw(
            r,
            cx,
            &Part::FullView(full_view.clone().expect("checked above")),
        ),
        // The Protect form is its own page (`action=protect`, `moderation`); the entity
        // page never shows it as current.
        TabName::Statements => draw(r, cx, &Part::Statements),
        TabName::Identifiers => draw(r, cx, &Part::Identifiers),
        TabName::Sitelinks => draw(r, cx, &Part::Sitelinks),
        TabName::Labels => draw(r, cx, &Part::Labels),
        TabName::History => match history {
            Some((ask, page)) => history::body(
                cx,
                &canonical_title,
                ask,
                Some(entity.id.as_str()),
                r.provenance,
                page,
            ),
            None => cx.message(MessageKind::Warning, &cx.m.get("ts-history-none")),
        },
    };
    if r.editable && full_view.is_none() {
        body.push_str(&edit_data(r, cx, &canonical_title));
    }
    let title_lang = r
        .label()
        .map(|(_, l)| l.to_string())
        .filter(|l| l != cx.m.lang());
    let tabs = tabs(
        &cx.m,
        &canonical_title,
        tab,
        entity.entity_type.name() == "item",
        has_history,
    );
    let actions = actions(&cx.m, &canonical_title, cx.moderation_tabs());
    let tools = crate::document::tools(&cx.m, &canonical_title, true);
    let action = (tab == TabName::History).then_some("history");
    let restricted = visibility.map(|v| model::Restricted {
        tip: triplespace_ui_kit::frame::restricted_tip(&cx.m, &v.groups, &v.sets),
        text: cx.m.get("ts-restricted"),
    });
    let (display, identity, terms, doc_title) = (
        r.display_title(),
        draw(r, cx, &Part::Identity(restricted)),
        draw(r, cx, &Part::Terms),
        r.document_title(),
    );
    pages::respond(cx, headers, StatusCode::OK, move |_| Page {
        title: display,
        title_lang,
        doc_title: Some(doc_title),
        returnto: Some(canonical_title),
        identity_html: Some(identity),
        subtitle_html: Some(terms),
        tabs,
        actions,
        tools,
        action,
        body,
        watch,
        ..Page::default()
    })
}

/// Timing of the entity page's parts, for the skin migration's budget: run by the
/// `profile_entity_rendering` test. Prints to stderr.
#[doc(hidden)]
pub fn profile(r: &Render<'_>, skin: &triplespace_ui_kit::skin::Skin, rounds: u32) {
    use std::time::Instant;
    let time = |f: &dyn Fn()| {
        let t = Instant::now();
        for _ in 0..rounds {
            f();
        }
        t.elapsed().as_micros() / u128::from(rounds)
    };
    let model = time(&|| {
        let _ = r.statements_tab_model();
    });
    let tab = r.statements_tab_model();
    let convert = time(&|| {
        let _ = minijinja::value::Value::from(minijinja::value::Serde(&tab));
    });
    let render = time(&|| {
        let _ = skin.render(
            "entity/statements.html",
            r.m,
            Ctx::Statements {
                heading: tab.heading.clone(),
                tab: tab.clone(),
            },
        );
    });
    eprintln!(
        "statements tab: model {model} us; serde->Value {convert} us; clone+convert+render {render} us"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use triplespace_client::{ProviderInfo, ProviderType};

    fn site() -> SiteInfo {
        SiteInfo {
            concept_base: "https://librarybase.org/entity/".into(),
            providers: vec![ProviderInfo {
                code: "WD".into(),
                slug: "wikidata".into(),
                name: "Wikidata".into(),
                types: vec![ProviderType {
                    code: "Q".into(),
                    entity_type: "item".into(),
                    iri: "http://www.wikidata.org/entity/{upstream_id}".into(),
                    upstream_prefix: "Q".into(),
                    namespace: Some("Item".into()),
                }],
                chip: None,
            }],
            ..SiteInfo::default()
        }
    }

    /// 06 §1.4: the role map is the one the API reports. A role of the statement UI takes
    /// its properties from it, local and mirrored alike; a role bound for something else
    /// is passed over; and a site told of no roles has none, whatever providers it has.
    #[test]
    fn the_role_map_is_the_one_siteinfo_reports() {
        let mut s = site();
        assert!(
            !site_roles(&s).is("WDP585", Role::TimePoint),
            "a Wikidata provider alone maps nothing: the site keeps no copy"
        );
        s.roles
            .insert("time-point".into(), vec!["P12".into(), "WDP585".into()]);
        s.roles.insert("key-scheme".into(), vec!["P17".into()]);
        let roles = site_roles(&s);
        assert!(roles.is("P12", Role::TimePoint));
        assert!(roles.is("WDP585", Role::TimePoint));
        assert!(!roles.is("WDP580", Role::TimeStart));
        assert_eq!(roles.of("P17").count(), 0);
    }

    /// 0110 A11; 0012 A97: a fetched label is a remote page's title, which the site's name
    /// goes before; a stored label is shown as written, and the page's own stored label
    /// takes a fetched one's place.
    #[test]
    fn a_fetched_title_is_told_from_a_stored_label() {
        use triplespace_client::entity::Label;
        let label = |value: &str, origin: &str| Label {
            language: "en".into(),
            value: value.into(),
            origin: origin.into(),
        };
        let page = "remote:wikimedia:enwiki-p148809";
        let mut labels = BTreeMap::new();
        labels.insert(page.to_string(), label("Judith Butler", "fetched"));
        labels.insert("Q6".to_string(), label("house", "stored"));
        let mut lookup = Lookup::from_labels(labels);
        assert_eq!(lookup.fetched_title(page), Some(("Judith Butler", "en")));
        assert_eq!(lookup.fetched_title("Q6"), None);
        assert_eq!(lookup.label("Q6"), Some(("house", "en")));
        let m = Messages::for_language("en");
        assert_eq!(
            lookup
                .fetched_title(page)
                .and_then(|(t, _)| remote::titled_label(&m, page, t))
                .as_deref(),
            Some("en.wikipedia.org: Judith Butler")
        );
        // The entity's own stored label wins over the title fetched for it.
        let mut entity = Entity::new(
            EntityId::parse(page).unwrap(),
            scatter_wikibase_model::entity::EntityType::Remote,
        );
        entity.labels.insert("en".into(), "Butler's article".into());
        lookup.add_self(&entity, &["en".to_string()]);
        assert_eq!(lookup.fetched_title(page), None);
        assert_eq!(lookup.label(page), Some(("Butler's article", "en")));
    }

    #[test]
    fn titles_and_links() {
        assert!(is_entity_title("Item:Q6"));
        assert!(is_entity_title("Domain:wikipedia.org"));
        assert!(!is_entity_title("Item:"));
        assert!(!is_entity_title("Main Page"));
        assert_eq!(page_title("P12", "property"), "Property:P12");
        assert_eq!(page_title("WDQ65", "item"), "Item:WDQ65");
        assert_eq!(
            page_title("domain:wikipedia.org", "domain"),
            "Domain:wikipedia.org"
        );
        assert_eq!(entity_href("Q6", "item"), "/wiki/Item:Q6");
        assert_eq!(entity_type_of("WDP31"), "property");
        assert_eq!(entity_type_of("domain:x.org"), "domain");
    }

    #[test]
    fn units_resolve_to_local_and_foreign_ids() {
        let s = site();
        assert_eq!(
            unit_id("https://librarybase.org/entity/Q9", &s).as_deref(),
            Some("Q9")
        );
        assert_eq!(
            unit_id("http://www.wikidata.org/entity/Q11573", &s).as_deref(),
            Some("WDQ11573")
        );
        assert_eq!(unit_id("http://example.org/unit/metre", &s), None);
    }

    #[test]
    fn labels_follow_the_chain() {
        let found: BTreeMap<String, Value> = [(
            "Q1".to_string(),
            serde_json::json!({"labels": {"en": {"value": "one"}, "mul": {"value": "uno"}}, "datatype": "string"}),
        )]
        .into();
        let l = Lookup::from_entities(&found, &["de".into(), "mul".into(), "en".into()]);
        assert_eq!(l.label("Q1"), Some(("uno", "mul")));
        assert_eq!(l.datatype("Q1"), Some("string"));
    }
}
