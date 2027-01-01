//! The check of 06 §4.2, that a page is on one item, for the writes that put an earlier
//! state of an entity back: a rollback ([`crate::rollback`]) and the inverse of a job's
//! record ([`crate::revert`]). The Action API asks the same of what an edit sends (0026 A11).

use std::collections::{BTreeMap, BTreeSet};

use scatter_ingest::IngestError;
use scatter_normalize::ValueKey;
use scatter_providers::Registry;
use scatter_wikibase_changeset::Operation;
use scatter_wikibase_model::entity::Sitelink;
use scatter_wikibase_model::sites::SiteRegistry;
use triplespace_projections::PgCx;
use triplespace_projections::acl_read::Hidden;
use triplespace_projections::common::Partitions as _;
use triplespace_projections::entities::EntityProjection;
use triplespace_projections::sitelinks::holders;

/// A sitelink that cannot be given to an entity, since another has its page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Taken {
    /// The link.
    pub link: Sitelink,
    /// The item that has the page, whoever may read it: what tells it to a reader asks
    /// first (09 §5.3).
    pub by: String,
}

/// The first link `ops` would give the entity `key` to a page that another item of the
/// tenant's resolved view has, a mirror's items included (06 §4.2). A link the entity has
/// already is not asked about, nor one that its cluster shares.
///
/// It reads what is composed, in the unit of work that writes `ops`: of an edit of another
/// item that is not composed yet it knows nothing, as no edit's check does (0026 A11).
///
/// # Errors
///
/// The store's.
pub(crate) async fn taken(
    cx: &PgCx,
    tenant: &str,
    registry: &Registry,
    key: &str,
    ops: &[Operation],
) -> Result<Option<Taken>, IngestError> {
    let sites = SiteRegistry::default_registry();
    let mut given: BTreeMap<ValueKey, Sitelink> = BTreeMap::new();
    for op in ops {
        let Operation::Add { sitelinks, .. } = op else {
            continue;
        };
        for (site, patch) in sitelinks {
            let link = Sitelink {
                site: site.clone(),
                title: patch.title.clone(),
                badges: patch.badges.clone(),
                url: patch.url.clone(),
            };
            if let Some(url) = sites.sitelink_key(&link) {
                given.insert(url, link);
            }
        }
    }
    if given.is_empty() {
        return Ok(None);
    }
    let asked: Vec<ValueKey> = given.keys().cloned().collect();
    let order = EntityProjection::new(&[], registry);
    let held = holders(cx, &order, tenant, &Hidden::NONE, &asked)
        .await
        .map_err(IngestError::Store)?;
    let mut same = BTreeSet::from([key.to_string()]);
    if !held.is_empty() {
        let cluster = cx
            .membership(tenant, key)
            .await
            .map_err(IngestError::Store)?;
        same.extend(cluster.into_iter().flat_map(|m| m.members));
    }
    for (url, held) in held {
        if held.iter().any(|h| h.entity_id == key) {
            continue;
        }
        if let Some(other) = held.into_iter().find(|h| !same.contains(&h.entity_id))
            && let Some(link) = given.remove(&url)
        {
            return Ok(Some(Taken {
                link,
                by: other.entity_id,
            }));
        }
    }
    Ok(None)
}
