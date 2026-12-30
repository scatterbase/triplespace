//! `action=query&export` and `exportnowrap` (0047 §8.1, §11; 21 §4.2; compat §5.4): the
//! current revisions of the page set (`titles=`, `pageids=`, `revids=`) as `Special:Export`
//! writes them, in MediaWiki XML, export schema 0.11, with what only Triplespace has written
//! as what MediaWiki has in its place ([`crate::mediawiki_xml`]). With `export` alone the XML is the
//! `query.export` string (under `*` in `formatversion=1`, as MediaWiki writes it); with
//! `exportnowrap` it is the whole response, as `text/xml`. `exportschema` is accepted;
//! 0.11 is the one written, and asking for 0.10 draws a warning. Export needs only
//! `read`, and the XML shows each revision as the export scope shows it to the caller
//! (01 §8). A page the caller may not know of is listed as missing, as one that does not
//! exist is.
//!
//! Also `list=categorymembers` (0038 §13), the listing `Special:Export`'s `addcat` adds
//! pages from: `cmtitle` (`Category:Name`, or the name), `cmlimit`; the members by sort
//! key, those the caller may read, as `view.page_category` keeps them. `cmtype`,
//! `cmsort`, continuation and the rest of MediaWiki's parameters are not built.

use serde_json::{Map, Value, json};
use triplespace_projections::pages::TenantNames;
use triplespace_rdf::bundle::Reader;
use triplespace_rdf::portable;
use triplespace_rdf::records::BuildError;
use triplespace_rdf::xml;

use crate::api::Ctx;
use crate::mediawiki_xml::Planned;
use crate::modules::pageset;
use crate::response::{ApiError, ApiResponse};

/// `export`: the XML of the page set's current revisions.
#[allow(clippy::too_many_lines)]
pub async fn export(
    ctx: &mut Ctx,
    query: &mut Map<String, Value>,
    response: &mut ApiResponse,
) -> Result<(), ApiError> {
    ctx.caller.require("read")?;
    if let Some(schema) = ctx.params.get("exportschema")
        && schema != "0.11"
    {
        response.warn(
            "query",
            &format!("Export schema {schema} is not written; the export is schema 0.11."),
        );
    }
    let site = crate::pages::Site::load(ctx).await?;
    // The query has listed it by now, with what names no page.
    let set = pageset::resolve(ctx, &site).await?;
    let mut selection = xml::Selection::default();
    for page in &set.pages {
        match &page.id {
            Some(id) => selection
                .entities
                .push((id.as_str().to_string(), page.title.clone())),
            None => selection.pages.push((page.page_id, page.title.clone())),
        }
    }
    let reader = Reader::new(ctx.db(), &ctx.tenant.slug, ctx.caller.effective.clone())
        .await
        .map_err(|_| {
            ApiError::new(
                "readapidenied",
                "You need read permission to use this module.",
            )
        })?;
    let (settings, _) =
        triplespace_accounts::settings::load(ctx.db(), Some(&ctx.tenant.slug)).await?;
    let text = |key: &str, or: &str| {
        settings
            .value(key)
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_else(|| or.to_string())
    };
    let sitename = text("site.name", &ctx.tenant.slug);
    let lang = text("site.language", "en");
    let limit = settings
        .value("export.sync_revisions")
        .and_then(|v| v.as_u64())
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(5000);
    let mut names = TenantNames::load(ctx.db(), &ctx.tenant.slug)
        .await
        .map_err(ApiError::internal)?;
    names.site_name = Some(sitename.clone());
    let base = format!(
        "{}/wiki/{}",
        ctx.tenant.public_base.trim_end_matches('/'),
        scatter_titles::underscored(&names.main_page())
    );
    let site_info = xml::site_info(
        &names,
        &lang,
        &sitename,
        &ctx.tenant.slug.replace('-', "_"),
        &base,
        &ctx.app.config().generator,
    );
    portable::select_talk(
        ctx.db(),
        &ctx.tenant.slug,
        &reader.viewer.hidden,
        &mut selection,
    )
    .await
    .map_err(ApiError::internal)?;
    let plan = match xml::plan(
        ctx.db(),
        &ctx.tenant.slug,
        &reader,
        &selection,
        site_info,
        limit,
    )
    .await
    {
        Ok(x) => x,
        Err(e @ BuildError::TooLarge { .. }) => {
            return Err(ApiError::new("export-too-large", e.to_string()));
        }
        Err(e) => return Err(ApiError::internal(e)),
    };
    let planned = Planned {
        plan,
        reader,
        registry: ctx
            .app
            .registry_for(ctx.db(), &ctx.tenant.slug)
            .await
            .map_err(ApiError::internal)?,
        base: ctx.tenant.public_base.clone(),
        now: crate::edit::now_micros(),
    };
    let document = planned
        .document(ctx.db(), ctx.app.order())
        .await
        .map_err(ApiError::internal)?;
    let xml = String::from_utf8_lossy(&document).into_owned();
    ctx.cache_class = crate::http_cache::Keep::Private;
    if ctx.params.flag("exportnowrap") {
        response.raw = Some(("text/xml; charset=utf-8", xml));
        return Ok(());
    }
    if ctx.formatversion == 2 {
        query.insert("export".into(), json!(xml));
    } else {
        query.insert("export".into(), json!({"*": xml}));
    }
    Ok(())
}

/// The Category namespace.
const NS_CATEGORY: i32 = 14;
/// The File namespace.
const NS_FILE: i32 = 6;

/// MediaWiki's `cmtype` of a member, from its namespace.
fn member_type(ns: i32) -> &'static str {
    match ns {
        NS_CATEGORY => "subcat",
        NS_FILE => "file",
        _ => "page",
    }
}

/// `cmcontinue` for the page after a member: its sort key in hex, and its page ID.
fn continue_after(sortkey: &str, page_id: u64) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(sortkey.len() * 2 + 21);
    for b in sortkey.bytes() {
        let _ = write!(out, "{b:02x}");
    }
    let _ = write!(out, "|{page_id}");
    out
}

/// The member a `cmcontinue` names, or `None` for one this module did not write.
fn continued(token: &str) -> Option<(String, u64)> {
    let (hex, id) = token.split_once('|')?;
    if hex.len() % 2 != 0 || !hex.is_ascii() {
        return None;
    }
    let bytes = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).ok())
        .collect::<Option<Vec<u8>>>()?;
    Some((String::from_utf8(bytes).ok()?, id.parse().ok()?))
}

/// What a `list=categorymembers` request asks for besides its category.
struct Asked {
    limit: usize,
    namespaces: Option<Vec<i32>>,
    types: Vec<String>,
    after: Option<(String, u64)>,
}

/// Reads `cmlimit`, `cmnamespace`, `cmtype` and `cmcontinue`.
fn asked(ctx: &Ctx) -> Result<Asked, ApiError> {
    let limit = match ctx.params.get("cmlimit") {
        None => 10,
        Some("max") => 500,
        Some(v) => v
            .parse::<usize>()
            .map_err(|_| ApiError::bad_value("cmlimit", v))?
            .clamp(1, 500),
    };
    let namespaces = match ctx.params.get("cmnamespace") {
        None | Some("*") => None,
        Some(_) => Some(
            ctx.params
                .list("cmnamespace")
                .iter()
                .map(|n| {
                    n.parse::<i32>()
                        .map_err(|_| ApiError::bad_value("cmnamespace", n))
                })
                .collect::<Result<Vec<_>, _>>()?,
        ),
    };
    let types = ctx.params.list("cmtype");
    if let Some(bad) = types
        .iter()
        .find(|t| !["page", "subcat", "file"].contains(&t.as_str()))
    {
        return Err(ApiError::bad_value("cmtype", bad));
    }
    let after = match ctx.params.get("cmcontinue").filter(|t| !t.is_empty()) {
        None => None,
        Some(token) => Some(continued(token).ok_or_else(|| {
            ApiError::new(
                "badcontinue",
                "Invalid continue param. You should pass the original value returned by the previous query.",
            )
        })?),
    };
    Ok(Asked {
        limit,
        namespaces,
        types,
        after,
    })
}

/// `list=categorymembers`, and `generator=categorymembers` with `generator`, which lists
/// titles whatever `cmprop` says (0038 §13, A19).
///
/// `cmtitle` names the category, in the Category namespace by any of the site's names
/// for it; anything else is MediaWiki's `invalidcategory`. Members come by sort key and
/// then page ID, `cmlimit` at a time, and `cmcontinue` resumes after the last one listed.
/// `cmnamespace` and `cmtype` (`page`, `subcat`, `file`) narrow the members; `cmprop`
/// takes `ids`, `title` and `type`. A page the caller may not read is not a member.
// not built yet (0038 §13): `cmpageid`, `cmsort=timestamp`, `cmdir`, the `cmstart…` and
// `cmend…` bounds, and `cmprop=sortkey|sortkeyprefix|timestamp`.
pub async fn categorymembers(
    ctx: &Ctx,
    query: &mut Map<String, Value>,
    body: &mut Map<String, Value>,
    generator: bool,
) -> Result<(), ApiError> {
    ctx.caller.require("read")?;
    let title = ctx.params.required("cmtitle")?;
    let Asked {
        limit,
        namespaces,
        types,
        mut after,
    } = asked(ctx)?;
    let site = crate::pages::Site::load(ctx).await?;
    let Some(category) =
        crate::pages::resolve_title(&site, title).filter(|t| t.namespace() == NS_CATEGORY)
    else {
        return Err(ApiError::new(
            "invalidcategory",
            "The category name you entered is not valid.",
        ));
    };
    let props = ctx.params.list("cmprop");
    let shows = |p: &str| {
        if generator || props.is_empty() {
            p != "type"
        } else {
            props.iter().any(|x| x == p)
        }
    };
    let hidden = crate::pages::hidden(ctx).await?;
    let batch = i64::try_from(limit).unwrap_or(500) + 1;
    let mut rows: Vec<Value> = Vec::new();
    // What resumes after the last member listed, and whether one more would follow it.
    let mut last = None;
    let mut more = false;
    'pages: loop {
        let members = xml::category_members_after(
            ctx.db(),
            &ctx.tenant.slug,
            &category,
            after.as_ref().map(|(key, id)| (key.as_str(), *id)),
            batch,
        )
        .await
        .map_err(ApiError::internal)?;
        let full = i64::try_from(members.len()).unwrap_or(i64::MAX) == batch;
        for m in members {
            after = Some((m.sortkey.clone(), m.page_id));
            let kind = member_type(m.ns);
            if hidden.page(m.ns, m.page_id)
                || namespaces.as_ref().is_some_and(|n| !n.contains(&m.ns))
                || (!types.is_empty() && !types.iter().any(|t| t == kind))
            {
                continue;
            }
            if rows.len() == limit {
                more = true;
                break 'pages;
            }
            let mut row = Map::new();
            if shows("ids") {
                row.insert("pageid".into(), json!(m.page_id));
            }
            if shows("title") {
                row.insert("ns".into(), json!(m.ns));
                row.insert("title".into(), json!(site.prefixed(m.ns, &m.title)));
            }
            if shows("type") {
                row.insert("type".into(), json!(kind));
            }
            rows.push(Value::Object(row));
            last = Some(continue_after(&m.sortkey, m.page_id));
        }
        if !full {
            break;
        }
    }
    if let (true, Some(token)) = (more, last) {
        body.insert(
            "continue".into(),
            json!({"cmcontinue": token, "continue": "-||"}),
        );
    }
    query.insert("categorymembers".into(), Value::Array(rows));
    Ok(())
}
