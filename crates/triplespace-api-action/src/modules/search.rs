//! Search without a search index (implements 0014 §8 (A35); 03 §11.6): the Postgres
//! fallback behind `wbsearchentities`, `list=prefixsearch`, `list=search` and the REST
//! API's `GET /suggest`.
//!
//! - **Entities** are found by a prefix of a label or alias in `view.term`, along a
//!   language chain, the tenant's rows and the shared rows (mirrored entities) together.
//!   A result is one per identity cluster, the member the local preference selects
//!   (`canonical_id`, 0004 §4) where the caller may read it. An exact match leads, then
//!   the entities most referred to (`view.entity_ref_count`, summed over the cluster:
//!   03 §4.2), then the shorter text.
//! - **An entity is found by its ID** too, as in Wikibase, in `wbsearchentities`: the text
//!   is one, or its last word is ([`searched_ids`]). That hit leads. An ID merged into
//!   another finds the entity it was merged into (04 §4.12), here, in `GET /suggest`'s
//!   `goto` and in `GET /resolve` alike ([`named`]).
//! - **Pages** are found by a prefix of their title on `view.page`, and by the words of
//!   their title and latest text in `view.page_text`.
//! - Every result filters by the caller's hidden set (09 §5.3; 03 §11.5): a confidential
//!   entity or page, one in a hidden set or namespace, and a deleted one are not found.
//!   Nor is an entity whose serving graph is restricted (0056 A30): the graph is read
//!   from `view.entity_source`, `local` where the tenant holds the entity and else a
//!   mirror's, as the label lookup reads it.
//!
//! The fallback has no `haswbstatement:`, no analysis (words are lower-cased and nothing
//! else) and no ranking beyond the above.
//!
//! Every search runs its queries for at most [`TIMEOUT`], and is stopped in Postgres when
//! its request is dropped ([`bounded`]; 0014 A32): a type-ahead box drops each search the
//! next keystroke supersedes.

use std::future::Future;
use std::time::Duration;

use scatter_wikibase_ids::{IdForm, TriplespaceId as _};
use scatter_wikibase_model::id::EntityId;
use serde_json::{Value, json};
use triplespace_projections::acl_read::{Held, Hidden};
use triplespace_projections::queries::entities as rows;

use crate::api::Ctx;
use crate::entity_json::{canonical_in, title_of};
use crate::modules::entities::parse_id;
use crate::pages::Site;
use crate::response::{ApiError, ApiResponse};

pub use triplespace_projections::queries::entities::{CANDIDATES, graph_filter};
pub use triplespace_projections::queries::pages::PageHit;

/// The longest a search's queries run (0014 A32). A search the fallback serves in well
/// under a second on a tenant of 586,000 items; one still running after this is not
/// one a caller is waiting for, and is cancelled rather than left to hold a connection.
pub const TIMEOUT: Duration = Duration::from_secs(10);

/// The code of the error a search that ran for [`TIMEOUT`] answers with.
pub const TIMEOUT_CODE: &str = "ts-search-timeout";

/// The error a search that ran for [`TIMEOUT`] answers with.
#[must_use]
pub fn timed_out() -> ApiError {
    ApiError::says(
        TIMEOUT_CODE,
        "ts-apierror-search-timeout",
        &[&TIMEOUT.as_secs()],
    )
}

/// Runs `work`, whose queries go to `client`, a connection of the server pool, for at
/// most [`TIMEOUT`], and cancels its query in Postgres when it runs longer or is dropped
/// with its request ([`triplespace_db::pool::bounded`]; 0014 A32).
///
/// # Errors
///
/// `work`'s, and [`timed_out`].
pub async fn bounded<T>(
    client: &tokio_postgres::Client,
    pools: &triplespace_db::pool::Pools,
    work: impl Future<Output = Result<T, ApiError>>,
) -> Result<T, ApiError> {
    triplespace_db::pool::bounded(client, &pools.cancel, TIMEOUT, work)
        .await
        .map_err(|_| timed_out())?
}

/// An entity a search found, and what of it matched.
pub use triplespace_projections::queries::entities::{Hit as EntityHit, Matched};

/// The IDs a text searched for may name, as Wikibase reads one: the whole text, however
/// cased, else its last word, as in `Douglas Adams (Q42)`, where that has a digit: a name's
/// last word may have the shape of a foreign ID. The last word of an address is not read:
/// the `Q42` another site's ends with is not this wiki's.
#[must_use]
pub fn searched_ids(text: &str) -> Vec<String> {
    let text = text.trim();
    let word = text
        .trim_end_matches(|c: char| !c.is_ascii_alphanumeric())
        .rsplit(|c: char| !c.is_ascii_alphanumeric())
        .next()
        .filter(|_| text.chars().any(char::is_whitespace) || text.starts_with('('))
        .filter(|w| w.bytes().any(|b| b.is_ascii_digit()) && !text.contains("://"));
    let mut out: Vec<String> = Vec::new();
    for t in [Some(text), word].into_iter().flatten() {
        if t.is_empty() || t.chars().any(char::is_whitespace) {
            continue;
        }
        // A key's case is its type's to fold; any other ID is written in capitals.
        let upper = (!t.contains(':')).then(|| t.to_ascii_uppercase());
        for form in [Some(t), upper.as_deref()].into_iter().flatten() {
            if let Ok(id) = parse_id(form)
                && !out.iter().any(|x| x == id.as_str())
            {
                out.push(id.as_str().to_string());
            }
        }
    }
    out
}

/// The entity an ID names for a reader ([`named`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Named {
    /// The entity: its cluster's canonical member where the reader may read that.
    pub id: String,
    /// Its type.
    pub entity_type: String,
    /// Its page ID.
    pub page_id: i64,
    /// The ID that names it, in its normal form.
    pub asked: String,
    /// Where that ID was merged into another, the IDs between, in order. An answer changes
    /// when one of them, or the ID asked for, comes to stand for something else.
    pub through: Vec<String>,
}

impl Named {
    /// The IDs an answer that names the entity depends on, each once: itself, the ID that
    /// was asked for and those between.
    #[must_use]
    pub fn about(&self) -> Vec<String> {
        let mut out = vec![self.id.clone()];
        for id in std::iter::once(&self.asked).chain(&self.through) {
            if !out.contains(id) {
                out.push(id.clone());
            }
        }
        out
    }
}

/// The first of `ids` that names an entity the reader may read, and that entity: the
/// canonical member of its cluster, and for an ID that was merged into another (04 §4.1,
/// §4.12), or is a key-mapped provider's own, the entity it stands for. An alias the reader
/// may not read, or that leads through one, names nothing (0004 A30).
///
/// # Errors
///
/// The database's.
// 04 §4.12 (0004 A30, A34)
pub async fn named(
    db: &tokio_postgres::Client,
    tenant: &str,
    registry: &scatter_providers::Registry,
    hidden: &Hidden,
    ids: &[String],
) -> Result<Option<Named>, String> {
    if hidden.every_entity() {
        return Ok(None);
    }
    let sql = |e: tokio_postgres::Error| e.to_string();
    for raw in ids {
        let Ok(id) = EntityId::parse(raw) else {
            continue;
        };
        let id = canonical_in(id, registry);
        if id.form() == IdForm::Foreign && registry.parse_foreign_id(id.as_str()).is_err() {
            continue;
        }
        // An ID the tenant holds itself stands for itself. A mirrored entity the tenant
        // merged into another has the mirror's row still, and is an alias all the same.
        let alias = if rows::held_by_tenant(db, tenant, id.as_str())
            .await
            .map_err(sql)?
        {
            None
        } else {
            triplespace_projections::read::alias(db, registry, tenant, &id).await?
        };
        let (target, through) = match alias {
            Some(alias) => {
                let mut readable = true;
                for x in std::iter::once(&id).chain(&alias.through) {
                    let held = Held::read(db, tenant, x.as_str()).await?;
                    readable &= !hidden.entity(x.as_str(), &held);
                }
                if !readable {
                    continue;
                }
                let through = alias.through.iter().map(|x| x.as_str().to_string());
                (alias.target, through.collect())
            }
            None => (id.clone(), Vec::new()),
        };
        // The graph serving each is tested as the search tests it (0056 §8): an entity a
        // restricted graph holds is not held, for this reader.
        let found = rows::canonical_readable(db, tenant, hidden, target.as_str())
            .await
            .map_err(sql)?;
        if let Some((entity, entity_type, page_id)) = found {
            return Ok(Some(Named {
                id: entity,
                entity_type,
                page_id,
                asked: id.as_str().to_string(),
                through,
            }));
        }
    }
    Ok(None)
}

/// The page title of a hit: `Item:Q6`, `Domain:example.org`.
#[must_use]
pub fn hit_title(hit: &EntityHit) -> String {
    match scatter_wikibase_model::id::EntityId::parse(&hit.id) {
        Ok(id) => {
            title_of(
                &id,
                &scatter_wikibase_model::entity::EntityType::parse(&hit.entity_type),
            )
            .1
        }
        Err(_) => hit.id.clone(),
    }
}

/// The languages a term search reads for a requested language (03 §11.6): itself, each
/// shorter prefix of its code (`de-at`, then `de`), then `mul` and English; itself alone
/// when `strict`, and for `mul`.
#[must_use]
pub fn language_chain(language: &str, strict: bool) -> Vec<String> {
    let mut out = vec![language.to_string()];
    if strict || language == "mul" {
        return out;
    }
    let mut code = language;
    while let Some((shorter, _)) = code.rsplit_once('-') {
        out.push(shorter.to_string());
        code = shorter;
    }
    for last in ["mul", "en"] {
        if !out.iter().any(|l| l == last) {
            out.push(last.to_string());
        }
    }
    out
}

/// The entities of `types` with a label or alias that begins with `search` in a language
/// of `chain`, from `offset`, at most `limit`; and whether there are more. One per
/// cluster, the best first (the module's ordering), less `except`.
///
/// # Errors
///
/// The database's.
#[allow(clippy::too_many_arguments)]
pub async fn entity_hits(
    db: &tokio_postgres::Client,
    tenant: &str,
    hidden: &Hidden,
    chain: &[String],
    search: &str,
    types: &[String],
    except: Option<&str>,
    limit: u32,
    offset: u32,
) -> Result<(Vec<EntityHit>, bool), tokio_postgres::Error> {
    triplespace_projections::queries::entities::hits(
        db, tenant, hidden, chain, search, types, except, limit, offset,
    )
    .await
}

/// Names each hit by the member of its cluster the namespace order `prefer` selects
/// (04 §4.12): an exact match of the hit that the caller may read, with that member's
/// page. A hit with no exact match in a preferred namespace stays as found.
async fn prefer_hits(
    db: &tokio_postgres::Client,
    tenant: &str,
    hidden: &Hidden,
    prefer: &[String],
    hits: &mut [EntityHit],
) -> Result<(), String> {
    let ids: Vec<String> = hits.iter().map(|h| h.id.clone()).collect();
    let matches = triplespace_projections::identity::exact_matches(db, tenant, &ids).await?;
    let forms = crate::entity_json::preferred_forms(prefer, &matches);
    if forms.is_empty() {
        return Ok(());
    }
    let wanted: Vec<&String> = forms.values().collect();
    let rows =
        triplespace_projections::queries::entities::readable_rows(db, tenant, hidden, &wanted)
            .await
            .map_err(|e| e.to_string())?;
    for h in hits {
        let Some(to) = forms.get(&h.id) else {
            continue;
        };
        if let Some((id, entity_type, page_id)) = rows.iter().find(|(id, ..)| id == to) {
            h.id.clone_from(id);
            h.entity_type.clone_from(entity_type);
            h.page_id = *page_id;
        }
    }
    Ok(())
}

/// A page of `wbsearchentities`, from `offset`, at most `limit`, and whether there are more:
/// the entity of `entity_type` the text names by its ID leads ([`named`]), then
/// [`entity_hits`] without it. With the page, the IDs that one depends on.
#[allow(clippy::too_many_arguments)]
async fn by_id_then_terms(
    db: &tokio_postgres::Client,
    tenant: &str,
    registry: &scatter_providers::Registry,
    hidden: &Hidden,
    chain: &[String],
    search: &str,
    entity_type: &str,
    limit: u32,
    offset: u32,
) -> Result<(Vec<EntityHit>, bool, Vec<String>), ApiError> {
    let named = named(db, tenant, registry, hidden, &searched_ids(search))
        .await
        .map_err(ApiError::internal)?
        .filter(|n| n.entity_type == entity_type);
    let types = [entity_type.to_string()];
    let except = named.as_ref().map(|n| n.id.as_str());
    // The hit by ID is the first of the list, so each page after it starts one term later.
    let leads = named.is_some() && offset == 0;
    let (mut hits, more) = entity_hits(
        db,
        tenant,
        hidden,
        chain,
        search,
        &types,
        except,
        limit - u32::from(leads),
        offset - u32::from(named.is_some() && !leads),
    )
    .await?;
    let about = named.as_ref().map(Named::about).unwrap_or_default();
    if let Some(n) = named.filter(|_| leads) {
        let (label, description) = rows::display_terms(db, tenant, &n.id, chain).await?;
        hits.insert(
            0,
            EntityHit {
                id: n.id,
                entity_type: n.entity_type,
                page_id: n.page_id,
                matched: Matched::Id,
                lang: String::new(),
                text: n.asked,
                label,
                description,
            },
        );
    }
    Ok((hits, more, about))
}

/// Runs `wbsearchentities` (compat §4.1): the entity the text names by its ID, then
/// [`entity_hits`], in Wikibase's response shape. Its public form carries the `Cache-Tag`
/// of each entity it lists, and of each ID a merged one leads through.
pub async fn wbsearchentities(ctx: &mut Ctx) -> Result<ApiResponse, ApiError> {
    ctx.caller.require("read")?;
    let search = ctx.params.required("search")?.to_string();
    let hidden = crate::pages::hidden(ctx).await?;
    if hidden.every_entity() {
        return Ok(nothing_found(&search));
    }
    let language = ctx.params.required("language")?.to_string();
    let entity_type = ctx.params.get("type").unwrap_or("item").to_string();
    if !matches!(entity_type.as_str(), "item" | "property" | "domain") {
        return Err(ApiError::bad_value("type", &entity_type));
    }
    let limit = u32::try_from(ctx.params.int("limit", 7, 1, 50)?).unwrap_or(7);
    let offset = u32::try_from(ctx.params.int("continue", 0, 0, 10_000)?).unwrap_or(0);
    let chain = language_chain(&language, ctx.params.flag("strictlanguage"));
    let prefer = ctx.params.list("prefer");
    let c: &Ctx = ctx;
    let registry = c.registry().await?;
    let (hits, more, about) = bounded(c.db(), c.app.pools(), async {
        let (mut hits, more, about) = by_id_then_terms(
            c.db(),
            &c.tenant.slug,
            registry,
            &hidden,
            &chain,
            &search,
            &entity_type,
            limit,
            offset,
        )
        .await?;
        if !prefer.is_empty() {
            prefer_hits(c.db(), &c.tenant.slug, &hidden, &prefer, &mut hits)
                .await
                .map_err(ApiError::internal)?;
        }
        Ok((hits, more, about))
    })
    .await?;
    ctx.subjects
        .extend(about.into_iter().map(crate::http_cache::Subject::Entity));
    let base = ctx.tenant.base.trim_end_matches('/').to_string();
    let public = ctx.tenant.public_base.trim_end_matches('/').to_string();
    let mut results = Vec::new();
    for h in &hits {
        // The public form names every entity it shows, so erasing one purges it (0014 §5).
        ctx.subjects
            .push(crate::http_cache::Subject::Entity(h.id.clone()));
        let title = hit_title(h);
        let mut entry = json!({
            "id": h.id,
            "title": title,
            "pageid": h.page_id,
            "repository": "",
            "url": format!("{public}/wiki/{}", scatter_titles::underscored(&title)),
            "concepturi": format!("{base}/entity/{}", h.id),
            "display": {},
            "match": {"type": h.matched.name(), "text": h.text},
        });
        // An ID is in no language, and Wikibase names none for it.
        if h.matched != Matched::Id {
            entry["match"]["language"] = json!(h.lang);
        }
        if let Some(l) = &h.label {
            entry["label"] = json!(l.1);
            entry["display"]["label"] = json!({"value": l.1, "language": l.0});
        }
        if let Some(d) = &h.description {
            entry["description"] = json!(d.1);
            entry["display"]["description"] = json!({"value": d.1, "language": d.0});
        }
        if h.matched != Matched::Label {
            entry["aliases"] = json!([h.text]);
        }
        results.push(entry);
    }
    let mut body = json!({
        "searchinfo": {"search": search},
        "search": Value::Array(results),
        "success": 1,
    });
    if more {
        body["search-continue"] = json!(offset + limit);
    }
    Ok(ApiResponse::ok(body))
}

/// A search that finds nothing, in the shape of one that does: what a private tenant
/// answers those outside it (09 §4.7).
fn nothing_found(search: &str) -> ApiResponse {
    ApiResponse::ok(json!({
        "searchinfo": {"search": search},
        "search": [],
        "success": 1,
    }))
}

/// The namespaces a page search covers and the text it looks for: `asked` (`None` for
/// the main namespace, an empty list for every namespace that holds document pages),
/// unless the text begins with a namespace prefix, which picks that namespace, as in
/// MediaWiki. `None` when the text is not a title here. The entity namespaces hold no
/// document pages and are never among them; nor is a namespace hidden from the caller.
fn page_scope(
    site: &Site,
    hidden: &Hidden,
    search: &str,
    asked: Option<Vec<i32>>,
) -> Option<(Vec<i32>, String)> {
    use scatter_wikitext::{Title, parse_target};

    // The tenant's table, its own namespaces included (0008 A54).
    let holds_pages = |ns: i32| {
        site.holds_pages(ns)
            && site
                .namespaces
                .get(ns)
                .is_some_and(|n| !n.is_entity_namespace())
    };
    let mut namespaces: Vec<i32> = match asked {
        None => vec![0],
        Some(list) if list.is_empty() => site.namespaces.iter().map(|n| n.id).collect(),
        Some(list) => list,
    };
    // A namespace prefix in the text picks that namespace; the text is what follows it.
    let t = parse_target(search, &site.config, &Title::new(0, ""))?;
    if t.title.interwiki.is_some() {
        return None;
    }
    if t.title.namespace != 0 || search.trim_start().starts_with(':') {
        namespaces = vec![t.title.namespace];
    }
    namespaces.retain(|&ns| holds_pages(ns) && !hidden.namespaces.contains(&ns));
    namespaces.sort_unstable();
    namespaces.dedup();
    Some((namespaces, t.title.text))
}

/// Whether `search` is the title of the page `hit`, whatever its case: what makes a page
/// a Go to (19 §2.1).
#[must_use]
pub fn names_page(site: &Site, search: &str, hit: &PageHit) -> bool {
    use scatter_wikitext::{Title, parse_target};
    parse_target(search, &site.config, &Title::new(0, "")).is_some_and(|t| {
        t.title.interwiki.is_none()
            && t.title.namespace == hit.ns
            && t.title.text.to_lowercase() == hit.title.to_lowercase()
    })
}

/// The document pages whose title begins with `search`, a case-insensitive prefix on
/// `view.page` (03 §11.2), from `offset`, at most `limit`; and whether there are more.
/// `namespaces` as `page_scope` reads them. An exact title comes first, then shorter
/// titles before longer, so that the closest match leads.
///
/// # Errors
///
/// The database's.
#[allow(clippy::too_many_arguments)]
pub async fn page_title_hits(
    db: &tokio_postgres::Client,
    tenant: &str,
    site: &Site,
    hidden: &Hidden,
    search: &str,
    namespaces: Option<Vec<i32>>,
    limit: u32,
    offset: u32,
) -> Result<(Vec<PageHit>, bool), tokio_postgres::Error> {
    let Some((namespaces, prefix)) = page_scope(site, hidden, search, namespaces) else {
        return Ok((Vec::new(), false));
    };
    triplespace_projections::queries::pages::title_hits(
        db,
        tenant,
        hidden,
        &namespaces,
        &prefix,
        limit,
        offset,
    )
    .await
}

/// A `|` list of namespace numbers; `*` is the empty list, which stands for every
/// namespace; `None` when the parameter is absent.
fn namespace_param(ctx: &Ctx, name: &str) -> Result<Option<Vec<i32>>, ApiError> {
    match ctx.params.get(name) {
        None | Some("") => Ok(None),
        Some("*") => Ok(Some(Vec::new())),
        Some(list) => list
            .split('|')
            .map(|n| n.parse().map_err(|_| ApiError::bad_value(name, n)))
            .collect::<Result<Vec<i32>, _>>()
            .map(Some),
    }
}

/// Runs `list=prefixsearch` (compat §3.3; 0010 §3; 0052 §6): the best-matching document
/// page titles for what a reader has typed ([`page_title_hits`]). `psnamespace` (a `|`
/// list, `*` for every namespace that holds pages, `0` by default) is ignored when
/// `pssearch` begins with a namespace prefix, as in MediaWiki. The entity namespaces hold
/// no document pages, so they are never searched: entities are found with
/// `wbsearchentities`. Pages a confidential restriction hides from the caller are not
/// listed (09 §5.3).
pub async fn prefixsearch(
    ctx: &Ctx,
    query: &mut serde_json::Map<String, Value>,
    body: &mut serde_json::Map<String, Value>,
) -> Result<(), ApiError> {
    ctx.caller.require("read")?;
    let search = ctx.params.required("pssearch")?.to_string();
    let limit = u32::try_from(ctx.params.int("pslimit", 10, 1, 500)?).unwrap_or(10);
    let offset = u32::try_from(ctx.params.int("psoffset", 0, 0, 10_000)?).unwrap_or(0);
    let namespaces = namespace_param(ctx, "psnamespace")?;
    let site = Site::load(ctx).await?;
    let hidden = crate::pages::hidden(ctx).await?;
    let (hits, more) = bounded(ctx.db(), ctx.app.pools(), async {
        Ok(page_title_hits(
            ctx.db(),
            &ctx.tenant.slug,
            &site,
            &hidden,
            &search,
            namespaces,
            limit,
            offset,
        )
        .await?)
    })
    .await?;
    if more {
        body.insert(
            "continue".into(),
            json!({"psoffset": offset + limit, "continue": "-||"}),
        );
    }
    let out = hits
        .iter()
        .map(|h| {
            json!({
                "ns": h.ns,
                "title": site.prefixed(h.ns, &h.title),
                "pageid": h.page_id,
            })
        })
        .collect();
    query.insert("prefixsearch".into(), Value::Array(out));
    Ok(())
}

/// The words of a search text, lower-cased: what a snippet marks.
fn words(search: &str) -> Vec<String> {
    search
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// A page's stored wikitext as plain words, roughly, for a snippet: tags, link brackets
/// and targets (`[[a|b]]` is `b`), quote marks of emphasis, heading marks and template
/// braces are taken out. Not a rendering: a template call leaves its name and arguments.
#[must_use]
pub fn plain(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let starts = |i: usize, what: &str| {
        what.chars()
            .enumerate()
            .all(|(n, c)| chars.get(i + n) == Some(&c))
    };
    while i < chars.len() {
        let c = chars[i];
        if c == '<' {
            // A tag, where it closes on the line and soon.
            let close = chars[i..]
                .iter()
                .take(300)
                .position(|&x| x == '>' || x == '\n');
            if let Some(n) = close.filter(|&n| chars[i + n] == '>') {
                i += n + 1;
                continue;
            }
        }
        if starts(i, "[[") {
            // What the link shows: the text after the last `|` before `]]`, or the target.
            let end = (i + 2..chars.len().saturating_sub(1))
                .take(300)
                .find(|&n| chars[n] == ']' && chars[n + 1] == ']');
            if let Some(end) = end {
                let inner: String = chars[i + 2..end].iter().collect();
                out.push_str(inner.rsplit('|').next().unwrap_or(&inner));
                i = end + 2;
                continue;
            }
        }
        if starts(i, "''") || starts(i, "{{") || starts(i, "}}") || starts(i, "==") {
            while i < chars.len() && chars[i] == c {
                i += 1;
            }
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

/// About how many characters of a text a snippet shows.
const SNIPPET_CHARS: usize = 200;

/// A snippet of `text` around the first of `words` it holds, as MediaWiki's: HTML, the
/// text escaped and each word found wrapped in `<span class="searchmatch">`. The start
/// of the text where it holds none. With `prefix`, a word that begins with one of `words`
/// is found, as a term or title that matched by its prefix was; without, only the word
/// itself, as the text index matches. The text is the stored source; the fallback does
/// not render it.
#[must_use]
pub fn snippet(text: &str, words: &[String], prefix: bool) -> String {
    // Each run of letters and digits with where it starts, in characters.
    let chars: Vec<char> = text.chars().collect();
    let is_word = |c: char| c.is_alphanumeric();
    let hit = |from: usize, to: usize| {
        let w: String = chars[from..to]
            .iter()
            .flat_map(|c| c.to_lowercase())
            .collect();
        if prefix {
            words.iter().any(|x| w.starts_with(x.as_str()))
        } else {
            words.contains(&w)
        }
    };
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if is_word(chars[i]) {
            let from = i;
            while i < chars.len() && is_word(chars[i]) {
                i += 1;
            }
            runs.push((from, i));
        } else {
            i += 1;
        }
    }
    let first = runs.iter().find(|(a, b)| hit(*a, *b)).map_or(0, |r| r.0);
    // A window that begins a little before the first word found, at a word's start.
    let mut from = first.saturating_sub(SNIPPET_CHARS / 4);
    while from > 0 && from < chars.len() && is_word(chars[from - 1]) {
        from -= 1;
    }
    let mut to = (from + SNIPPET_CHARS).min(chars.len());
    while to < chars.len() && is_word(chars[to]) {
        to += 1;
    }
    let escape = |out: &mut String, c: char| match c {
        '&' => out.push_str("&amp;"),
        '<' => out.push_str("&lt;"),
        '>' => out.push_str("&gt;"),
        '"' => out.push_str("&quot;"),
        '\n' | '\r' | '\t' => out.push(' '),
        c => out.push(c),
    };
    let mut out = String::new();
    let mut at = from;
    for &(a, b) in runs.iter().filter(|(a, b)| *a >= from && *b <= to) {
        if !hit(a, b) {
            continue;
        }
        chars[at..a].iter().for_each(|c| escape(&mut out, *c));
        out.push_str("<span class=\"searchmatch\">");
        chars[a..b].iter().for_each(|c| escape(&mut out, *c));
        out.push_str("</span>");
        at = b;
    }
    chars[at..to].iter().for_each(|c| escape(&mut out, *c));
    out.trim().to_string()
}

/// The namespace of each entity type the fallback searches.
const ENTITY_KINDS: [(&str, i32); 3] = [("item", 120), ("property", 122), ("domain", 210)];

/// Runs `list=search` (compat §3.3; 03 §11.2, §11.6): full text over document pages,
/// and entities by their terms.
///
/// - `srnamespace` (a `|` list, `*` for every namespace that holds document pages, `0`
///   by default) says where; a namespace prefix at the start of `srsearch` picks that
///   namespace for pages, as in MediaWiki.
/// - **Pages** match where their title or latest text holds every word of `srsearch`
///   (`view.page_text`; quoted phrases, `or` and `-word` as `websearch_to_tsquery` reads
///   them), or where their title begins with it. Redirects are not listed. An exact
///   title leads, then titles that begin with the text, then by how well the words
///   match, the title's words above the text's. `srwhat=title` matches titles alone,
///   `srwhat=text` the words alone.
/// - **Entities**, for an entity namespace named in `srnamespace` (`*` does not name
///   them, as in `list=prefixsearch`), match by a prefix of a label or alias in `uselang`
///   and its fallbacks ([`entity_hits`]), and are listed before pages; their snippet is
///   the label and description.
/// - A page's snippet is cut from its stored text with the commonest markup taken out
///   ([`plain`]); the fallback does not render the page.
/// - `srprop`: `size`, `wordcount`, `timestamp`, `snippet` (the default four) and
///   `titlesnippet`. `srinfo=totalhits` (the default) counts the pages that match.
/// - What a confidential restriction hides from the caller is not listed (09 §5.3).
#[allow(clippy::too_many_lines)]
pub async fn search(
    ctx: &Ctx,
    query: &mut serde_json::Map<String, Value>,
    body: &mut serde_json::Map<String, Value>,
) -> Result<(), ApiError> {
    ctx.caller.require("read")?;
    let text = ctx.params.required("srsearch")?.to_string();
    let limit = u32::try_from(ctx.params.int("srlimit", 10, 1, 500)?).unwrap_or(10);
    let offset = u32::try_from(ctx.params.int("sroffset", 0, 0, 10_000)?).unwrap_or(0);
    let what = ctx.params.get("srwhat").unwrap_or("").to_string();
    if !matches!(what.as_str(), "" | "text" | "title" | "nearmatch") {
        return Err(ApiError::bad_value("srwhat", &what));
    }
    let props: Vec<String> = match ctx.params.get("srprop") {
        None => ["size", "wordcount", "timestamp", "snippet"]
            .map(String::from)
            .to_vec(),
        Some(p) => p.split('|').map(str::to_string).collect(),
    };
    let prop = |name: &str| props.iter().any(|p| p == name);
    let asked = namespace_param(ctx, "srnamespace")?;
    let site = Site::load(ctx).await?;
    let hidden = crate::pages::hidden(ctx).await?;
    let wanted = u32::try_from(u64::from(offset) + u64::from(limit) + 1).unwrap_or(u32::MAX);
    let mut results: Vec<Value> = Vec::new();
    let mut total: i64 = 0;

    // Entities, for the entity namespaces asked for.
    let types: Vec<String> = ENTITY_KINDS
        .iter()
        .filter(|(_, ns)| asked.as_ref().is_some_and(|list| list.contains(ns)))
        .map(|(t, _)| (*t).to_string())
        .collect();
    if !types.is_empty() && what != "text" {
        let chain = language_chain(ctx.params.get("uselang").unwrap_or(&site.lang), false);
        let (hits, _) = entity_hits(
            ctx.db(),
            &ctx.tenant.slug,
            &hidden,
            &chain,
            &text,
            &types,
            None,
            wanted,
            0,
        )
        .await?;
        total += i64::try_from(hits.len()).unwrap_or(0);
        for h in hits {
            let ns = ENTITY_KINDS
                .iter()
                .find(|(t, _)| *t == h.entity_type)
                .map_or(120, |(_, ns)| *ns);
            let mut entry = json!({"ns": ns, "title": hit_title(&h), "pageid": h.page_id});
            let label = h.label.as_ref().map_or(h.text.as_str(), |l| l.1.as_str());
            if prop("snippet") {
                let shown = match &h.description {
                    Some(d) => format!("{label}: {}", d.1),
                    None => label.to_string(),
                };
                entry["snippet"] = json!(snippet(&shown, &words(&text), true));
            }
            if prop("titlesnippet") {
                entry["titlesnippet"] = json!(snippet(label, &words(&text), true));
            }
            results.push(entry);
        }
    }

    // Pages, by their words and by their title.
    let scope = page_scope(&site, &hidden, &text, asked.clone());
    if let Some((namespaces, rest)) = scope.filter(|(n, _)| !n.is_empty() && !hidden.every_page()) {
        // The words asked for: all of the text, or what follows a namespace prefix.
        let asked_text = if rest.to_lowercase() == text.trim().to_lowercase() {
            text.clone()
        } else {
            text.split_once(':')
                .map_or(text.as_str(), |(_, r)| r)
                .trim()
                .to_string()
        };
        let rows = triplespace_projections::queries::pages::text_hits(
            ctx.db(),
            &ctx.tenant.slug,
            &hidden,
            &triplespace_projections::queries::pages::TextSearch {
                namespaces: &namespaces,
                words: &asked_text,
                title: &rest,
                in_text: what != "title" && what != "nearmatch",
                in_title: what != "text",
                limit: i64::from(wanted),
            },
        )
        .await?;
        let marked = words(&asked_text);
        for r in &rows {
            let (ns, title) = (r.ns, &r.title);
            let stored = r
                .text
                .as_ref()
                .map(|b| String::from_utf8_lossy(b).into_owned());
            let mut entry = json!({
                "ns": ns,
                "title": site.prefixed(ns, title),
                "pageid": r.page_id,
            });
            if prop("size") {
                entry["size"] = json!(r.len.unwrap_or(0));
            }
            if prop("wordcount") {
                entry["wordcount"] = json!(
                    stored
                        .as_deref()
                        .map_or(0, |t| t.split_whitespace().count())
                );
            }
            if prop("timestamp")
                && let Some(at) = r.latest_at
            {
                let micros = at
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| u64::try_from(d.as_micros()).unwrap_or(0));
                entry["timestamp"] = json!(crate::entity_json::iso8601(micros));
            }
            if prop("snippet") {
                entry["snippet"] = json!(snippet(
                    &plain(stored.as_deref().unwrap_or("")),
                    &marked,
                    false
                ));
            }
            if prop("titlesnippet") {
                entry["titlesnippet"] = json!(snippet(&site.prefixed(ns, title), &marked, true));
            }
            results.push(entry);
        }
        total += rows.first().map_or(0, |r| r.total);
    }

    let more = results.len() > (offset + limit) as usize;
    let page: Vec<Value> = results
        .into_iter()
        .skip(offset as usize)
        .take(limit as usize)
        .collect();
    if more {
        body.insert(
            "continue".into(),
            json!({"sroffset": offset + limit, "continue": "-||"}),
        );
    }
    if ctx
        .params
        .get("srinfo")
        .is_none_or(|i| i.split('|').any(|p| p == "totalhits"))
    {
        query.insert("searchinfo".into(), json!({"totalhits": total}));
    }
    query.insert("search".into(), Value::Array(page));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // 0014 §8 (03 §11.6): the requested language and its fallbacks.
    #[test]
    fn a_language_chain_ends_with_mul_and_english() {
        assert_eq!(language_chain("de-at", false), ["de-at", "de", "mul", "en"]);
        assert_eq!(language_chain("en", false), ["en", "mul"]);
        assert_eq!(language_chain("de", true), ["de"]);
        assert_eq!(language_chain("mul", false), ["mul"]);
    }

    // 03 §11.6 (0014 A55): a text that is an ID, or ends in one, however cased.
    #[test]
    fn a_text_names_the_id_it_is_or_ends_in() {
        let first = |t: &str| searched_ids(t).first().cloned();
        for (text, id) in [
            ("Q42", "Q42"),
            (" q42 ", "Q42"),
            ("wdq42", "WDQ42"),
            ("Item:Q42", "Q42"),
            ("domain:Example.ORG", "domain:example.org"),
            ("(Q42)", "Q42"),
            ("Douglas Adams (Q42)", "Q42"),
            ("Douglas Adams q42", "Q42"),
        ] {
            assert_eq!(first(text).as_deref(), Some(id), "{text}");
        }
        for text in [
            "",
            "Douglas Adams",
            "see https://www.wikidata.org/wiki/Q42",
            "Q",
        ] {
            assert!(
                searched_ids(text).is_empty(),
                "{text}: {:?}",
                searched_ids(text)
            );
        }
        let address = searched_ids("https://www.wikidata.org/wiki/Q42");
        assert!(!address.iter().any(|id| id == "Q42"), "{address:?}");
    }

    #[test]
    fn a_snippet_marks_the_words_and_escapes_the_rest() {
        let s = snippet(
            "An <b>open</b> library & more",
            &words("Open LIBRARY"),
            false,
        );
        assert_eq!(
            s,
            "An &lt;b&gt;<span class=\"searchmatch\">open</span>&lt;/b&gt; \
             <span class=\"searchmatch\">library</span> &amp; more"
        );
        // Words are whole: `open` does not mark `opened`.
        assert_eq!(snippet("opened", &words("open"), false), "opened");
        // Unless the match was by prefix, as a label's or a title's is.
        assert_eq!(
            snippet("Seven", &words("sev"), true),
            "<span class=\"searchmatch\">Seven</span>"
        );
        // A long text is cut around the first word found.
        let long = format!("{} needle {}", "hay ".repeat(200), "straw ".repeat(200));
        let s = snippet(&long, &words("needle"), false);
        assert!(
            s.contains("<span class=\"searchmatch\">needle</span>"),
            "{s}"
        );
        assert!(s.chars().count() < 2 * SNIPPET_CHARS, "{s}");
        assert_eq!(snippet("", &words("x"), false), "");
    }

    #[test]
    fn plain_text_drops_the_commonest_markup() {
        assert_eq!(
            plain(
                "== Goals ==\n* '''Bold''' and [[Project:Home|home]], [[Help]] <span style=\"x\">in</span> {{t|a}}; 1 < 2"
            ),
            " Goals \n* Bold and home, Help in t|a; 1 < 2"
        );
        assert_eq!(plain("[[unclosed"), "[[unclosed");
    }
}
