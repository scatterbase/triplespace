//! External-login flows (0088 §5, §6), kept in Valkey where one is configured and answers
//! (`oauthc:{state hash}`; 03 §4.16) and in `private.oauth_flow` otherwise, through
//! `triplespace-accounts` (03 §9.8). This module chooses; what a flow is and how it is
//! stored in `private` are `triplespace_accounts::oauth`'s.
//!
//! - **Begun** in Valkey, for [`FLOW_LIFETIME`] as the key's TTL; in `private` while
//!   Valkey does not answer.
//! - **Read** from Valkey and, on a miss or while it does not answer, from `private`, so
//!   that a flow begun during an outage can be finished after it (03 §9.8). A flow begun
//!   in Valkey just before an outage is begun again.
//! - **Changed** where it is: an outcome or a pending identity is written over the Valkey
//!   key, keeping its TTL, where the flow is there, and to `private` otherwise.
//! - **Pending.** The identity a session keeps (0088 §6) is found through
//!   `oauthc:pending:{tenant}:{session}`, whose value is the flow's state hash; keeping a
//!   new one drops the flow the key named before, as `private` drops the session's other
//!   pending flows.
//! - **Finished** in both places, so a flow is gone whichever held it.

use std::time::Duration;

use scatter_actors::issuer::OAuthEndpoints;
use serde_json::Value;
use tokio_postgres::GenericClient;
use triplespace_accounts::AccountsError;
use triplespace_accounts::oauth::{self, Client, FLOW_LIFETIME, Flow, NewFlow, Outcome, Purpose};
use triplespace_cache::state;

use crate::app::App;

/// The flow stored under `key` in Valkey: `Ok(None)` where it is not there, `Err` where
/// Valkey is absent or does not answer.
async fn fetch(app: &App, key: &str) -> Result<Option<Flow>, ()> {
    let body = Box::pin(app.l1().fetch(key)).await.map_err(|_| ())?;
    Ok(body
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|v| Flow::from_json(&v)))
}

/// Writes `flow` over its Valkey key, keeping the TTL. Whether it was there to write.
async fn rewrite(app: &App, flow: &Flow) -> bool {
    let body = flow.to_json().to_string();
    Box::pin(
        app.l1()
            .replace(&state::login_flow(&flow.state_hash), body.as_bytes()),
    )
    .await
    .unwrap_or(false)
}

/// Begins a flow: stores its handle and returns the `state` and the URL to send the
/// person to.
///
/// # Errors
///
/// If the random source fails, or Valkey does not answer and the store fails.
pub async fn begin<C: GenericClient>(
    app: &App,
    client: &C,
    flow: NewFlow<'_>,
    endpoints: &OAuthEndpoints,
    credential: &Client,
) -> Result<(String, String), AccountsError> {
    let (state, flow) = oauth::prepare(flow)?;
    let key = state::login_flow(&flow.state_hash);
    let body = flow.to_json().to_string();
    if Box::pin(app.l1().put(&key, body.as_bytes(), FLOW_LIFETIME))
        .await
        .is_err()
    {
        oauth::store(client, &flow).await?;
    }
    let url = oauth::authorize_url(endpoints, credential, &state, &flow.verifier);
    Ok((state, url))
}

/// A live flow on a tenant by its `state`.
///
/// # Errors
///
/// If the flow is not found in Valkey and the store fails.
pub async fn find<C: GenericClient>(
    app: &App,
    client: &C,
    tenant: &str,
    state: &str,
) -> Result<Option<Flow>, AccountsError> {
    if let Ok(Some(flow)) = fetch(app, &state::login_flow(&oauth::state_hash(state))).await {
        return Ok((flow.tenant == tenant).then_some(flow));
    }
    oauth::find(client, tenant, state).await
}

/// Records what the provider answered, `flow.outcome`, where the flow is kept.
///
/// # Errors
///
/// If the flow is not in Valkey and the store fails.
pub async fn set_outcome<C: GenericClient>(
    app: &App,
    client: &C,
    flow: &Flow,
) -> Result<(), AccountsError> {
    let Some(outcome) = &flow.outcome else {
        return Ok(());
    };
    if rewrite(app, flow).await {
        return Ok(());
    }
    oauth::set_outcome(client, &flow.state_hash, outcome).await
}

/// Ends a flow, wherever it was kept.
///
/// # Errors
///
/// If the store fails.
pub async fn finish<C: GenericClient>(
    app: &App,
    client: &C,
    state_hash: &str,
) -> Result<(), AccountsError> {
    // A Valkey that does not answer keeps the flow until its TTL; its outcome is set, so
    // the callback refuses it if it comes back.
    let _ = Box::pin(app.l1().forget(&[state::login_flow(state_hash)])).await;
    oauth::finish(client, state_hash).await
}

/// Keeps a login's identity as the session's pending identity (0088 §6): the flow lives
/// on, under the session, until it expires. Any other pending identity of the session
/// is dropped.
///
/// # Errors
///
/// If the flow is not in Valkey and the store fails.
pub async fn keep_pending<C: GenericClient>(
    app: &App,
    client: &C,
    flow: &Flow,
    session: &str,
) -> Result<(), AccountsError> {
    let l1 = app.l1();
    let key = state::login_flow(&flow.state_hash);
    if let Ok(Some(left)) = Box::pin(l1.left(&key)).await {
        let mut kept = flow.clone();
        kept.session = session.to_string();
        kept.purpose = Purpose::Login;
        if rewrite(app, &kept).await {
            let pointer = state::pending_flow(&flow.tenant, session);
            if let Ok(Some(before)) = Box::pin(l1.fetch(&pointer)).await
                && before != flow.state_hash.as_bytes()
                && let Ok(before) = String::from_utf8(before)
            {
                let _ = Box::pin(l1.forget(&[state::login_flow(&before)])).await;
            }
            let _ = Box::pin(l1.put(
                &pointer,
                flow.state_hash.as_bytes(),
                left.max(Duration::from_millis(1)),
            ))
            .await;
            return Ok(());
        }
    }
    oauth::keep_pending(client, flow, session).await
}

/// The session's pending identity: a login flow whose provider named someone with no
/// account here (0088 §6).
///
/// # Errors
///
/// If it is not found in Valkey and the store fails.
pub async fn pending<C: GenericClient>(
    app: &App,
    client: &C,
    tenant: &str,
    session: &str,
) -> Result<Option<Flow>, AccountsError> {
    if let Ok(Some(hash)) = Box::pin(app.l1().fetch(&state::pending_flow(tenant, session))).await
        && let Ok(hash) = String::from_utf8(hash)
        && let Ok(Some(flow)) = fetch(app, &state::login_flow(&hash)).await
        && flow.tenant == tenant
        && flow.session == session
        && flow.purpose == Purpose::Login
        && matches!(flow.outcome, Some(Outcome::Identity { .. }))
    {
        return Ok(Some(flow));
    }
    oauth::pending(client, tenant, session).await
}
