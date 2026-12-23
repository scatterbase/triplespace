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
    Named { key: String, name: Option<String> },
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

    /// Whether the viewer may not see who this is.
    #[must_use]
    pub fn is_hidden(&self) -> bool {
        self.0 == Shown::Hidden
    }
}

impl Viewer {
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
        let mut names: HashMap<String, Option<String>> =
            queries::actors::names_here_or_shared(client, &self.tenant, keys)
                .await
                .map_err(|e| crate::common::describe(&e))?
                .into_iter()
                .collect();
        Ok(keys
            .iter()
            .map(|key| {
                let shown = if hidden.contains(key) {
                    Shown::Hidden
                } else {
                    Shown::Named {
                        key: key.clone(),
                        name: names.remove(key).flatten(),
                    }
                };
                (key.clone(), ShownActor(shown))
            })
            .collect())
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
