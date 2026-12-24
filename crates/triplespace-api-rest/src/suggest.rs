//! `GET /suggest?q=&language=&limit=` (0012 §5; 0014 §8; 03 §11.2, §11.6; 19 §2.1): what
//! the search box offers for a text, in one call.
//!
//! ```json
//! { "q": "lib",
//!   "language": ["en", "mul"],
//!   "goto": {"kind": "entity", "id": "Q42", "title": "Item:Q42"},
//!   "groups": [
//!     {"kind": "item", "hits": [
//!       {"id": "Q7", "title": "Item:Q7", "label": {"language": "en", "value": "library"},
//!        "description": {"language": "en", "value": "a collection of books"},
//!        "match": {"type": "label", "language": "en", "text": "library"}},
//!       {"id": "WDQ7075", "title": "Item:WDQ7075", "provider": "wikidata",
//!        "match": {"type": "alias", "language": "en", "text": "libraries"}}]},
//!     {"kind": "page", "hits": [{"title": "Project:Library", "ns": 4, "pageid": 12}]}] }
//! ```
//!
//! - **Groups** come in a fixed order: items, properties, domains, then pages. A group
//!   with no hit is left out. Each holds at most `limit` hits (4 by default, 20 at most).
//! - **Entities** match by a prefix of a label or alias along the language chain, one per
//!   identity cluster, an exact match first and then the most referred to
//!   ([`triplespace_api_action::modules::search::entity_hits`]). Mirrored entities are
//!   found with local ones; a foreign hit names its `provider`.
//! - **Pages** match by a prefix of their title, over every namespace that holds pages
//!   unless the text begins with a namespace prefix.
//! - **`goto`** is present when the text names an entity by its ID or key (`Q42`,
//!   `wdq42`, `Item:Q42`, `wikipedia.org`), which resolves through its cluster, or is the
//!   exact title of a page; the entity is tried first (10 §3.3). The index is not asked
//!   for it.
//! - `language` is the chain, most wanted first, separated by `|`; where it is absent,
//!   the site's language and its fallbacks.
//! - What the caller may not read is not suggested (09 §5.3; 03 §11.5), so the response
//!   is public only for a caller without credentials. It carries the `Cache-Tag` of each
//!   entity it names.

use axum::extract::{Extension, RawQuery, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::Response;
use scatter_wikibase_ids::IdForm;
use serde_json::{Value, json};
use triplespace_api_action::auth::{Caller, bearer};
use triplespace_api_action::forwarded::Origin;
use triplespace_api_action::http_cache::{self, Class};
use triplespace_api_action::l1_entry::{Key, Segment};
use triplespace_api_action::modules::entities::parse_id;
use triplespace_api_action::modules::search::{self, EntityHit};
use triplespace_api_action::pages::Site;
use triplespace_api_action::response::ApiError;
use triplespace_api_action::{App, entity_json, tenant};
use triplespace_projections::acl_read::Hidden;

use crate::entity_route::{error, internal};
use scatter_wikibase_ids::TriplespaceId as _;

/// The kinds of entity suggested, in the order of their groups.
pub const KINDS: [&str; 3] = ["item", "property", "domain"];

/// Hits per group unless `limit` says otherwise, and the most it may ask for.
pub const PER_GROUP: u32 = 4;
/// The most hits per group.
pub const MAX_PER_GROUP: u32 = 20;

/// The longest text suggested for.
pub const MAX_TEXT: usize = 255;

/// The parameters: the text, the language chain and the limit, as given.
fn params(query: Option<&str>) -> (String, Vec<String>, Option<String>) {
    let (mut q, mut languages, mut limit) = (String::new(), Vec::new(), None);
    for (k, v) in url::form_urlencoded::parse(query.unwrap_or_default().as_bytes()) {
        match k.as_ref() {
            "q" => q = v.trim().to_string(),
            "language" => {
                for l in v.split('|').map(str::trim).filter(|l| !l.is_empty()) {
                    if !languages.iter().any(|x| x == l) {
                        languages.push(l.to_string());
                    }
                }
            }
            "limit" => limit = Some(v.into_owned()),
            _ => {}
        }
    }
    (q, languages, limit)
}

/// Whether a string is shaped as a language code: letters, digits and hyphens.
fn language_code(s: &str) -> bool {
    !s.is_empty() && s.len() <= 42 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// The IDs a text may name (19 §2.1): itself as an ID or an entity's title, and, for a
/// dotted word, the domain whose key it is.
fn candidate_ids(q: &str) -> Vec<String> {
    let mut out = Vec::new();
    if q.is_empty() || q.chars().any(char::is_whitespace) {
        return out;
    }
    if let Ok(id) = parse_id(q) {
        out.push(id.as_str().to_string());
    }
    let dotted = q.contains('.')
        && !q.starts_with('.')
        && !q.ends_with('.')
        && q.chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '.' | '-'));
    if dotted && let Ok(id) = parse_id(&format!("domain:{q}")) {
        out.push(id.as_str().to_string());
    }
    out.dedup();
    out
}

/// The entity a text names, where the instance holds it and the caller may read it: the
/// canonical member of its cluster, as `(id, type)`.
async fn named_entity(
    db: &tokio_postgres::Client,
    tenant: &str,
    registry: &scatter_providers::Registry,
    hidden: &Hidden,
    q: &str,
) -> Result<Option<(String, String)>, tokio_postgres::Error> {
    first_held(db, tenant, registry, hidden, candidate_ids(q)).await
}

/// The first of `ids` the instance holds and the caller may read: the canonical member of
/// its cluster, as `(id, type)`.
pub(crate) async fn first_held(
    db: &tokio_postgres::Client,
    tenant: &str,
    registry: &scatter_providers::Registry,
    hidden: &Hidden,
    ids: Vec<String>,
) -> Result<Option<(String, String)>, tokio_postgres::Error> {
    if hidden.every_entity() {
        return Ok(None);
    }
    for raw in ids {
        let Ok(id) = scatter_wikibase_model::id::EntityId::parse(&raw) else {
            continue;
        };
        let id = entity_json::canonical_in(id, registry);
        if id.form() == IdForm::Foreign && registry.parse_foreign_id(id.as_str()).is_err() {
            continue;
        }
        // The graph serving each is tested as the search tests it (0056 §8): an entity a
        // restricted graph holds is not held, for this caller.
        let found = triplespace_projections::queries::entities::canonical_readable(
            db,
            tenant,
            hidden,
            id.as_str(),
        )
        .await?;
        if found.is_some() {
            return Ok(found);
        }
    }
    Ok(None)
}

/// One entity hit, as the response lists it.
fn entity_entry(h: &EntityHit, registry: &scatter_providers::Registry) -> Value {
    let mut entry = json!({
        "id": h.id,
        "title": search::hit_title(h),
        "match": {
            "type": if h.alias { "alias" } else { "label" },
            "language": h.lang,
            "text": h.text,
        },
    });
    if let Some((language, value)) = &h.label {
        entry["label"] = json!({"language": language, "value": value});
    }
    if let Some((language, value)) = &h.description {
        entry["description"] = json!({"language": language, "value": value});
    }
    if !h.id.contains(':')
        && let Ok(f) = registry.parse_foreign_id(&h.id)
    {
        entry["provider"] = json!(f.provider().slug);
    }
    entry
}

/// The `sug:` key's TTL ceiling (03 §12.1).
const TTL: std::time::Duration = std::time::Duration::from_mins(1);

/// The suggestion list `compute` gives, from L1 where it holds the list for this text,
/// language chain, limit and reader's index, else computed and kept there for [`TTL`]
/// (03 §12.1). The key is `c{epoch}:{tenant}:sug:{lang}:{kinds}:{vis}:{q}`: `{lang}` the
/// chain joined with `|`, `{kinds}` every kind at the route's limit (`all.{limit}`), and
/// `{vis}` the reader's index, since a list across many targets leaves out what the index
/// hides and has no one visibility set ([`triplespace_api_action::l1_vis::of_index`];
/// 0119 A9).
#[allow(clippy::too_many_arguments)]
async fn kept_suggestions<F, Fut>(
    app: &App,
    client: &tokio_postgres::Client,
    tenant: &str,
    hidden: &Hidden,
    q: &str,
    chain: &[String],
    limit: u32,
    compute: F,
) -> Result<Option<Value>, Response>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<Option<Value>, Response>>,
{
    let l1 = app.l1();
    if !l1.configured() {
        return compute().await;
    }
    let vis = triplespace_api_action::entity_cache::visibility_epoch(client, tenant)
        .await
        .map_err(|e| internal(&e))?;
    let key = Key::suggestions(
        l1.epoch(),
        tenant,
        &Segment::new(&chain.join("|")),
        &Segment::new(&format!("all.{limit}")),
        &triplespace_api_action::l1_vis::of_index(hidden, vis),
        &Segment::new(q),
    );
    triplespace_api_action::l1_entry::through(l1, app.json_flights(), &key, TTL, compute).await
}

/// The suggestions for `q` along `chain`, at most `limit` a group, for a reader whose
/// index is `hidden`: the body, and the IDs of the entities it names, which the answer
/// is about.
#[allow(clippy::too_many_arguments)]
async fn suggestions(
    app: &App,
    client: &tokio_postgres::Client,
    tenant: &str,
    registry: &scatter_providers::Registry,
    site: &Site,
    hidden: &Hidden,
    q: &str,
    chain: &[String],
    limit: u32,
) -> Result<(Value, Vec<String>), Response> {
    let mut about: Vec<String> = Vec::new();
    let mut body = json!({"q": q, "language": chain, "groups": []});

    // The lookups, bounded and cancelled with the request (0014 A32): the entity the text
    // names, the pages whose titles begin with it, and each kind's entities.
    let found = search::bounded(client, app.pools(), async {
        let db = |e: tokio_postgres::Error| ApiError::internal(e);
        let named = named_entity(client, tenant, registry, hidden, q)
            .await
            .map_err(db)?;
        let (pages, _) =
            search::page_title_hits(client, tenant, site, hidden, q, Some(Vec::new()), limit, 0)
                .await
                .map_err(db)?;
        let mut entities = Vec::new();
        for kind in KINDS {
            let (hits, _) = search::entity_hits(
                client,
                tenant,
                hidden,
                chain,
                q,
                &[kind.to_string()],
                limit,
                0,
            )
            .await
            .map_err(db)?;
            entities.push((kind, hits));
        }
        Ok((named, pages, entities))
    })
    .await;
    let (named, pages, entities) = match found {
        Ok(f) => f,
        Err(e) if e.code == search::TIMEOUT_CODE => {
            return Err(error(StatusCode::SERVICE_UNAVAILABLE, &e.code, e.info));
        }
        Err(e) => return Err(internal(&e.info)),
    };

    // Go to: the entity the text names, else the page it is the exact title of.
    if let Some((id, entity_type)) = named {
        let title = scatter_wikibase_model::id::EntityId::parse(&id).map_or_else(
            |_| id.clone(),
            |e| {
                entity_json::title_of(
                    &e,
                    &scatter_wikibase_model::entity::EntityType::parse(&entity_type),
                )
                .1
            },
        );
        about.push(id.clone());
        body["goto"] = json!({"kind": "entity", "id": id, "title": title});
    } else if let Some(p) = pages.iter().find(|p| search::names_page(site, q, p)) {
        body["goto"] = json!({
            "kind": "page",
            "title": site.prefixed(p.ns, &p.title),
            "ns": p.ns,
            "pageid": p.page_id,
        });
    }

    let mut groups: Vec<Value> = Vec::new();
    for (kind, hits) in entities {
        if hits.is_empty() {
            continue;
        }
        about.extend(hits.iter().map(|h| h.id.clone()));
        let hits: Vec<Value> = hits.iter().map(|h| entity_entry(h, registry)).collect();
        groups.push(json!({"kind": kind, "hits": hits}));
    }
    if !pages.is_empty() {
        let hits: Vec<Value> = pages
            .iter()
            .map(|p| json!({"title": site.prefixed(p.ns, &p.title), "ns": p.ns, "pageid": p.page_id}))
            .collect();
        groups.push(json!({"kind": "page", "hits": hits}));
    }
    body["groups"] = Value::Array(groups);
    about.sort();
    about.dedup();
    Ok((body, about))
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
    let (q, mut chain, limit) = params(query.as_deref());
    if q.is_empty() {
        return bad("param-missing", "`q` is the text to suggest for".into());
    }
    if q.len() > MAX_TEXT {
        return bad("toolong", format!("`q` takes at most {MAX_TEXT} bytes"));
    }
    if let Some(l) = chain.iter().find(|l| !language_code(l)) {
        return bad(
            "invalid-language",
            format!("\"{l}\" is not a language code"),
        );
    }
    if chain.len() > crate::labels::MAX_LANGUAGES {
        return bad(
            "toomanyvalues",
            format!(
                "`language` takes at most {} languages",
                crate::labels::MAX_LANGUAGES
            ),
        );
    }
    let limit = match limit.as_deref().map(str::parse::<u32>) {
        None => PER_GROUP,
        Some(Ok(n)) if (1..=MAX_PER_GROUP).contains(&n) => n,
        Some(_) => {
            return bad(
                "invalid-limit",
                format!("`limit` is a number from 1 to {MAX_PER_GROUP}"),
            );
        }
    };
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
    let site = match Site::load_for(client, &tenant.slug).await {
        Ok(s) => s,
        Err(e) => return internal(&e.info),
    };
    if chain.is_empty() {
        chain = search::language_chain(&site.lang, false);
    }
    let hidden = match triplespace_api_action::pages::viewer_of(
        &app,
        client,
        &tenant.slug,
        &caller.effective,
    )
    .await
    {
        Ok(v) => v.hidden,
        Err(e) => return internal(&e),
    };

    let compute = || async {
        let (body, about) = suggestions(
            &app,
            client,
            &tenant.slug,
            registry,
            &site,
            &hidden,
            &q,
            &chain,
            limit,
        )
        .await?;
        // Kept as the tags the answer carries, each written by the one type (03 §10.5).
        let tags: Vec<String> = about
            .into_iter()
            .map(|id| http_cache::Tag::Entity(id).to_string())
            .collect();
        Ok::<_, Response>(Some(json!({"body": body, "tags": tags})))
    };
    let kept = match kept_suggestions(
        &app,
        client,
        &tenant.slug,
        &hidden,
        &q,
        &chain,
        limit,
        compute,
    )
    .await
    {
        Ok(Some(k)) => k,
        Ok(None) => return internal(&"a suggestion list was not computed"),
        Err(r) => return r,
    };
    let body = kept["body"].clone();
    let subjects: Vec<http_cache::Subject> = kept["tags"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| match http_cache::Tag::parse(t.as_str()?)? {
            http_cache::Tag::Entity(id) => Some(http_cache::Subject::Entity(id)),
            _ => None,
        })
        .collect();

    let credentialed = caller.has_session() || bearer(&headers).is_some();
    let class = Class::Public.permitted(&method, credentialed, false, false);
    http_cache::respond(
        &headers,
        StatusCode::OK,
        "application/json; charset=utf-8",
        body.to_string(),
        class,
        &subjects,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    // 0012 §5: `q`, a `|`-separated chain, and the limit as given.
    #[test]
    fn the_parameters_are_read() {
        let (q, languages, limit) = params(Some("q=%20lib%20&language=de|mul|de&limit=6"));
        assert_eq!(q, "lib");
        assert_eq!(languages, ["de", "mul"]);
        assert_eq!(limit.as_deref(), Some("6"));
        assert_eq!(params(None), (String::new(), vec![], None));
    }

    // 0012 §5: the route is in the contract, and a response has what the contract
    // requires of one.
    #[test]
    fn the_contract_names_the_route_and_a_hit_meets_it() {
        const OPENAPI: &str = include_str!("../../../docs/api/triplespace-v0.openapi.json");
        let doc: Value = serde_json::from_str(OPENAPI).expect("the OpenAPI document parses");
        let op = &doc["paths"]["/suggest"]["get"];
        assert_eq!(
            op["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
            "#/components/schemas/Suggestions"
        );
        let hit = EntityHit {
            id: "WDQ42".into(),
            entity_type: "item".into(),
            page_id: 7,
            alias: true,
            lang: "en".into(),
            text: "DNA".into(),
            label: Some(("en".into(), "Douglas Adams".into())),
            description: None,
        };
        let entry = entity_entry(&hit, scatter_providers::Registry::default_registry());
        for key in doc["components"]["schemas"]["SuggestedEntity"]["required"]
            .as_array()
            .unwrap()
        {
            assert!(
                entry.get(key.as_str().unwrap()).is_some(),
                "{key} is missing"
            );
        }
        assert_eq!(entry["title"], "Item:WDQ42");
        assert_eq!(entry["provider"], "wikidata");
        assert_eq!(
            entry["match"],
            json!({"type": "alias", "language": "en", "text": "DNA"})
        );
        assert_eq!(
            entry["label"],
            json!({"language": "en", "value": "Douglas Adams"})
        );
        assert!(entry.get("description").is_none());
    }

    // 19 §2.1: an ID, an entity's title and a bare domain key name an entity; plain
    // words do not.
    #[test]
    fn a_text_may_name_an_entity() {
        assert_eq!(candidate_ids("q42"), ["Q42"]);
        assert_eq!(candidate_ids("Item:Q42"), ["Q42"]);
        // A dotted word may be a domain's key, whatever else its shape suggests.
        assert_eq!(
            candidate_ids("Wikipedia.org").last().map(String::as_str),
            Some("domain:wikipedia.org")
        );
        assert!(candidate_ids("open library").is_empty());
        assert!(candidate_ids("").is_empty());
    }
}
