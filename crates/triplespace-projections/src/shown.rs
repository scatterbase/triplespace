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
        kind: Option<String>,
        iri: Option<String>,
    },
    Hidden,
}

impl ShownActor {
    /// An actor a row names, with what the row's own read of `view.actor` gave: for the
    /// feed, which reads the actor with the row and has asked the viewer.
    pub(crate) fn of_row(
        key: String,
        name: Option<String>,
        raw: Option<String>,
        kind: Option<String>,
        iri: Option<String>,
    ) -> Self {
        Self(Shown::Named {
            key,
            name,
            raw,
            kind,
            iri,
        })
    }

    /// The actor nobody is told of.
    #[must_use]
    pub fn hidden() -> Self {
        Self(Shown::Hidden)
    }

    /// A named actor made with no viewer asked: for a test's or a fixture's row, and for
    /// nothing that serves a request (09 §9.9).
    #[must_use]
    pub fn in_fixture(
        key: &str,
        name: Option<&str>,
        raw: Option<&str>,
        kind: Option<&str>,
    ) -> Self {
        Self(Shown::Named {
            key: key.to_string(),
            name: name.map(str::to_string),
            raw: raw.map(str::to_string),
            kind: kind.map(str::to_string),
            iri: None,
        })
    }

    /// What the actor's source called it (0007 §4): a surrogate's raw value.
    #[must_use]
    pub fn raw(&self) -> Option<&str> {
        match &self.0 {
            Shown::Named { raw, .. } => raw.as_deref(),
            Shown::Hidden => None,
        }
    }

    /// The actor's kind: `registered`, `temporary`, `bot`, `anonymous`, `imported`,
    /// `provider`, `federated`; `None` for a hidden actor and for one no row names.
    #[must_use]
    pub fn kind(&self) -> Option<&str> {
        match &self.0 {
            Shown::Named { kind, .. } => kind.as_deref(),
            Shown::Hidden => None,
        }
    }

    /// The actor's IRI; `None` for a hidden actor and for one no row names.
    #[must_use]
    pub fn iri(&self) -> Option<&str> {
        match &self.0 {
            Shown::Named { iri, .. } => iri.as_deref(),
            Shown::Hidden => None,
        }
    }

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
            Shown::Named { key, name, raw, .. } => {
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
        shown(client, &self.tenant, keys, &hidden, self.at).await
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
        shown(client, &self.tenant, keys, &hidden, self.at).await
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
///
/// A key with no row on the tenant or the instance may be another tenant's account, which
/// a record of the instance names (a request for a tenant, an offer of the primary role, a
/// backup key set). It is shown by its key alone, and hidden where a tenant of the instance
/// hides its name at `at`: the groups a principal holds here are not that tenant's, so no
/// group passes its restriction (09 §9.9; 0128 A9).
// implements 0128 §1 (A12)
async fn shown<C: PgClient>(
    client: &C,
    tenant: &str,
    keys: &[String],
    hidden: &std::collections::HashSet<String>,
    at: scatter_actors::Timestamp,
) -> Result<HashMap<String, ShownActor>, String> {
    type Told = (
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let names: HashMap<String, Told> = queries::actors::names_here_or_shared(client, tenant, keys)
        .await
        .map_err(|e| crate::common::describe(&e))?
        .into_iter()
        .map(|(key, name, raw, kind, iri)| (key, (name, raw, kind, iri)))
        .collect();
    let elsewhere: Vec<String> = keys
        .iter()
        .filter(|k| !hidden.contains(*k) && !names.contains_key(*k))
        .cloned()
        .collect();
    let hidden_elsewhere =
        crate::acl_read::hidden_elsewhere(client, tenant, &elsewhere, at).await?;
    Ok(keys
        .iter()
        .map(|key| {
            let shown = if hidden.contains(key) || hidden_elsewhere.contains(key) {
                Shown::Hidden
            } else {
                // Read, not taken: a key asked for twice has its name both times.
                let (name, raw, kind, iri) = names.get(key).cloned().unwrap_or_default();
                Shown::Named {
                    key: key.clone(),
                    name,
                    raw,
                    kind,
                    iri,
                }
            };
            (key.clone(), ShownActor(shown))
        })
        .collect())
}
