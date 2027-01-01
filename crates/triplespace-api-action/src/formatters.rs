//! Formatter URLs (06 §1.2; 0003 A28): which properties play `formatter-url` on a tenant, and
//! the formatter URL each of some properties has for its external identifiers.
//!
//! An entity page asks for those of every identifier property it shows, so what a property
//! has is held in the process under the property's version ([`crate::l0::L0`]), and a page
//! whose properties have not changed reads their versions alone, in one query.

use std::collections::BTreeMap;

use scatter_log_postgres::PgClient;
use scatter_providers::Registry;
use scatter_wikibase_model::id::EntityId;
use scatter_wikibase_shape::formatter;
use triplespace_projections::common::Partitions;
use triplespace_projections::roles::FORMATTER_URL;

use crate::app::App;

/// Wikidata's property `pid` in the mirrored form of each provider that copies Wikidata's
/// properties (06 §1.4).
pub fn mirrored(pid: &str) -> impl Iterator<Item = String> + '_ {
    Registry::default_registry()
        .providers()
        .iter()
        .filter(|p| p.slug == "wikidata")
        .map(move |p| format!("{}{pid}", p.code))
}

/// The properties that play `formatter-url` on a tenant: those it binds, in the order its
/// record names them, then Wikidata's in its mirrored form.
///
/// # Errors
///
/// The database's.
pub async fn playing<C: PgClient>(client: &C, tenant: &str) -> Result<Vec<EntityId>, String> {
    let mut out = triplespace_projections::roles::bound(client, tenant, FORMATTER_URL)
        .await
        .map_err(|e| e.to_string())?;
    for id in mirrored(formatter::WIKIDATA) {
        if let Ok(id) = EntityId::parse(&id)
            && !out.contains(&id)
        {
            out.push(id);
        }
    }
    Ok(out)
}

/// The formatter URL of each of `properties` that has one, by ID, in the public form: who may
/// read a property is the caller's to decide.
///
/// # Errors
///
/// The database's.
pub async fn of<R: Partitions>(
    app: &App,
    db: &tokio_postgres::Client,
    reader: &R,
    tenant: &str,
    properties: &[EntityId],
) -> Result<BTreeMap<String, String>, String> {
    let mut out = BTreeMap::new();
    if properties.is_empty() {
        return Ok(out);
    }
    let playing = playing(db, tenant).await?;
    let roles = playing
        .iter()
        .map(EntityId::as_str)
        .collect::<Vec<_>>()
        .join("|");
    let ids: Vec<String> = properties.iter().map(|p| p.as_str().to_string()).collect();
    let versions = triplespace_projections::read::versions(db, tenant, &ids).await?;
    let vis = crate::entity_cache::visibility_epoch(db, tenant).await?;
    for id in properties {
        // The key of the composition the URL is read from, with the roles it is read by.
        let Some(entry) = versions.get(id.as_str()).and_then(|rows| {
            crate::entity_cache::entry_of(app.l1().epoch(), tenant, id, rows, vis)
        }) else {
            continue;
        };
        let key = (entry.key.as_str().to_string(), roles.clone());
        let found = if let Some(held) = app.l0().formatter(&key).await {
            held
        } else {
            let found = crate::entity_cache::composed_in(app, db, reader, tenant, id)
                .await?
                .and_then(|c| formatter::of(&c.entity, &playing).map(str::to_string));
            app.l0().keep_formatter(key, found.clone()).await;
            found
        };
        if let Some(url) = found {
            out.insert(id.as_str().to_string(), url);
        }
    }
    Ok(out)
}
