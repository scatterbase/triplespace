//! `action=purge` (11 §4.6; 0057 §14, A11): a reader asks for a page or an entity to be
//! served afresh.
//!
//! - `titles` and `pageids` name the targets, each a `|`-separated list, at most
//!   [`MAX_TARGETS`] together. A title in an entity namespace names its entity.
//! - Each target the caller may read has its `Cache-Tag` queued for purging (`ops.purge`,
//!   which the web tier or a CDN hook reads from `GET /purges`): `page:{page ID}` for a page,
//!   `entity:{ID}` for an entity.
//! - The remote pages and revisions a purged entity is or names in its statements have their
//!   cached titles dropped and read from their sites again (0110 A12), within the label
//!   cache's own limits.
//! - By `POST` and without a token, as in MediaWiki, for any principal with `read`. A target
//!   the caller may not read answers as a missing one does.
//! - Each target named is one act of the `parse` rate class (07 §6.2), readable or not, so
//!   the count tells a caller nothing; over the limit the request is `ratelimited`.
//! - `forcelinkupdate` and `forcerecursivelinkupdate` are accepted and do nothing yet,
//!   which a warning says.

use std::collections::BTreeSet;

use scatter_wikibase_ids::TriplespaceId as _;
use scatter_wikibase_model::id::EntityId;
use scatter_wikibase_model::statement::SnakKind;
use scatter_wikibase_model::value::DataValue;
use serde_json::{Value, json};

use crate::api::Ctx;
use crate::pages::{self, Site};
use crate::response::{ApiError, ApiResponse};
use crate::{edit, entity_json, rate};

/// The most targets one request names.
pub const MAX_TARGETS: usize = 50;

/// Whether an ID is a remote key (0110 §1), whose title the label cache keeps.
fn is_remote(id: &EntityId) -> bool {
    id.keyed_parts().is_some_and(|(t, _)| t == "remote")
}

/// The remote pages and revisions an entity is or names as values: those whose titles a
/// page about it shows.
fn remote_keys(
    id: &EntityId,
    current: Option<&triplespace_projections::read::Current>,
) -> Vec<EntityId> {
    let mut out = BTreeSet::new();
    if is_remote(id) {
        out.insert(id.as_str().to_string());
    }
    let statements = current
        .into_iter()
        .flat_map(|c| c.resolved.entity.statements.values().flatten());
    for statement in statements {
        for snak in statement.snaks() {
            if let SnakKind::Value(DataValue::EntityId(v)) = &snak.kind
                && is_remote(&v.id)
            {
                out.insert(v.id.as_str().to_string());
            }
        }
    }
    out.iter().filter_map(|s| EntityId::parse(s).ok()).collect()
}

/// An entity to purge: its namespace, its prefixed title and the remote keys whose titles
/// its page shows. `None` where there is no such entity or the caller may not read it.
async fn entity_target(
    ctx: &Ctx,
    hidden: &pages::Hidden,
    id: &EntityId,
) -> Result<Option<(i64, String, Vec<EntityId>)>, ApiError> {
    let current = edit::current(ctx, id).await?;
    let held = current.as_ref().map(pages::Held::of).unwrap_or_default();
    // A keyed entity exists because its key is valid (0009 §4); any other needs a record.
    let keyed = scatter_keyed::KeyedRegistry::default_registry().parse_id(id.as_str());
    if (current.is_none() && keyed.is_err()) || hidden.entity(id.as_str(), &held) {
        return Ok(None);
    }
    let entity_type = current.as_ref().map_or_else(
        || {
            scatter_wikibase_model::entity::EntityType::parse(
                id.keyed_parts().map_or("item", |(t, _)| t),
            )
        },
        |c| c.resolved.entity.entity_type.clone(),
    );
    let (ns, prefixed) = entity_json::title_of(id, &entity_type);
    Ok(Some((ns, prefixed, remote_keys(id, current.as_ref()))))
}

/// Queues the purge of each subject, by the tags its answers carry (03 §10.5; 0127 §2),
/// and reads again the titles of the remote pages named.
async fn finish(
    ctx: &Ctx,
    tenant: &str,
    subjects: &[crate::http_cache::Subject],
    mut remote: Vec<EntityId>,
) -> Result<(), ApiError> {
    triplespace_projections::purges::queue(
        ctx.db(),
        tenant,
        &crate::http_cache::tags_of(subjects),
        triplespace_projections::purges::Reason::Purge,
        None,
    )
    .await
    .map_err(ApiError::internal)?;
    // The titles of the remote pages the purged entities show, read again (0110 A12).
    remote.sort_by(|a, b| a.as_str().cmp(b.as_str()));
    remote.dedup();
    if !remote.is_empty() {
        triplespace_api_ingest::labels::forget_titles(&remote);
        let agent = format!(
            "Triplespace/{} ({}; labels)",
            env!("CARGO_PKG_VERSION"),
            ctx.app.config().farm.base
        );
        triplespace_api_ingest::labels::titles(ctx.db(), tenant, &remote, &agent).await;
    }
    Ok(())
}

/// `action=purge`.
pub async fn run(ctx: &mut Ctx) -> Result<ApiResponse, ApiError> {
    ctx.caller.require("read")?;
    // By POST, and with no token: a purge changes nothing a reader could not see (11 §4.6).
    if !ctx.params.posted {
        return Err(ApiError::new(
            "mustbeposted",
            "The module requires a POST request.",
        ));
    }
    let titles = ctx.params.list("titles");
    let pageids = ctx.params.list("pageids");
    if titles.is_empty() && pageids.is_empty() {
        return Err(ApiError::new(
            "missingparam",
            "One of the parameters \"titles\" and \"pageids\" is required.",
        ));
    }
    if titles.len() + pageids.len() > MAX_TARGETS {
        return Err(ApiError::new(
            "toomanyvalues",
            format!("At most {MAX_TARGETS} pages can be purged in one request."),
        ));
    }
    // Counted before any target is looked at, so a refusal says nothing about them.
    let named = titles.len() + pageids.len();
    let slug = ctx.tenant.slug.as_str();
    let charged = rate::charge(
        &ctx.app,
        rate::PARSE,
        slug,
        &ctx.caller,
        ctx.origin.client,
        named,
    );
    if let Err(wait) = charged.await {
        return Err(ApiError::new(
            "ratelimited",
            "You've exceeded your rate limit. Please wait some time and try again.",
        )
        .with("retry-after", json!(wait)));
    }
    for flag in ["forcelinkupdate", "forcerecursivelinkupdate"] {
        if ctx.params.flag(flag) {
            ctx.warn(
                "purge",
                format!("\"{flag}\" is not supported yet; the pages were purged without it."),
            );
        }
    }
    let site = Site::load(ctx).await?;
    let hidden = pages::hidden(ctx).await?;
    let tenant = ctx.tenant.slug.clone();
    let mut out: Vec<Value> = Vec::new();
    let mut subjects: Vec<crate::http_cache::Subject> = Vec::new();
    let mut remote: Vec<EntityId> = Vec::new();
    for title in &titles {
        // A title in an entity namespace is its entity (10 §3.3).
        if let Some(id) = pages::entity_of_title(&site, title) {
            match entity_target(ctx, &hidden, &id).await? {
                Some((ns, prefixed, keys)) => {
                    remote.extend(keys);
                    subjects.push(crate::http_cache::Subject::Entity(id.as_str().to_owned()));
                    out.push(json!({"ns": ns, "title": prefixed, "purged": true}));
                }
                None => out.push(json!({"title": title, "missing": true})),
            }
            continue;
        }
        let Some(t) = pages::resolve_title(&site, title) else {
            out.push(json!({"title": title, "invalid": true}));
            continue;
        };
        match pages::by_title(ctx.db(), &tenant, &hidden, t.namespace, &t.text).await? {
            Some(p) => {
                subjects.push(crate::http_cache::Subject::Page(p.page_id));
                out.push(
                    json!({"ns": p.ns, "title": site.prefixed(p.ns, &p.title), "purged": true}),
                );
            }
            None => out.push(json!({
                "ns": t.namespace, "title": site.prefixed(t.namespace, &t.text), "missing": true,
            })),
        }
    }
    for raw in &pageids {
        let Ok(n) = raw.parse::<u64>() else {
            return Err(ApiError::bad_value("pageids", raw));
        };
        match pages::by_id(ctx.db(), &tenant, &hidden, n).await? {
            Some(p) => {
                subjects.push(crate::http_cache::Subject::Page(p.page_id));
                out.push(
                    json!({"ns": p.ns, "title": site.prefixed(p.ns, &p.title), "purged": true}),
                );
            }
            None => out.push(json!({"pageid": n, "missing": true})),
        }
    }
    finish(ctx, &tenant, &subjects, remote).await?;
    Ok(ApiResponse::ok(
        json!({"batchcomplete": true, "purge": out}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    // 0110 A12: a purge reads again the title of the remote page an entity is.
    #[test]
    fn a_remote_entity_is_its_own_remote_key() {
        let id = EntityId::parse("remote:wikimedia:enwiki-p12").unwrap();
        let keys = remote_keys(&id, None);
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].as_str(), "remote:wikimedia:enwiki-p12");
        assert!(remote_keys(&EntityId::parse("Q6").unwrap(), None).is_empty());
        assert!(remote_keys(&EntityId::parse("domain:example.org").unwrap(), None).is_empty());
    }
}
