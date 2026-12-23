//! An actor as a viewer may see it (09 §9.9; 0128 §1).
//!
//! [`ShownActor`] is the form of an actor a response holds. Its fields are private and the
//! [`Viewer`] is its only maker, so whether a name is hidden (09 §6.3) is decided here and a
//! serializer that holds a hidden actor has no key or name to write.

use std::collections::HashMap;

use scatter_log_postgres::PgClient;

use crate::acl_read::Viewer;
use crate::queries;

/// An actor as one viewer may see it: named, with its key and its name where it has one, or
/// hidden, with neither.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShownActor(Shown);

#[derive(Debug, Clone, PartialEq, Eq)]
enum Shown {
    Named {
        key: String,
        name: Option<String>,
        raw: Option<String>,
    },
    Hidden,
}

impl ShownActor {
    /// The actor's key; `None` for a hidden actor.
    #[must_use]
    pub fn key(&self) -> Option<&str> {
        match &self.0 {
            Shown::Named { key, .. } => Some(key),
            Shown::Hidden => None,
        }
    }

    /// The actor's name; `None` for a hidden actor and for one no row names.
    #[must_use]
    pub fn name(&self) -> Option<&str> {
        match &self.0 {
            Shown::Named { name, .. } => name.as_deref(),
            Shown::Hidden => None,
        }
    }

    /// What to show for the actor: its name, else what its source called it (0007 §4), else
    /// its key; `None` for a hidden actor.
    #[must_use]
    pub fn display(&self) -> Option<&str> {
        match &self.0 {
            Shown::Named { key, name, raw } => {
                Some(name.as_deref().or(raw.as_deref()).unwrap_or(key))
            }
            Shown::Hidden => None,
        }
    }

    /// Whether the viewer may not see who this is.
    #[must_use]
    pub fn is_hidden(&self) -> bool {
        self.0 == Shown::Hidden
    }
}

impl Viewer {
    /// A viewer that answers for actors alone ([`Viewer::actors`],
    /// [`Viewer::hidden_names`]): the principal on the tenant at an instant, with no index,
    /// so it filters no list. It is for a reader that is handed the principal and the index
    /// apart, as the thread readers are, until that reader takes the viewer.
    #[must_use]
    pub fn for_actors(
        tenant: &str,
        who: &scatter_actors::Effective,
        at: scatter_actors::Timestamp,
    ) -> Self {
        Self::with(tenant, who, at, 0, crate::acl_read::Hidden::NONE)
    }

    /// Each of these actors as the viewer may see it, by the key asked for. A name is the
    /// tenant's row's, else the instance's.
    ///
    /// # Errors
    ///
    /// The database's.
    pub async fn actors<C: PgClient>(
        &self,
        client: &C,
        keys: &[String],
    ) -> Result<HashMap<String, ShownActor>, String> {
        if keys.is_empty() {
            return Ok(HashMap::new());
        }
        let hidden = self.hidden_names(client, keys).await?;
        shown(client, &self.tenant, keys, &hidden).await
    }

    /// Each of these actors as a reader who may see no hidden name sees it: what a record
    /// every reader is shown may copy (09 §6.7; 0117 A6), whoever writes it.
    ///
    /// # Errors
    ///
    /// The database's.
    pub async fn actors_for_every_reader<C: PgClient>(
        &self,
        client: &C,
        keys: &[String],
    ) -> Result<HashMap<String, ShownActor>, String> {
        if keys.is_empty() {
            return Ok(HashMap::new());
        }
        let hidden =
            crate::acl_read::hidden_actors(client, &self.tenant, keys, |_| false, self.at).await?;
        shown(client, &self.tenant, keys, &hidden).await
    }

    /// One actor as the viewer may see it ([`Viewer::actors`]).
    ///
    /// # Errors
    ///
    /// The database's.
    pub async fn actor<C: PgClient>(&self, client: &C, key: &str) -> Result<ShownActor, String> {
        let key = key.to_string();
        let mut all = self.actors(client, std::slice::from_ref(&key)).await?;
        Ok(all.remove(&key).unwrap_or(ShownActor(Shown::Hidden)))
    }

    /// The actor a name (or a key) names, on the tenant before the instance; `None` where
    /// there is none and where the viewer may not see its name alike, so that a hidden
    /// account answers as no account does (0122 A7).
    ///
    /// # Errors
    ///
    /// The database's.
    pub async fn actor_named<C: PgClient>(
        &self,
        client: &C,
        name: &str,
    ) -> Result<Option<ShownActor>, String> {
        let Some((key, _)) = queries::actors::key_of(client, &self.tenant, name)
            .await
            .map_err(|e| crate::common::describe(&e))?
        else {
            return Ok(None);
        };
        Ok(Some(self.actor(client, &key).await?).filter(|a| !a.is_hidden()))
    }
}

/// The actors of `keys`, those in `hidden` as hidden and the rest with what their rows say.
async fn shown<C: PgClient>(
    client: &C,
    tenant: &str,
    keys: &[String],
    hidden: &std::collections::HashSet<String>,
) -> Result<HashMap<String, ShownActor>, String> {
    let names: HashMap<String, (Option<String>, Option<String>)> =
        queries::actors::names_here_or_shared(client, tenant, keys)
            .await
            .map_err(|e| crate::common::describe(&e))?
            .into_iter()
            .map(|(key, name, raw)| (key, (name, raw)))
            .collect();
    Ok(keys
        .iter()
        .map(|key| {
            let shown = if hidden.contains(key) {
                Shown::Hidden
            } else {
                // Read, not taken: a key asked for twice has its name both times.
                let (name, raw) = names.get(key).cloned().unwrap_or_default();
                Shown::Named {
                    key: key.clone(),
                    name,
                    raw,
                }
            };
            (key.clone(), ShownActor(shown))
        })
        .collect())
}
