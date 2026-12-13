//! Spent challenges and the `createaccount` and `badlogin` counters (0087 §2–4; 07 §2.6,
//! §6.3), kept in Valkey where one is configured and answers (03 §12.3) and in `private`
//! otherwise, through `triplespace-accounts` (03 §9.8). This module chooses; the checks,
//! the limits and the `private` tables are `triplespace_accounts::challenge`'s.
//!
//! - **Counters.** `rl:createaccount:{tenant}:{key}`, `ch:{tenant}:bad:{key}` and
//!   `ch:{tenant}:badu:{account}` count within a window that starts at the first act and
//!   is the key's TTL: a day, five minutes and ten minutes. While Valkey does not answer,
//!   acts are counted in `private.rate_event`, as an instance with no shared cache counts
//!   them, so a script cannot reset them by waiting for an outage or a restart (07 §6.3;
//!   0119 A3). What was counted there during an outage is not added once Valkey answers.
//! - **Spent challenges.** `ch:{tenant}:{mac}`, marked until the challenge expires. While
//!   Valkey does not answer, a challenge is spent in `private.challenge_spent`; once it
//!   answers again, a challenge it has not seen is looked for there before it is
//!   accepted, so one spent during the outage is not accepted twice (03 §9.8).

use std::time::Duration;

use scatter_challenge::Trigger;
use tokio_postgres::GenericClient;
use triplespace_accounts::AccountsError;
use triplespace_accounts::challenge::{self, Unsolved};
use triplespace_accounts::token::Secret;
use triplespace_cache::state;

use crate::app::App;

/// The Valkey key and window of a counter class, `None` for a class kept only in
/// `private` (the email classes of `triplespace_accounts::email`).
fn shared_key(tenant: &str, class: &str, key: &str) -> Option<(String, u64)> {
    match class {
        challenge::CREATEACCOUNT => Some((
            state::rate(class, &format!("{tenant}:{key}")),
            challenge::CREATEACCOUNT_WINDOW,
        )),
        challenge::BADLOGIN_ADDRESS => Some((
            state::badlogin_address(tenant, key),
            challenge::BADLOGIN_ADDRESS_LIMIT.1,
        )),
        challenge::BADLOGIN_ACCOUNT => Some((
            state::badlogin_account(tenant, key),
            challenge::BADLOGIN_ACCOUNT_LIMIT.1,
        )),
        _ => None,
    }
}

/// How many acts of `class` by `key` the current window holds: Valkey's count where it
/// answers, `private.rate_event`'s within `window` otherwise.
///
/// # Errors
///
/// If Valkey does not answer and the store fails.
pub async fn count<C: GenericClient>(
    app: &App,
    client: &C,
    tenant: &str,
    class: &str,
    key: &str,
    window: u64,
) -> Result<i64, AccountsError> {
    if let Some((k, _)) = shared_key(tenant, class, key)
        && let Ok(n) = Box::pin(app.l1().count(&k)).await
    {
        return Ok(i64::try_from(n).unwrap_or(i64::MAX));
    }
    challenge::count(client, tenant, class, key, window).await
}

/// Counts one act of `class` by `key`: in Valkey where it answers, in
/// `private.rate_event` otherwise.
///
/// # Errors
///
/// If Valkey does not answer and the store fails.
pub async fn record<C: GenericClient>(
    app: &App,
    client: &C,
    tenant: &str,
    class: &str,
    key: &str,
) -> Result<(), AccountsError> {
    if let Some((k, window)) = shared_key(tenant, class, key)
        && Box::pin(app.l1().hit(&k, Duration::from_secs(window)))
            .await
            .is_ok()
    {
        return Ok(());
    }
    challenge::record(client, tenant, class, key).await
}

/// The difficulty for a caller (0087 §4): the base plus one bit for each account created
/// from the address key in the last day, up to the ceiling.
///
/// # Errors
///
/// If Valkey does not answer and the store fails.
pub async fn difficulty<C: GenericClient>(
    app: &App,
    client: &C,
    tenant: &str,
    address: &str,
    bits: u8,
    max_bits: u8,
) -> Result<u8, AccountsError> {
    let created = count(
        app,
        client,
        tenant,
        challenge::CREATEACCOUNT,
        address,
        challenge::CREATEACCOUNT_WINDOW,
    )
    .await?;
    Ok(challenge::difficulty_for(created, bits, max_bits))
}

/// Whether a `password` login from an address key, for a name, needs a challenge: the
/// address has failed 3 times within 5 minutes, or the account 20 times within 10
/// (0087 §2).
///
/// # Errors
///
/// If Valkey does not answer and the store fails.
pub async fn badlogin_applies<C: GenericClient>(
    app: &App,
    client: &C,
    tenant: &str,
    address: &str,
    account: &str,
) -> Result<bool, AccountsError> {
    let (limit, window) = challenge::BADLOGIN_ADDRESS_LIMIT;
    let by_address = count(
        app,
        client,
        tenant,
        challenge::BADLOGIN_ADDRESS,
        address,
        window,
    )
    .await?;
    if by_address >= limit {
        return Ok(true);
    }
    let (limit, window) = challenge::BADLOGIN_ACCOUNT_LIMIT;
    let by_account = count(
        app,
        client,
        tenant,
        challenge::BADLOGIN_ACCOUNT,
        &account.to_lowercase(),
        window,
    )
    .await?;
    Ok(by_account >= limit)
}

/// Counts a failed `password` login, by address key and by account.
///
/// # Errors
///
/// If Valkey does not answer and the store fails.
pub async fn record_badlogin<C: GenericClient>(
    app: &App,
    client: &C,
    tenant: &str,
    address: &str,
    account: &str,
) -> Result<(), AccountsError> {
    record(app, client, tenant, challenge::BADLOGIN_ADDRESS, address).await?;
    record(
        app,
        client,
        tenant,
        challenge::BADLOGIN_ACCOUNT,
        &account.to_lowercase(),
    )
    .await
}

/// Checks a presented challenge and solution for an act and, if they pass, spends the
/// challenge so that it is accepted once on every replica (0087 §3): in Valkey where it
/// answers, after looking in `private` for a spending made while it did not; in `private`
/// otherwise. A failure spends nothing.
///
/// # Errors
///
/// `Ok(Err(_))` for a solution that is not accepted; `Err` if the store fails.
#[allow(clippy::too_many_arguments)]
pub async fn redeem<C: GenericClient>(
    app: &App,
    client: &C,
    secret: &Secret,
    binding: &str,
    tenant: &str,
    trigger: Trigger,
    challenge: Option<&str>,
    solution: Option<&str>,
) -> Result<Result<(), Unsolved>, AccountsError> {
    let solved = match challenge::check(secret, binding, tenant, trigger, challenge, solution) {
        Ok(solved) => solved,
        Err(unsolved) => return Ok(Err(unsolved)),
    };
    let until_ms = solved.expires.saturating_mul(1000);
    let key = state::spent(tenant, &solved.mac);
    let mark = app.l1().mark(&key, until_ms);
    let fresh = match Box::pin(mark).await {
        Ok(true) => !challenge::spent_in_private(client, tenant, &solved.mac).await?,
        Ok(false) => false,
        Err(_) => challenge::spend(client, tenant, &solved).await?,
    };
    Ok(if fresh { Ok(()) } else { Err(Unsolved::Spent) })
}
