//! The `t:` key of L1 (03 §12.1, §4.3; 0014 §4): a mirrored entity's label and description
//! in one language that `view.term` does not hold, which otherwise means composing the
//! whole entity from its record to read one label.
//!
//! - **The key** is `c{epoch}::t:{lang}:{id}:{gen}:-:{ver}`, the shared row's generation
//!   and version: the languages `view.term` leaves out are read from a mirrored entity's
//!   record, for a tenant with no row of its own, which reads the shared view (03 §7), so
//!   one entry serves every such tenant (03 §9.4). The public form: who may read the
//!   entity is decided on every read.
//! - **The value** is the label and the description in that language, either absent, so a
//!   language the record has nothing in is known as such.
//! - **On a miss** the entity's composition comes through its `e:` entry
//!   ([`crate::entity_cache`]), with its single flight and lock, and every language asked
//!   for of it is written at once, so the next read of any of them is a hit.
//! - The entries asked for in one request are read in one round trip.

use std::collections::BTreeMap;
use std::time::Duration;

use scatter_wikibase_model::id::EntityId;
use serde::{Deserialize, Serialize};
use triplespace_cache::Key;
use triplespace_cache::key::{Generation, Segment, Ver};

use crate::app::App;
use triplespace_projections::common::Partitions;

/// The `t:` key's TTL ceiling (03 §12.1).
pub const TTL: Duration = Duration::from_hours(24);

/// What `t:` keeps of an entity in one language.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Terms {
    /// The label, where the record has one in the language.
    pub label: Option<String>,
    /// The description, likewise.
    pub description: Option<String>,
}

/// The `t:` key of `id` in `lang`, from its shared row's generation and version.
#[must_use]
pub fn key_of(cache_epoch: i64, lang: &str, id: &EntityId, generation: i32, version: i64) -> Key {
    Key::terms(
        cache_epoch,
        &Segment::new(lang),
        id,
        &Generation::row(generation),
        &Ver::row(version),
    )
}

/// Each entity's terms in each language asked of it, as the shared view has them: from L1
/// where it holds them all, else from the entity's composition, then kept. An entity no
/// shared row holds is left out.
///
/// # Errors
///
/// The database's.
pub async fn shared_terms<R: Partitions>(
    app: &App,
    db: &tokio_postgres::Client,
    reader: &R,
    asked: &[(EntityId, Vec<String>)],
) -> Result<BTreeMap<String, BTreeMap<String, Terms>>, String> {
    let mut out = BTreeMap::new();
    if asked.is_empty() {
        return Ok(out);
    }
    let l1 = app.l1();
    let ids: Vec<String> = asked
        .iter()
        .map(|(id, _)| id.as_str().to_string())
        .collect();
    let versions = if l1.configured() {
        triplespace_projections::read::versions(db, "", &ids).await?
    } else {
        BTreeMap::new()
    };
    // Every entry asked for, in one round trip.
    let mut keys = Vec::new();
    let mut at = Vec::new();
    for (id, langs) in asked {
        let Some(row) = versions
            .get(id.as_str())
            .and_then(|rows| rows.iter().find(|v| v.0.is_empty()))
        else {
            continue;
        };
        for lang in langs {
            keys.push(key_of(l1.epoch(), lang, id, row.2, row.1));
            at.push((id.as_str(), lang.as_str()));
        }
    }
    let found = Box::pin(l1.get_many(&keys)).await;
    let mut missing: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
    for ((id, lang), body) in at.iter().zip(found) {
        match body.and_then(|b| serde_json::from_slice::<Terms>(&b).ok()) {
            Some(t) => {
                out.entry((*id).to_string())
                    .or_insert_with(BTreeMap::new)
                    .insert((*lang).to_string(), t);
            }
            None => {
                missing.insert(id);
            }
        }
    }
    // An entity with any language missing is read whole, through its `e:` entry, and
    // every language asked of it kept.
    for (id, langs) in asked {
        let unkept = !l1.configured() || !versions.contains_key(id.as_str());
        if !unkept && !missing.contains(id.as_str()) {
            continue;
        }
        let Some(composed) = crate::entity_cache::composed_in(app, db, reader, "", id).await?
        else {
            continue;
        };
        let row = versions
            .get(id.as_str())
            .and_then(|rows| rows.iter().find(|v| v.0.is_empty()));
        let mut terms = BTreeMap::new();
        for lang in langs {
            let t = Terms {
                label: composed.entity.labels.get(lang).cloned(),
                description: composed.entity.descriptions.get(lang).cloned(),
            };
            if let Some(row) = row
                && let Ok(body) = serde_json::to_vec(&t)
            {
                let k = key_of(l1.epoch(), lang, id, row.2, row.1);
                let _ = Box::pin(l1.set(&k, &body, TTL)).await;
            }
            terms.insert(lang.clone(), t);
        }
        out.insert(id.as_str().to_string(), terms);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::key_of;
    use scatter_wikibase_model::id::EntityId;

    // 03 §9.4, §12.1: a shared key, of the shared row's generation and version.
    #[test]
    fn a_term_key_is_shared() {
        let q42 = EntityId::parse("Q42").unwrap();
        assert_eq!(
            key_of(3, "nds", &q42, 1, 20).as_str(),
            "c3::t:nds:Q42:1:-:20"
        );
    }
}
