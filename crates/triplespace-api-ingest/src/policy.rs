//! The append policy every writer of an instance is judged by: the attestor rules of
//! `triplespace_projections::attestors`, and over them the one rule those cannot judge
//! from the record alone, which logins an actor may bind an external identity to (01 §1.4;
//! 0046 A17).

use std::sync::Arc;

use scatter_log_postgres::check::{AppendPolicy, Appending, PolicyFuture};
use triplespace_accounts::{logins, password::PAYLOAD_BINDING};
use triplespace_projections::attestors::{Attestor, Rules};

/// The attestor rules, then the owner check on external bindings in `logins`.
#[derive(Debug)]
pub struct Attestors {
    rules: Arc<dyn AppendPolicy>,
}

impl Attestors {
    /// One shared by every writer in a process.
    #[must_use]
    pub fn shared() -> Arc<dyn AppendPolicy> {
        static POLICY: std::sync::OnceLock<Arc<Attestors>> = std::sync::OnceLock::new();
        POLICY
            .get_or_init(|| {
                Arc::new(Attestors {
                    rules: Rules::shared(),
                })
            })
            .clone()
    }
}

/// The login an external binding being appended is keyed by, where the record is one:
/// a `scatter:v0/binding` in the instance's `logins`, keyed `login:{n}`.
fn bound_login(appending: &Appending<'_>) -> Option<i64> {
    (appending.tenant.is_none()
        && appending.name == "logins"
        && appending.payload_type == PAYLOAD_BINDING)
        .then(|| appending.key.and_then(logins::id_of))
        .flatten()
}

/// Whether `actor` may bind an external identity to `login`, whose accounts are
/// `holders` (`(tenant, actor key)`): the operator may; anyone else only to a login that
/// holds none of its accounts yet, which is one being made in this unit of work, or to
/// a login that holds `actor`'s own account (01 §1.4; 0046 A17). A `local:` key is
/// matched on whichever tenant holds it, since the key alone does not say which.
fn may_bind(actor: Option<&str>, login: i64, holders: &[(String, String)]) -> Result<(), String> {
    let Some(actor) = actor else {
        // The attestor rules refuse an actor-less record in `logins` already.
        return Ok(());
    };
    if actor.split_once(':').map(|(i, _)| i) == Some("instance")
        || holders.is_empty()
        || holders.iter().any(|(_, holder)| holder == actor)
    {
        Ok(())
    } else {
        Err(format!(
            "`{actor}` may bind an identity only to its own login, and `login:{login}` is another's (01 §1.4)"
        ))
    }
}

impl AppendPolicy for Attestors {
    fn check<'a>(
        &'a self,
        client: &'a tokio_postgres::Client,
        appending: Appending<'a>,
    ) -> PolicyFuture<'a> {
        Box::pin(async move {
            self.rules.check(client, appending).await?;
            let Some(login) = bound_login(&appending) else {
                return Ok(());
            };
            let who = Attestor::of(appending.body);
            // The rows written earlier in this unit of work count: `client` is its own.
            let holders = logins::accounts_of(client, login)
                .await
                .map_err(|e| format!("reading `login:{login}`'s accounts: {e}"))?;
            may_bind(who.actor.as_deref(), login, &holders)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 01 §1.4 (0046 A17): an external binding goes only to a login of the attestor's own,
    // or to one that holds no account yet.
    #[test]
    fn who_may_bind_an_identity_to_a_login() {
        let held = vec![("beta".to_string(), "beta1:3".to_string())];
        assert_eq!(may_bind(Some("beta1:3"), 7, &held), Ok(()));
        assert!(may_bind(Some("beta1:4"), 7, &held).is_err());
        assert!(may_bind(Some("prim:1"), 7, &held).is_err());
        // A login being made: no account holds it yet.
        assert_eq!(may_bind(Some("prim:1"), 7, &[]), Ok(()));
        // The operator.
        assert_eq!(may_bind(Some("instance:farm"), 7, &held), Ok(()));
    }
}
