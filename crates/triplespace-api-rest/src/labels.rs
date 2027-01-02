//! `GET /labels?ids=&language=`, bulk labels (0012 A70; 19 §5.1): for up to 1,000 entity
//! and property IDs, each one's label in a language chain and nothing else, so that an
//! entity page names everything it links to in one call.
//!
//! ```json
//! { "language": ["de", "mul", "en"],
//!   "labels": { "Q6": {"language": "de", "value": "Haus", "origin": "stored"},
//!               "P31": {"language": "en", "value": "instance of", "origin": "stored"} } }
//! ```
//!
//! - `ids` are separated by `|`, in any form the Action API accepts, and the answer is
//!   keyed by each ID as it was given. An ID with no label in the chain, or that names
//!   no entity, is left out.
//! - `language` is the chain, most wanted first, separated by `|`: `de|mul|en`. The route
//!   applies no fallbacks of its own, so the response is a function of the two
//!   parameters.
//! - Each ID is resolved through its identity cluster (0004 §4): where the entity has no
//!   label in a language, the cluster's canonical member's is taken, then another
//!   member's.
//! - `describe`, optional, names up to 50 IDs whose descriptions are wanted too, in the
//!   same chain, read from each entity's record: `descriptions` in the answer, keyed as
//!   `labels` is. A badge's tooltip is its item's description (19 §1.6).
//! - `formatters`, optional, names up to 1,000 properties whose formatter URLs are wanted:
//!   `formatters` in the answer, keyed as `labels` is, `{"WDP214": "https://viaf.org/viaf/$1"}`,
//!   which a statement's external identifiers link by (06 §1.2; 0003 A28). A property with
//!   none is left out.
//! - **The public form only.** The labels are those anyone may read: an entity under a
//!   `read` restriction, a deleted one, and every entity of a private wiki is left out,
//!   whoever asks. The response is therefore cacheable by its URL and not by viewer.
//! - Labels come from `view.term` (03 §5). A mirrored entity has rows there in the
//!   instance's term languages only; where the chain asks for another language first,
//!   the entity's record is read for it, as `wbgetentities` reads it.
//! - A keyed entity's derived label (0009 §5) stands in for a `mul` label it lacks.
//! - A remote page or revision (`remote:wikimedia:enwiki-p12`) with no label in the chain
//!   takes its page's title, read from its site and cached the same way (0110 A11). The
//!   title is in the site's language, whatever the chain: `language` says which.
//! - Each label says where it comes from, in `origin` (0012 A97): `stored`, a term written
//!   in a revision; `derived`, computed from the entity's key; `fetched`, read from the
//!   entity's home site and cached.
//! - A foreign or source entity the instance does not hold takes its label from the label
//!   cache (0070 §4, A13; [`triplespace_api_ingest::labels`]), which asks the provider's
//!   or source's wiki on a miss; what the wiki does not answer in time is left out.

use std::collections::{BTreeMap, BTreeSet};

use axum::extract::{Extension, RawQuery, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::Response;
use scatter_wikibase_ids::IdForm;
use scatter_wikibase_model::entity::{Entity, EntityType};
use scatter_wikibase_model::id::EntityId;
use serde_json::{Map, Value, json};
use triplespace_api_action::auth::{Caller, bearer};
use triplespace_api_action::forwarded::Origin;
use triplespace_api_action::http_cache::{self, Keep, TenantWide};
use triplespace_api_action::modules::entities::parse_id;
use triplespace_api_action::{App, entity_json, tenant};
use triplespace_projections::acl_read::{self, Hidden};
use triplespace_projections::entities::SHARED_TERM_LANGUAGES;
use triplespace_projections::read;

use crate::entity_route::{error, internal};
use scatter_wikibase_ids::TriplespaceId as _;

/// The most IDs one call takes.
pub const MAX_IDS: usize = 1000;

/// The most languages a chain holds.
pub const MAX_LANGUAGES: usize = 24;

/// The parameters of a request: `ids` and `language`, each a `|`-separated list.
fn params(query: Option<&str>) -> (Vec<String>, Vec<String>) {
    let (mut ids, mut languages) = (Vec::new(), Vec::new());
    for (k, v) in url::form_urlencoded::parse(query.unwrap_or_default().as_bytes()) {
        let into = match k.as_ref() {
            "ids" => &mut ids,
            "language" => &mut languages,
            _ => continue,
        };
        for part in v.split('|').map(str::trim).filter(|p| !p.is_empty()) {
            if !into.iter().any(|x| x == part) {
                into.push(part.to_string());
            }
        }
    }
    (ids, languages)
}

/// The most IDs `describe` takes.
pub const MAX_DESCRIBED: usize = 50;

/// `describe`, the IDs whose descriptions are wanted too, `|`-separated, each once.
fn list_param(query: Option<&str>, name: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for (k, v) in url::form_urlencoded::parse(query.unwrap_or_default().as_bytes()) {
        if k == name {
            for part in v.split('|').map(str::trim).filter(|p| !p.is_empty()) {
                if !out.iter().any(|x| x == part) {
                    out.push(part.to_string());
                }
            }
        }
    }
    out
}

/// Whether a string is shaped as a language code: letters, digits and hyphens.
fn language_code(s: &str) -> bool {
    !s.is_empty() && s.len() <= 42 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// Where a label comes from (0012 A97): what tells a label an editor wrote from one the
/// instance worked out or read elsewhere.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LabelOrigin {
    /// A term the instance holds, written in a revision.
    Stored,
    /// Computed from the entity's own key (0009 §5).
    Derived,
    /// Read from the entity's home site and cached: a provider's label (0070 §4), a remote
    /// page's title (0110 A11).
    Fetched,
}

impl LabelOrigin {
    fn name(self) -> &'static str {
        match self {
            Self::Stored => "stored",
            Self::Derived => "derived",
            Self::Fetched => "fetched",
        }
    }
}

/// A label and where it stands in the chain.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Label {
    /// The position of its language in the chain; the chain's length for a label in a
    /// language of its own, after every label in the chain.
    at: usize,
    text: String,
    origin: LabelOrigin,
    /// The language of a label that is in none of the chain's: a remote page's title, in
    /// its site's (0110 A11). `und` where the site names none.
    language: Option<String>,
}

impl Label {
    fn json(&self, chain: &[String]) -> Value {
        let language = self
            .language
            .as_deref()
            .or_else(|| chain.get(self.at).map(String::as_str))
            .unwrap_or("und");
        json!({"language": language, "value": self.text, "origin": self.origin.name()})
    }
}

/// The better of a label found and a candidate: the earlier in the chain; a tie keeps
/// what was found.
fn better(found: Option<Label>, candidate: Option<Label>) -> Option<Label> {
    match (found, candidate) {
        (Some(f), Some(c)) if c.at < f.at => Some(c),
        (Some(f), _) => Some(f),
        (None, c) => c,
    }
}

/// The first label along the chain among an entity's, as having `origin`.
fn along(
    labels: &BTreeMap<String, String>,
    chain: &[String],
    origin: LabelOrigin,
) -> Option<Label> {
    chain.iter().enumerate().find_map(|(at, l)| {
        labels.get(l).map(|text| Label {
            at,
            text: text.clone(),
            origin,
            language: None,
        })
    })
}

/// A keyed entity's derived label (0009 §5), as the `mul` label of the chain.
fn derived(id: &EntityId, chain: &[String]) -> Option<Label> {
    let (t, _) = id.keyed_parts()?;
    let mut entity = Entity::new(id.clone(), EntityType::parse(t));
    entity_json::add_derived_terms(&mut entity);
    along(&entity.labels, chain, LabelOrigin::Derived)
}

/// A remote page's title as a label (0110 A11): fetched, and in its site's language, which
/// need not be in the chain, since a title is a name and not a translation.
fn title_label(title: &triplespace_api_ingest::labels::Title, chain: &[String]) -> Label {
    Label {
        at: chain.len(),
        text: title.title.clone(),
        origin: LabelOrigin::Fetched,
        language: Some(title.language.clone().unwrap_or_else(|| "und".into())),
    }
}

/// One row of the lookup: an ID asked for that the instance holds.
struct Row {
    id: String,
    /// Whether the row serving it is the shared one, a mirrored entity's.
    shared: bool,
    /// How it is held: its type and every graph that holds a record of it.
    held: acl_read::Held,
    label: Option<Label>,
}

/// The labels of the entities held, from `view.term`: the tenant's own row over the
/// shared one, the entity's own label over its cluster's.
async fn lookup(
    client: &tokio_postgres::Client,
    tenant: &str,
    ids: &[String],
    chain: &[String],
) -> Result<Vec<Row>, tokio_postgres::Error> {
    let rows =
        triplespace_projections::queries::entities::labelled(client, tenant, ids, chain).await?;
    Ok(rows
        .into_iter()
        .map(|r| {
            let label = r.label.and_then(|(lang, text)| {
                chain.iter().position(|l| *l == lang).map(|at| Label {
                    at,
                    text,
                    origin: LabelOrigin::Stored,
                    language: None,
                })
            });
            Row {
                id: r.id,
                shared: r.shared,
                held: acl_read::Held::stored(r.entity_type, r.graphs, r.former),
                label,
            }
        })
        .collect())
}

/// The languages a mirrored entity's labels are held in `view.term` for (05 §5.8).
async fn shared_languages(
    client: &tokio_postgres::Client,
) -> Result<BTreeSet<String>, tokio_postgres::Error> {
    let rows = client
        .query(
            &format!("WITH {SHARED_TERM_LANGUAGES} SELECT lang FROM shared_term_languages"),
            &[],
        )
        .await?;
    Ok(rows.iter().filter_map(|r| r.get(0)).collect())
}

/// The response body.
fn body(chain: &[String], labels: &BTreeMap<String, Label>) -> Value {
    let mut out = Map::new();
    for (id, l) in labels {
        out.insert(id.clone(), l.json(chain));
    }
    json!({"language": chain, "labels": out})
}

/// The formatter URLs of the properties `given` names, by the ID as given, of those anyone may
/// read.
async fn formatter_urls(
    app: &App,
    client: &tokio_postgres::Client,
    tenant: &str,
    registry: &scatter_providers::Registry,
    hidden: &Hidden,
    given: &[String],
) -> Result<BTreeMap<String, String>, String> {
    let asked: Vec<(&String, EntityId)> = given
        .iter()
        .filter_map(|g| {
            let id = parse_id(g).ok()?;
            Some((g, entity_json::canonical_in(id, registry)))
        })
        .collect();
    let ids: Vec<String> = asked.iter().map(|(_, id)| id.as_str().into()).collect();
    let readable: BTreeSet<String> =
        triplespace_projections::queries::entities::readable_among(client, tenant, hidden, &ids)
            .await
            .map_err(|e| e.to_string())?
            .into_iter()
            .collect();
    let properties: Vec<EntityId> = asked
        .iter()
        .filter(|(_, id)| readable.contains(id.as_str()))
        .map(|(_, id)| id.clone())
        .collect();
    let reader = app.l0().reader(client);
    let found =
        triplespace_api_action::formatters::of(app, client, &reader, tenant, &properties).await?;
    Ok(asked
        .into_iter()
        .filter_map(|(g, id)| Some((g.clone(), found.get(id.as_str())?.clone())))
        .collect())
}

/// The handler.
#[allow(clippy::too_many_lines)]
pub async fn handle(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    method: Method,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> Response {
    let bad = |code: &str, message: String| error(StatusCode::BAD_REQUEST, code, message);
    let (given, chain) = params(query.as_deref());
    let describe = list_param(query.as_deref(), "describe");
    let formatters = list_param(query.as_deref(), "formatters");
    if formatters.len() > MAX_IDS {
        return bad(
            "toomanyvalues",
            format!("`formatters` takes at most {MAX_IDS} IDs"),
        );
    }
    if describe.len() > MAX_DESCRIBED {
        return bad(
            "toomanyvalues",
            format!("`describe` takes at most {MAX_DESCRIBED} IDs"),
        );
    }
    if given.is_empty() {
        return bad(
            "param-missing",
            "`ids` names the entities, separated by `|`".into(),
        );
    }
    if given.len() > MAX_IDS {
        return bad(
            "toomanyvalues",
            format!(
                "`ids` takes at most {MAX_IDS} IDs, and {} were given",
                given.len()
            ),
        );
    }
    if chain.is_empty() {
        return bad(
            "param-missing",
            "`language` names the language chain, most wanted first, separated by `|`".into(),
        );
    }
    if chain.len() > MAX_LANGUAGES {
        return bad(
            "toomanyvalues",
            format!("`language` takes at most {MAX_LANGUAGES} languages"),
        );
    }
    if let Some(l) = chain.iter().find(|l| !language_code(l)) {
        return bad(
            "invalid-language",
            format!("\"{l}\" is not a language code"),
        );
    }
    let pooled = match triplespace_api_action::lease::get(app.pool()).await {
        Ok(c) => c,
        Err(e) => return internal(&e),
    };
    let client: &tokio_postgres::Client = &pooled;
    let tenant = match tenant::resolve(&app, client, &origin, &headers).await {
        Ok(Some(t)) => t,
        Ok(None) => {
            return error(
                StatusCode::MISDIRECTED_REQUEST,
                "misdirected",
                "not a tenant of this instance",
            );
        }
        Err(e) => return internal(&e),
    };
    let caller = match Caller::resolve(client, &tenant.slug, &headers).await {
        Ok(c) => c,
        Err(e) => return internal(&e.info),
    };
    if caller.require("read").is_err() {
        return error(
            StatusCode::FORBIDDEN,
            "permissiondenied",
            "reading needs the \"read\" right",
        );
    }
    let registry = match app.registry_for(client, &tenant.slug).await {
        Ok(r) => r,
        Err(e) => return internal(&e),
    };
    // Each ID as given, with the entity it names: a key-mapped provider's own item ID
    // stands for the keyed entity it was written under (05 §4.1).
    let mut asked: Vec<(String, EntityId)> = Vec::with_capacity(given.len());
    for g in &given {
        let id = match parse_id(g) {
            Ok(id) => entity_json::canonical_in(id, registry),
            Err(e) => return bad("invalid-entity-id", e.info),
        };
        if id.form() == IdForm::Foreign && registry.parse_foreign_id(id.as_str()).is_err() {
            return bad(
                "invalid-entity-id",
                format!("\"{}\" names no registered provider", id.as_str()),
            );
        }
        asked.push((g.clone(), id));
    }
    // What anyone may read (09 §5.3): the hidden set of a caller with no account.
    let hidden: Hidden = match triplespace_api_action::pages::viewer_of(
        &app,
        client,
        &tenant.slug,
        &acl_read::public(),
    )
    .await
    {
        Ok(v) => v.hidden,
        Err(e) => return internal(&e),
    };
    let mut labels: BTreeMap<String, Label> = BTreeMap::new();
    if !hidden.every_entity() {
        let mut ids: Vec<String> = asked
            .iter()
            .map(|(_, id)| id.as_str().to_string())
            .collect();
        ids.sort();
        ids.dedup();
        let mut rows = match lookup(client, &tenant.slug, &ids, &chain).await {
            Ok(r) => r,
            Err(e) => return internal(&e),
        };
        // An ID the instance holds nothing under may be a key-mapped provider's item, or one
        // merged into another (04 §4.1), which is asked of all of them at once.
        let held: BTreeSet<&str> = rows.iter().map(|r| r.id.as_str()).collect();
        let unheld: Vec<String> = ids
            .iter()
            .filter(|id| !held.contains(id.as_str()))
            .cloned()
            .collect();
        let merged = if unheld.is_empty() {
            BTreeMap::new()
        } else {
            match triplespace_projections::identity::retired_to(client, &tenant.slug, &unheld).await
            {
                Ok(m) => m,
                Err(e) => return internal(&e),
            }
        };
        let reader = app.l0().reader(client);
        let mut aliases: BTreeMap<String, String> = BTreeMap::new();
        for (_, id) in &asked {
            if held.contains(id.as_str()) {
                continue;
            }
            let target = if merged.contains_key(id.as_str()) {
                if hidden.entity(id.as_str(), &acl_read::Held::default()) {
                    continue;
                }
                let alias = read::alias(&reader, registry, &tenant.slug, id).await;
                alias.map(|a| a.map(|a| a.target))
            } else if id.form() == IdForm::Foreign {
                read::mapped_alias(&reader, registry, &tenant.slug, id).await
            } else {
                continue;
            };
            match target {
                Ok(Some(target)) => {
                    aliases.insert(id.as_str().to_string(), target.as_str().to_string());
                }
                Ok(None) => {}
                Err(e) => return internal(&e),
            }
        }
        if !aliases.is_empty() {
            let mut targets: Vec<String> = aliases
                .values()
                .filter(|t| !held.contains(t.as_str()))
                .cloned()
                .collect();
            targets.sort();
            targets.dedup();
            if !targets.is_empty() {
                match lookup(client, &tenant.slug, &targets, &chain).await {
                    Ok(more) => rows.extend(more),
                    Err(e) => return internal(&e),
                }
            }
        }
        // The chain's languages `view.term` does not hold for a mirrored entity: where
        // one comes before the label found, the record has the last word.
        let shared = match shared_languages(client).await {
            Ok(s) => s,
            Err(e) => return internal(&e),
        };
        let first_unheld = chain.iter().position(|l| !shared.contains(l));
        let rows: Vec<_> = rows
            .into_iter()
            .filter(|row| !hidden.entity(&row.id, &row.held))
            .filter_map(|row| EntityId::parse(&row.id).ok().map(|id| (id, row)))
            .collect();
        // The languages before the label found that only the record holds, of each
        // mirrored entity: read through `t:` (03 §12.1), in one round trip.
        let unheld_langs: Vec<(EntityId, Vec<String>)> = rows
            .iter()
            .filter(|(_, row)| row.shared)
            .filter_map(|(id, row)| {
                let upto = row.label.as_ref().map_or(chain.len(), |l| l.at);
                let langs: Vec<String> = chain[..upto]
                    .iter()
                    .filter(|l| !shared.contains(*l))
                    .cloned()
                    .collect();
                (first_unheld.is_some() && !langs.is_empty()).then(|| (id.clone(), langs))
            })
            .collect();
        let reader = app.l0().reader(client);
        let record = match triplespace_api_action::term_cache::shared_terms(
            &app,
            client,
            &reader,
            &unheld_langs,
        )
        .await
        {
            Ok(r) => r,
            Err(e) => return internal(&e),
        };
        let mut by_id: BTreeMap<String, Option<Label>> = BTreeMap::new();
        for (id, row) in rows {
            let mut label = row.label;
            if let Some(terms) = record.get(id.as_str()) {
                let labels: BTreeMap<String, String> = terms
                    .iter()
                    .filter_map(|(l, t)| t.label.clone().map(|text| (l.clone(), text)))
                    .collect();
                label = better(label, along(&labels, &chain, LabelOrigin::Stored));
            }
            label = better(label, derived(&id, &chain));
            by_id.insert(row.id, label);
        }
        // Entities no graph holds: from the label cache, which asks upstream on a miss.
        let unheld: Vec<EntityId> = asked
            .iter()
            .filter(|(_, id)| {
                let key = aliases.get(id.as_str()).map_or(id.as_str(), String::as_str);
                id.form() != IdForm::Local && !by_id.contains_key(key)
            })
            .map(|(_, id)| id.clone())
            .collect();
        let cached = if unheld.is_empty() {
            BTreeMap::new()
        } else {
            let agent = format!(
                "Triplespace/{} ({}; labels)",
                env!("CARGO_PKG_VERSION"),
                app.config().farm.base
            );
            triplespace_api_ingest::labels::labels(
                client,
                registry,
                &tenant.slug,
                &unheld,
                &chain,
                &agent,
            )
            .await
        };
        for (given, id) in &asked {
            let key = aliases.get(id.as_str()).map_or(id.as_str(), String::as_str);
            let label = match by_id.get(key) {
                Some(l) => l.clone(),
                // A keyed ID no graph holds is still an entity (0009 §4); a source's
                // is not.
                None if id.form() == IdForm::Keyed
                    && !entity_json::is_source_id(id, registry)
                    && !hidden.entity(id.as_str(), &acl_read::Held::default()) =>
                {
                    derived(id, &chain)
                }
                None => cached
                    .get(id.as_str())
                    .and_then(|l| along(l, &chain, LabelOrigin::Fetched)),
            };
            if let Some(l) = label {
                labels.insert(given.clone(), l);
            }
        }
        // A remote page or revision with no label in the chain is shown by its page's
        // title, read from its site and cached as a provider's labels are (0110 A11).
        let untitled: Vec<EntityId> = asked
            .iter()
            .filter(|(given, id)| {
                !labels.contains_key(given)
                    && id.keyed_parts().is_some_and(|(t, _)| t == "remote")
                    && !hidden.entity(id.as_str(), &acl_read::Held::default())
            })
            .map(|(_, id)| id.clone())
            .collect();
        if !untitled.is_empty() {
            let agent = format!(
                "Triplespace/{} ({}; labels)",
                env!("CARGO_PKG_VERSION"),
                app.config().farm.base
            );
            let titles =
                triplespace_api_ingest::labels::titles(client, &tenant.slug, &untitled, &agent)
                    .await;
            for (given, id) in &asked {
                if let Some(t) = titles.get(id.as_str())
                    && !labels.contains_key(given)
                {
                    labels.insert(given.clone(), title_label(t, &chain));
                }
            }
        }
    }
    // The descriptions `describe` asks for, from each entity's record, in the chain: what
    // a badge's tooltip shows (19 §1.6; 0114 A2). Only what anyone may read.
    // A deleted entity is composed all the same, and is told from one that stands by its
    // row alone (09 §6.2; 0126 A50).
    let mut descriptions = Map::new();
    let described: Vec<(&String, _)> = describe
        .iter()
        .filter_map(|given| {
            let id = parse_id(given).ok()?;
            Some((given, entity_json::canonical_in(id, registry)))
        })
        .collect();
    let ids: Vec<String> = described
        .iter()
        .map(|(_, id)| id.as_str().to_string())
        .collect();
    let readable = match triplespace_projections::queries::entities::readable_among(
        client,
        &tenant.slug,
        &hidden,
        &ids,
    )
    .await
    {
        Ok(r) => r,
        Err(e) => return internal(&e),
    };
    for (given, id) in described {
        if !readable.iter().any(|r| r == id.as_str()) {
            continue;
        }
        // Through the entity's `e:` entry (03 §12.1).
        let composed = match triplespace_api_action::entity_cache::composed_in(
            &app,
            client,
            &app.l0().reader(client),
            &tenant.slug,
            &id,
        )
        .await
        {
            Ok(Some(c)) => c,
            Ok(None) => continue,
            Err(e) => return internal(&e),
        };
        if let Some(l) = along(&composed.entity.descriptions, &chain, LabelOrigin::Stored) {
            descriptions.insert(given.clone(), l.json(&chain));
        }
    }
    let mut body = body(&chain, &labels);
    if !descriptions.is_empty() {
        body["descriptions"] = Value::Object(descriptions);
    }
    if !formatters.is_empty() {
        let found = match formatter_urls(&app, client, &tenant.slug, registry, &hidden, &formatters)
            .await
        {
            Ok(f) => f,
            Err(e) => return internal(&e),
        };
        if !found.is_empty() {
            body["formatters"] = json!(found);
        }
    }
    let body = body.to_string();
    let credentialed = caller.has_session() || bearer(&headers).is_some();
    let class = Keep::Tenant(TenantWide::List).permitted(&method, credentialed, false, false);
    // No tag per entity: a label's staleness is accepted up to `s-maxage`, and a tag
    // for each of a thousand entities would exceed every proxy's header limit (20 §6).
    http_cache::respond(
        &headers,
        StatusCode::OK,
        "application/json; charset=utf-8",
        body,
        class,
        &[],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const OPENAPI: &str = include_str!("../../../docs/api/triplespace-v0.openapi.json");

    fn chain(c: &[&str]) -> Vec<String> {
        c.iter().map(|s| (*s).to_string()).collect()
    }

    // 0012 §5 (A70): the parameters are lists separated by `|`, each value once.
    #[test]
    fn the_parameters_are_pipe_separated_lists() {
        let (ids, languages) = params(Some("ids=Q1%7CP2|Q1||%20Q3&language=de|mul|en&x=1"));
        assert_eq!(ids, ["Q1", "P2", "Q3"]);
        assert_eq!(languages, ["de", "mul", "en"]);
        assert_eq!(params(None), (vec![], vec![]));
        assert!(language_code("zh-hant"));
        assert!(!language_code("de;x"));
        assert!(!language_code(""));
    }

    #[test]
    fn the_earlier_language_wins_and_a_keyed_id_has_its_derived_label() {
        let c = chain(&["de", "mul", "en"]);
        let mut labels = BTreeMap::new();
        labels.insert("en".to_string(), "house".to_string());
        let en = along(&labels, &c, LabelOrigin::Stored);
        assert_eq!(en.as_ref().map(|l| l.at), Some(2));
        labels.insert("de".to_string(), "Haus".to_string());
        let de = along(&labels, &c, LabelOrigin::Stored);
        assert_eq!(better(en.clone(), de.clone()), de);
        assert_eq!(better(de.clone(), en.clone()), de);
        assert_eq!(better(None, en.clone()), en);
        let id = EntityId::parse("domain:example.org").unwrap();
        let d = derived(&id, &c).expect("a domain has a derived label");
        assert_eq!((d.at, d.text.as_str()), (1, "example.org"));
        assert_eq!(d.origin, LabelOrigin::Derived);
        assert!(derived(&id, &chain(&["de"])).is_none());
        assert!(derived(&EntityId::parse("Q6").unwrap(), &c).is_none());
    }

    #[test]
    fn the_contract_names_the_route_and_the_body_meets_it() {
        let doc: Value = serde_json::from_str(OPENAPI).expect("the OpenAPI document parses");
        let op = &doc["paths"]["/labels"]["get"];
        assert_eq!(
            op["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
            "#/components/schemas/Labels"
        );
        let schema = &doc["components"]["schemas"]["Labels"];
        let c = chain(&["de", "en"]);
        let mut labels = BTreeMap::new();
        labels.insert(
            "Q6".to_string(),
            Label {
                at: 1,
                text: "house".into(),
                origin: LabelOrigin::Stored,
                language: None,
            },
        );
        // 0110 A11: a remote page's title is a fetched label in its site's language, which
        // the chain need not hold, and it stands after every label in the chain.
        let title = title_label(
            &triplespace_api_ingest::labels::Title {
                title: "Judith Butler".into(),
                language: Some("fr".into()),
            },
            &c,
        );
        assert_eq!(
            better(labels.get("Q6").cloned(), Some(title.clone())),
            labels.get("Q6").cloned(),
            "a label in the chain wins over a title"
        );
        labels.insert("remote:wikimedia:frwiki-p7".to_string(), title);
        let b = body(&c, &labels);
        assert_eq!(
            b["labels"]["remote:wikimedia:frwiki-p7"],
            json!({"language": "fr", "value": "Judith Butler", "origin": "fetched"})
        );
        for key in schema["required"].as_array().unwrap() {
            assert!(b.get(key.as_str().unwrap()).is_some(), "{key} is missing");
        }
        assert_eq!(b["language"], json!(["de", "en"]));
        assert_eq!(
            b["labels"]["Q6"],
            json!({"language": "en", "value": "house", "origin": "stored"}),
            "0012 A97: every label says where it comes from"
        );
        let label = &doc["components"]["schemas"]["Label"];
        for key in label["required"].as_array().unwrap() {
            assert!(b["labels"]["Q6"].get(key.as_str().unwrap()).is_some());
        }
    }
}
