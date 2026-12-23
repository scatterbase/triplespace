//! Login through external issuers (0088 §4–§8; 07 §2.7): what both doors share. The
//! site's door is the REST routes (`triplespace-api-rest`), the Action API's the
//! AuthManager modules ([`crate::modules::account`], [`crate::modules::login`]); each
//! begins a flow with [`start`], the provider returns to the REST callback, which runs
//! [`answer`], and the outcome is applied in the session that began the flow by
//! [`conclude`].

use scatter_actors::issuer::{Issuer, IssuerRegistry};
use scatter_actors::key::ActorKey;
use scatter_actors::{AccountLink, LinkError, LinkTarget};
use serde_json::Value;
use triplespace_accounts::login::{LoginError, open_for};
use triplespace_accounts::oauth::{self, Door, Flow, NewFlow, Outcome, Purpose};
use triplespace_accounts::requests::{self, Outcome as RequestOutcome};
use triplespace_accounts::session::Session;
use triplespace_accounts::{bindings, challenge, logins};
use triplespace_api_ingest::accounts::{
    CreateError, Credential, create, reclaim, rename_to_derived,
};
use triplespace_api_ingest::links::{self, LinkFailure};

use triplespace_projections::queries;

use crate::app::App;
use crate::response::ApiError;
use crate::tenant::Tenant;

/// A tenant's login settings (0088 §4, §8).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginPolicy {
    /// `login.issuers`.
    pub issuers: Vec<String>,
    /// `login.password`.
    pub password: bool,
    /// `reclaim.vouching`: the issuer that vouches, or `None` for `off`.
    pub vouching: Option<String>,
}

impl LoginPolicy {
    /// The tenant's settings, resolved through the instance's defaults and locks.
    ///
    /// # Errors
    ///
    /// If the store fails.
    pub async fn load(db: &tokio_postgres::Client, tenant: &str) -> Result<Self, ApiError> {
        let (settings, _) = triplespace_accounts::settings::load(db, Some(tenant)).await?;
        Ok(Self {
            issuers: settings
                .value("login.issuers")
                .and_then(|v| {
                    v.as_array().map(|a| {
                        a.iter()
                            .filter_map(|s| s.as_str().map(str::to_owned))
                            .collect()
                    })
                })
                .unwrap_or_else(|| vec!["*".into()]),
            password: settings
                .value("login.password")
                .and_then(|v| v.as_bool())
                .unwrap_or(true),
            vouching: settings
                .value("reclaim.vouching")
                .and_then(|v| v.as_str().map(str::to_owned))
                .filter(|v| v != "off" && !v.is_empty()),
        })
    }
}

/// The scope a flow runs in.
#[derive(Clone, Copy)]
pub struct Scope<'a> {
    /// The state.
    pub app: &'a App,
    /// A connection.
    pub db: &'a tokio_postgres::Client,
    /// The tenant.
    pub tenant: &'a Tenant,
}

impl Scope<'_> {
    pub(crate) fn registry() -> &'static IssuerRegistry {
        IssuerRegistry::default_registry()
    }

    /// The base the person sees the wiki under, which callbacks are registered for.
    fn public_base(&self) -> &str {
        &self.tenant.public_base
    }
}

/// The issuers the tenant offers for login (0088 §4), in registry order.
///
/// # Errors
///
/// If the store fails.
pub async fn offered(scope: Scope<'_>) -> Result<Vec<&'static Issuer>, ApiError> {
    let policy = LoginPolicy::load(scope.db, &scope.tenant.slug).await?;
    Ok(oauth::offered(
        scope.db,
        Scope::registry(),
        &scope.tenant.slug,
        scope.public_base(),
        &policy.issuers,
    )
    .await?)
}

/// Why a flow could not go on: a message code and its English text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// The message code.
    pub code: &'static str,
    /// The text.
    pub message: String,
}

impl Refusal {
    /// A refusal by code, with the text the code has.
    #[must_use]
    pub fn of(code: &'static str) -> Self {
        Self {
            code,
            message: message(code).to_string(),
        }
    }
}

/// The English text of a message code of 0088.
#[must_use]
pub fn message(code: &str) -> &'static str {
    match code {
        "ts-oauth-denied" => {
            "You did not allow this wiki to learn which account you hold there, so you were not logged in."
        }
        "ts-oauth-state" => "That sign-in has expired or did not begin here. Start again.",
        "ts-oauth-failed" => {
            "The account provider could not be reached or gave an answer this wiki did not understand. Try again later."
        }
        "ts-oauth-returnurl" => "The return URL must be on this wiki's own site.",
        "ts-oauth-unavailable" => "This wiki does not offer logging in with that provider.",
        "ts-oauth-bound" => {
            "That account already logs in to an account on this wiki; log in with it instead."
        }
        "ts-oauth-bound-elsewhere" => {
            "That account already logs in to another account on this wiki."
        }
        "ts-last-binding" => "This is your last way to log in, so it cannot be removed.",
        "ts-no-login-method" => "That would leave this wiki with no way to log in.",
        "ts-external-required" => {
            "This wiki creates accounts only by signing in with another account you hold, and keeps that sign-in method: it cannot be removed, and no account is made from a password."
        }
        "ts-reclaimed" => {
            "Welcome back: the wiki this one was moved from confirmed this account is yours."
        }
        "ts-reclaim-taken" => {
            "The wiki this one was moved from says this is your account, but someone already holds it here. Ask a bureaucrat."
        }
        "ts-reclaim-unavailable" => {
            "The wiki this one was moved from could not be asked who you are. Try again later."
        }
        "ts-account-pending" => {
            "Your request for an account is waiting for review. Try again later."
        }
        "ts-account-rejected" => "Your request for an account was not approved.",
        "ts-strict-name" => {
            "On this wiki an account is named after the account held with the provider; the name is not chosen."
        }
        "ts-random-name" => {
            "On this wiki an account's name is drawn at random; it is not chosen and cannot be changed by hand."
        }
        "ts-strict-identity" => {
            "On this wiki a login holds one external sign-in method, the one its name follows, so another cannot be added."
        }
        "ts-name-reserved" => {
            "That name is reserved: an account held it once, or it begins with a provider's label and a hyphen."
        }
        "ts-link-taken" => "That account is already linked to another account on this wiki.",
        "ts-link-unavailable" => "Accounts of that provider cannot be linked on this wiki.",
        _ => "The sign-in did not complete.",
    }
}

/// Begins a flow for an issuer the tenant offers, in a session. Returns the URL to send
/// the person to.
///
/// # Errors
///
/// `Ok(Err(_))` with `ts-oauth-unavailable` when the tenant does not offer the issuer;
/// `Err` if the store fails.
pub async fn start(
    scope: Scope<'_>,
    session: &str,
    issuer: &str,
    purpose: Purpose,
    door: Door,
    name: Option<&str>,
    returnto: Option<&str>,
) -> Result<Result<String, Refusal>, ApiError> {
    let offered = offered(scope).await?;
    let Some(i) = offered.into_iter().find(|i| i.code == issuer) else {
        return Ok(Err(Refusal::of("ts-oauth-unavailable")));
    };
    let Some(endpoints) = &i.oauth else {
        return Ok(Err(Refusal::of("ts-oauth-unavailable")));
    };
    let credential = match oauth::client_for(
        scope.db,
        scope.app.secret(),
        &scope.tenant.slug,
        scope.public_base(),
        issuer,
    )
    .await
    {
        Ok(Some(c)) => c,
        Ok(None) | Err(triplespace_accounts::AccountsError::Sealed) => {
            return Ok(Err(Refusal::of("ts-oauth-unavailable")));
        }
        Err(e) => return Err(e.into()),
    };
    let (_, url) = crate::flows::begin(
        scope.app,
        scope.db,
        NewFlow {
            tenant: &scope.tenant.slug,
            session,
            issuer,
            purpose,
            door,
            name,
            returnto,
        },
        endpoints,
        &credential,
    )
    .await?;
    Ok(Ok(url))
}

/// The provider's answer at the callback (0088 §5): finds the flow by `state`, records
/// the provider's `error` or exchanges the code, and returns the flow with its outcome.
///
/// # Errors
///
/// `Ok(Err(_))` with `ts-oauth-state` for an unknown, expired or mismatched flow; `Err`
/// if the store fails.
pub async fn answer(
    scope: Scope<'_>,
    issuer: &str,
    state: &str,
    code: Option<&str>,
    error: Option<&str>,
) -> Result<Result<Flow, Refusal>, ApiError> {
    let Some(mut flow) = crate::flows::find(scope.app, scope.db, &scope.tenant.slug, state).await?
    else {
        return Ok(Err(Refusal::of("ts-oauth-state")));
    };
    if flow.issuer != issuer || flow.outcome.is_some() {
        return Ok(Err(Refusal::of("ts-oauth-state")));
    }
    let outcome = match (error, code) {
        (Some("access_denied"), _) => Outcome::Error("ts-oauth-denied".into()),
        (Some(_), _) | (None, None) => Outcome::Error("ts-oauth-failed".into()),
        (None, Some(code)) => identify(scope, &flow, code).await?,
    };
    flow.outcome = Some(outcome);
    crate::flows::set_outcome(scope.app, scope.db, &flow).await?;
    Ok(Ok(flow))
}

async fn identify(scope: Scope<'_>, flow: &Flow, code: &str) -> Result<Outcome, ApiError> {
    let failed = || Outcome::Error("ts-oauth-failed".into());
    let Some(endpoints) = Scope::registry()
        .by_code(&flow.issuer)
        .and_then(|i| i.oauth.as_ref())
    else {
        return Ok(failed());
    };
    let credential = match oauth::client_for(
        scope.db,
        scope.app.secret(),
        &scope.tenant.slug,
        scope.public_base(),
        &flow.issuer,
    )
    .await
    {
        Ok(Some(c)) => c,
        Ok(None) | Err(triplespace_accounts::AccountsError::Sealed) => return Ok(failed()),
        Err(e) => return Err(e.into()),
    };
    let Ok(profile) = scope
        .app
        .upstream()
        .identify(endpoints, &credential, code, &flow.verifier)
        .await
    else {
        return Ok(failed());
    };
    Ok(match endpoints.subject.normalize(&profile.sub) {
        Some(subject) => Outcome::Identity {
            // An issuer whose profile has no username is named by its subject where a
            // username is needed (0122 §2).
            username: if profile.username.is_empty() {
                subject.clone()
            } else {
                profile.username
            },
            subject,
            name: profile.name,
        },
        None => failed(),
    })
}

/// What a flow came to, in the session that began it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Conclusion {
    /// Logged in: the new session, the account's name, and whether a source vouched for
    /// an adopted account (`ts-reclaimed`).
    LoggedIn {
        /// The session.
        session: Session,
        /// The account's name.
        name: String,
        /// Whether the account was reclaimed.
        reclaimed: bool,
    },
    /// No account: the identity is now the session's pending identity.
    Pending {
        /// The provider's username, to offer as a suggestion.
        username: String,
        /// The issuer.
        issuer: String,
    },
    /// An account request was filed (`ts-account-requested`).
    Requested,
    /// A sign-in method was added to the session's account.
    Linked,
    /// The session's account is publicly linked to the provider's account (0122 §4).
    AccountLinked,
    /// Refused.
    Refused(Refusal),
    /// An account request holds the identity and is waiting, or was rejected.
    Request(RequestOutcome),
    /// The name chosen for `create` is taken.
    NameTaken,
}

/// Who the caller is, for [`conclude`].
#[derive(Debug, Clone, Copy)]
pub struct Caller<'a> {
    /// The session the request came with.
    pub session: Option<&'a str>,
    /// The account logged in, if any.
    pub actor_key: Option<&'a str>,
    /// The address key, for the `createaccount` throttle.
    pub address: &'a str,
    /// Whether the caller holds `noratelimit`.
    pub noratelimit: bool,
}

/// Applies a flow's outcome in the session that began it (0088 §6–§8). The flow ends,
/// except as a pending identity.
///
/// # Errors
///
/// If the store fails.
pub async fn conclude(
    scope: Scope<'_>,
    flow: &Flow,
    caller: Caller<'_>,
) -> Result<Conclusion, ApiError> {
    // The username the identity's binding held before this flow: what a link that names
    // its account by username was written under (0122 §4).
    let was = match &flow.outcome {
        Some(Outcome::Identity { subject, .. }) => {
            username_before(scope, &flow.issuer, subject).await?
        }
        _ => None,
    };
    let conclusion = apply(scope, flow, caller, was.as_deref()).await?;
    keep_name(scope, flow).await?;
    if matches!(conclusion, Conclusion::LoggedIn { .. } | Conclusion::Linked) {
        refresh_link(scope, flow, was.as_deref()).await?;
    }
    Ok(conclusion)
}

/// The username an identity's binding holds, where the identity is bound.
async fn username_before(
    scope: Scope<'_>,
    issuer: &str,
    subject: &str,
) -> Result<Option<String>, ApiError> {
    let Some(login) = bindings::find(scope.db, "", issuer, subject)
        .await?
        .and_then(|h| logins::id_of(&h))
    else {
        return Ok(None);
    };
    Ok(bindings::of_login(scope.db, login)
        .await?
        .into_iter()
        .find(|b| b.issuer == issuer && b.subject == subject)
        .and_then(|b| b.username))
}

/// The public link an identity makes (0122 §4): by username under an issuer whose
/// subjects are never published, else by the actor key of its subject, with the username
/// where the profile gave one of its own.
fn link_for(
    issuer: &Issuer,
    subject: &str,
    username: &str,
    name: Option<&str>,
) -> Option<AccountLink> {
    let endpoints = issuer.oauth.as_ref()?;
    let name = name.map(str::to_owned);
    if endpoints.linked_by_name() {
        return Some(AccountLink::named(&issuer.code, username, name));
    }
    let key = ActorKey::parse(&format!("{}:{subject}", issuer.code)).ok()?;
    Some(AccountLink::keyed(
        key,
        (username != subject).then(|| username.to_owned()),
        name,
    ))
}

/// What a link written for `username` points at.
fn target_for(issuer: &Issuer, subject: &str, username: &str) -> Option<LinkTarget> {
    link_for(issuer, subject, username, None)?.target().ok()
}

/// Carries what the provider's profile just gave to the link the identity's account
/// holds on this tenant, if it holds one (0122 §4): a new username or display name, by
/// erasing the link's record and writing it again.
async fn refresh_link(scope: Scope<'_>, flow: &Flow, was: Option<&str>) -> Result<(), ApiError> {
    let Some(Outcome::Identity {
        subject,
        username,
        name,
    }) = &flow.outcome
    else {
        return Ok(());
    };
    let tenant = scope.tenant.slug.as_str();
    let Some(issuer) = Scope::registry().by_code(&flow.issuer) else {
        return Ok(());
    };
    let (Some(was), Some(link)) = (
        target_for(issuer, subject, was.unwrap_or(username)),
        link_for(issuer, subject, username, name.as_deref()),
    ) else {
        return Ok(());
    };
    let login = bindings::find(scope.db, "", &flow.issuer, subject)
        .await?
        .and_then(|h| logins::id_of(&h));
    let Some(actor_key) = (match login {
        Some(l) => logins::account_of(scope.db, tenant, l).await?,
        None => None,
    }) else {
        return Ok(());
    };
    // Most accounts hold no link, and most links read as the profile does: look before
    // opening a unit of work.
    let held = links::of(scope.db, tenant, &actor_key)
        .await
        .map_err(ApiError::internal)?;
    let Some((_, row)) = held.iter().find(|(t, _)| *t == was) else {
        return Ok(());
    };
    if link.target().ok().as_ref() == Some(&was)
        && row.username == link.username
        && row.name == link.name
    {
        return Ok(());
    }
    let store = scope.app.accounts_store();
    let mut cx = scatter_projection::Backend::begin(store).await?;
    match links::refresh(
        store,
        scope.app.pipeline(),
        &mut cx,
        tenant,
        &actor_key,
        &was,
        &link,
        crate::edit::now_micros(),
    )
    .await
    {
        Ok(_) => {
            scatter_projection::Backend::commit(store, cx).await?;
            Ok(())
        }
        Err(e) => {
            let _ = scatter_projection::Backend::rollback(store, cx).await;
            Err(ApiError::internal(e))
        }
    }
}

/// Keeps the display name the provider just gave on the identity's binding, where the
/// identity is bound by now (0122 §3): refreshed by every flow, whatever its purpose. An
/// identity still pending has no binding, and its name is kept when its login is made.
///
/// # Errors
///
/// If the store fails.
pub async fn keep_name(scope: Scope<'_>, flow: &Flow) -> Result<(), ApiError> {
    if let Some(Outcome::Identity { subject, name, .. }) = &flow.outcome {
        bindings::set_name(scope.db, &flow.issuer, subject, name.as_deref()).await?;
    }
    Ok(())
}

#[allow(clippy::too_many_lines)]
async fn apply(
    scope: Scope<'_>,
    flow: &Flow,
    caller: Caller<'_>,
    was: Option<&str>,
) -> Result<Conclusion, ApiError> {
    if caller.session != Some(flow.session.as_str()) {
        return Ok(Conclusion::Refused(Refusal::of("ts-oauth-state")));
    }
    let (subject, username, name) = match &flow.outcome {
        Some(Outcome::Identity {
            subject,
            username,
            name,
        }) => (subject.clone(), username.clone(), name.clone()),
        Some(Outcome::Error(code)) => {
            crate::flows::finish(scope.app, scope.db, &flow.state_hash).await?;
            let code = match code.as_str() {
                "ts-oauth-denied" => "ts-oauth-denied",
                _ => "ts-oauth-failed",
            };
            return Ok(Conclusion::Refused(Refusal::of(code)));
        }
        None => return Ok(Conclusion::Refused(Refusal::of("ts-oauth-state"))),
    };
    let tenant = scope.tenant.slug.as_str();
    // The identity's login (0089 §3), and that login's account on this tenant (0089 §4).
    let login = bindings::find(scope.db, "", &flow.issuer, &subject)
        .await?
        .and_then(|h| logins::id_of(&h));
    let account = match login {
        Some(l) => logins::account_of(scope.db, tenant, l).await?,
        None => None,
    };
    let conclusion = match flow.purpose {
        Purpose::Login => match account {
            Some(actor_key) => {
                bindings::touch(scope.db, "", &flow.issuer, &subject).await?;
                bindings::set_username(scope.db, &flow.issuer, &subject, &username).await?;
                if let Some(l) = login {
                    follow_provider_name(scope, l, &flow.issuer, &username).await?;
                }
                log_in(scope, &actor_key, caller.session, false).await?
            }
            // No account here: a new identity, or a login with no account on this
            // tenant yet (0089 §6); either way the person chooses a name next.
            None => {
                return unbound_login(scope, flow, caller, &subject, &username).await;
            }
        },
        Purpose::Create => {
            if account.is_some() {
                Conclusion::Refused(Refusal::of("ts-oauth-bound"))
            } else {
                let name = flow.name.clone().unwrap_or_default();
                create_bound(
                    scope,
                    caller,
                    &flow.issuer,
                    &subject,
                    &name,
                    Some(&username),
                    None,
                )
                .await?
            }
        }
        Purpose::Link => {
            let mine = match caller.actor_key {
                Some(me) => logins::login_of(scope.db, tenant, me).await?,
                None => None,
            };
            match (login, caller.actor_key, mine) {
                (_, None, _) | (_, _, None) => Conclusion::Refused(Refusal::of("ts-oauth-state")),
                (Some(l), Some(_), Some(m)) if l == m => Conclusion::Linked,
                (Some(_), Some(_), Some(_)) => {
                    Conclusion::Refused(Refusal::of("ts-oauth-bound-elsewhere"))
                }
                // Under strict names a login holds the one identity its name follows
                // (0102 §4).
                (None, Some(_), Some(_)) if logins::strict_names(scope.db).await? => {
                    Conclusion::Refused(Refusal::of("ts-strict-identity"))
                }
                (None, Some(me), Some(_)) => {
                    link(scope, me, &flow.issuer, &subject, &username).await?
                }
            }
        }
        Purpose::AccountLink => {
            let mine = match caller.actor_key {
                Some(me) => logins::login_of(scope.db, tenant, me).await?,
                None => None,
            };
            match (login, caller.actor_key, mine) {
                (_, None, _) | (_, _, None) => Conclusion::Refused(Refusal::of("ts-oauth-state")),
                // The provider's account signs in to someone else: it is theirs to link.
                (Some(l), Some(_), Some(m)) if l != m => {
                    Conclusion::Refused(Refusal::of("ts-oauth-bound-elsewhere"))
                }
                (bound, Some(me), Some(_)) => {
                    let identity = Identity {
                        issuer: &flow.issuer,
                        subject: &subject,
                        username: &username,
                        name: name.as_deref(),
                    };
                    account_link(scope, me, identity, was, bound.is_some()).await?
                }
            }
        }
    };
    crate::flows::finish(scope.app, scope.db, &flow.state_hash).await?;
    Ok(conclusion)
}

/// Under strict names, renames the login's accounts after the username the provider
/// just gave, where it changed (0102 §3): an instance act by the operator.
async fn follow_provider_name(
    scope: Scope<'_>,
    login: i64,
    issuer: &str,
    username: &str,
) -> Result<(), ApiError> {
    if !logins::strict_names(scope.db).await? {
        return Ok(());
    }
    let Some(derived) = logins::derived_name_for(Scope::registry(), issuer, username) else {
        return Ok(());
    };
    let store = scope.app.accounts_store();
    let operator = scope.app.config().farm.operator().to_string();
    let mut cx = scatter_projection::Backend::begin(store).await?;
    // The renames are the instance's act on each tenant (08 §8.1): its authority record
    // names the login, and the instance key signs the renames (0040 A10, A11).
    // Without the key the renames cannot be the instance's act, and nobody else may write
    // them: refused rather than written as the operator alone.
    let Some(key) = scope.app.instance_key() else {
        let _ = scatter_projection::Backend::rollback(store, cx).await;
        return Err(ApiError::internal(
            "strict names: this server holds no instance key, so it cannot rename the login's accounts",
        ));
    };
    {
        match triplespace_api_ingest::instance_act::file(
            store,
            scope.app.pipeline(),
            &mut cx,
            key,
            &operator,
            "",
            &format!("strict names: login {login} follows its {issuer} username"),
            "",
            crate::edit::now_micros(),
        )
        .await
        {
            Ok(act) => act.open(&mut cx),
            Err(e) => {
                let _ = scatter_projection::Backend::rollback(store, cx).await;
                return Err(ApiError::internal(e));
            }
        }
    }
    let done = rename_to_derived(
        store,
        scope.app.pipeline(),
        &mut cx,
        scope.app.secret(),
        login,
        &derived,
        &operator,
        crate::edit::now_micros(),
    )
    .await;
    match done {
        Ok(_) => scatter_projection::Backend::commit(store, cx).await?,
        Err(e) => {
            let _ = scatter_projection::Backend::rollback(store, cx).await;
            return Err(ApiError::internal(e));
        }
    }
    Ok(())
}

async fn log_in(
    scope: Scope<'_>,
    actor_key: &str,
    previous: Option<&str>,
    reclaimed: bool,
) -> Result<Conclusion, ApiError> {
    match open_for(scope.db, &scope.tenant.slug, actor_key, previous).await {
        Ok(session) => {
            let name = queries::actors::own_name(scope.db, &scope.tenant.slug, actor_key)
                .await
                .map_err(ApiError::internal)?;
            Ok(Conclusion::LoggedIn {
                session,
                name: name.unwrap_or_default(),
                reclaimed,
            })
        }
        Err(LoginError::Accounts(e)) => Err(e.into()),
        Err(_) => Ok(Conclusion::Refused(Refusal::of("ts-oauth-failed"))),
    }
}

async fn unbound_login(
    scope: Scope<'_>,
    flow: &Flow,
    caller: Caller<'_>,
    subject: &str,
    username: &str,
) -> Result<Conclusion, ApiError> {
    let tenant = scope.tenant.slug.as_str();
    if let Some(o) = requests::outcome_external(scope.db, tenant, &flow.issuer, subject).await? {
        crate::flows::finish(scope.app, scope.db, &flow.state_hash).await?;
        return Ok(Conclusion::Request(o));
    }
    let policy = LoginPolicy::load(scope.db, tenant).await?;
    if policy.vouching.as_deref() == Some(flow.issuer.as_str()) {
        match vouch(scope, &flow.issuer, subject, username, caller.session).await? {
            Vouched::NoUser => {}
            Vouched::Done(c) => {
                crate::flows::finish(scope.app, scope.db, &flow.state_hash).await?;
                return Ok(c);
            }
        }
    }
    let session = caller.session.unwrap_or(flow.session.as_str());
    crate::flows::keep_pending(scope.app, scope.db, flow, session).await?;
    Ok(Conclusion::Pending {
        username: username.to_string(),
        issuer: flow.issuer.clone(),
    })
}

enum Vouched {
    /// The source names no user: the login goes on unbound.
    NoUser,
    /// Reclaimed and logged in, or refused.
    Done(Conclusion),
}

/// The users API of the wiki the tenant adopted: the registry entry under its
/// `adopted_from` origin, else `{adopted_from}w/api.php` (0088 §8).
async fn source_api(scope: Scope<'_>) -> Result<Option<String>, ApiError> {
    let adopted = queries::registry::adopted_from(scope.db, &scope.tenant.slug)
        .await
        .map_err(ApiError::internal)?;
    let Some(adopted) = adopted else {
        return Ok(None);
    };
    let origin = adopted.trim_end_matches('/');
    let registered = Scope::registry()
        .issuers()
        .iter()
        .filter_map(|i| i.users_api.as_deref())
        .find(|u| u.starts_with(&format!("{origin}/")));
    Ok(Some(registered.map_or_else(
        || format!("{origin}/w/api.php"),
        str::to_owned,
    )))
}

async fn vouch(
    scope: Scope<'_>,
    issuer: &str,
    subject: &str,
    username: &str,
    previous: Option<&str>,
) -> Result<Vouched, ApiError> {
    let Some(i) = Scope::registry().by_code(issuer) else {
        return Ok(Vouched::NoUser);
    };
    let Some(endpoints) = &i.oauth else {
        return Ok(Vouched::NoUser);
    };
    let userid = match endpoints.subject {
        // Vouching reclaims an account adopted from a wiki (0088 §8): no other
        // provider's subject names one.
        scatter_actors::issuer::SubjectKind::Provider => None,
        scatter_actors::issuer::SubjectKind::Local => subject.parse::<u64>().ok(),
        scatter_actors::issuer::SubjectKind::Central => {
            let Some(api) = source_api(scope).await? else {
                return Ok(Vouched::NoUser);
            };
            match scope.app.upstream().source_user(&api, username).await {
                Ok(Some(u)) if u.central.map(|c| c.to_string()).as_deref() == Some(subject) => {
                    Some(u.userid)
                }
                Ok(_) => None,
                Err(_) => {
                    return Ok(Vouched::Done(Conclusion::Refused(Refusal::of(
                        "ts-reclaim-unavailable",
                    ))));
                }
            }
        }
    };
    let Some(n) = userid else {
        return Ok(Vouched::NoUser);
    };
    let tenant = scope.tenant.slug.as_str();
    let actor_key = format!("{}:{n}", scope.tenant.issuer);
    let exists = queries::actors::account(scope.db, tenant, &actor_key)
        .await
        .map_err(ApiError::internal)?
        .is_some_and(|a| a.kind == "registered");
    if !exists {
        return Ok(Vouched::NoUser);
    }
    // An adopted account that is bound to a login already belongs to someone.
    let held = logins::login_of(scope.db, tenant, &actor_key)
        .await?
        .is_some();
    if held {
        return Ok(Vouched::Done(Conclusion::Refused(Refusal::of(
            "ts-reclaim-taken",
        ))));
    }
    let store = scope.app.accounts_store();
    let mut cx = scatter_projection::Backend::begin(store).await?;
    let now = crate::edit::now_micros();
    let done = reclaim(
        store,
        scope.app.pipeline(),
        &mut cx,
        tenant,
        &actor_key,
        issuer,
        subject,
        Some(username),
        now,
    )
    .await;
    match done {
        Ok(()) => scatter_projection::Backend::commit(store, cx).await?,
        Err(CreateError::Bound) => {
            let _ = scatter_projection::Backend::rollback(store, cx).await;
            return Ok(Vouched::Done(Conclusion::Refused(Refusal::of(
                "ts-reclaim-taken",
            ))));
        }
        Err(e) => {
            let _ = scatter_projection::Backend::rollback(store, cx).await;
            return Err(ApiError::internal(e));
        }
    }
    Ok(Vouched::Done(
        log_in(scope, &actor_key, previous, true).await?,
    ))
}

async fn link(
    scope: Scope<'_>,
    actor_key: &str,
    issuer: &str,
    subject: &str,
    username: &str,
) -> Result<Conclusion, ApiError> {
    let store = scope.app.accounts_store();
    let mut cx = scatter_projection::Backend::begin(store).await?;
    let done = triplespace_api_ingest::accounts::bind(
        store,
        scope.app.pipeline(),
        &mut cx,
        &scope.tenant.slug,
        actor_key,
        issuer,
        subject,
        Some(username),
        actor_key,
        crate::edit::now_micros(),
    )
    .await;
    match done {
        Ok(()) => {
            scatter_projection::Backend::commit(store, cx).await?;
            Ok(Conclusion::Linked)
        }
        Err(CreateError::Bound) => {
            let _ = scatter_projection::Backend::rollback(store, cx).await;
            Ok(Conclusion::Refused(Refusal::of("ts-oauth-bound-elsewhere")))
        }
        Err(CreateError::StrictIdentity) => {
            let _ = scatter_projection::Backend::rollback(store, cx).await;
            Ok(Conclusion::Refused(Refusal::of("ts-strict-identity")))
        }
        Err(e) => {
            let _ = scatter_projection::Backend::rollback(store, cx).await;
            Err(ApiError::internal(e))
        }
    }
}

/// Whether the tenant is a credential registry (`credentials.registry`; 25 §1).
///
/// # Errors
///
/// If the store fails.
pub async fn registry(scope: Scope<'_>) -> Result<bool, ApiError> {
    let (settings, _) =
        triplespace_accounts::settings::load(scope.db, Some(&scope.tenant.slug)).await?;
    Ok(settings
        .value("credentials.registry")
        .and_then(|v| v.as_bool())
        .unwrap_or(false))
}

/// Refuses a write to a user page or subpage on a credential registry, where they are
/// rendered and never stored (0122 §6; 10 §3.4): `ts-registry-userpage` when any of
/// the namespaces the write touches is `User`.
///
/// # Errors
///
/// The refusal, or the store's failure.
pub async fn no_registry_userpage(
    ctx: &crate::api::Ctx,
    namespaces: &[i32],
) -> Result<(), ApiError> {
    if !namespaces.contains(&2) {
        return Ok(());
    }
    let scope = Scope {
        app: &ctx.app,
        db: ctx.db(),
        tenant: &ctx.tenant,
    };
    if registry(scope).await? {
        return Err(ApiError::new(
            "ts-registry-userpage",
            "User pages on a credential registry are drawn from the account's links and credentials; they cannot be created, edited or moved.",
        ));
    }
    Ok(())
}

/// How long the authentication that created an account stands in for authenticating
/// again when the account is linked (0122 §4).
pub const FRESH_LINK: std::time::Duration = std::time::Duration::from_mins(5);

/// On a credential registry, links the account to the provider's account it was just
/// created from, without sending the holder to the provider again (0122 §4; 07 §3.1):
/// the sign-in method of `issuer` that the account's login gained under five minutes
/// ago is the proof. `None` where there is no such method, or the tenant is no
/// registry: the caller begins the flow.
///
/// # Errors
///
/// If the store fails.
pub async fn link_fresh(
    scope: Scope<'_>,
    me: &str,
    issuer: &str,
) -> Result<Option<Conclusion>, ApiError> {
    if !registry(scope).await? {
        return Ok(None);
    }
    let Some(login) = logins::login_of(scope.db, &scope.tenant.slug, me).await? else {
        return Ok(None);
    };
    let fresh: Vec<_> = bindings::of_login(scope.db, login)
        .await?
        .into_iter()
        .filter(|b| b.issuer == issuer && b.added.elapsed().is_ok_and(|age| age < FRESH_LINK))
        .collect();
    let [binding] = fresh.as_slice() else {
        return Ok(None);
    };
    let username = binding.username.as_deref().unwrap_or(&binding.subject);
    let identity = Identity {
        issuer,
        subject: &binding.subject,
        username,
        name: binding.name.as_deref(),
    };
    account_link(scope, me, identity, Some(username), true)
        .await
        .map(Some)
}

/// What a provider's profile said, for [`account_link`].
#[derive(Clone, Copy)]
struct Identity<'a> {
    issuer: &'a str,
    subject: &'a str,
    username: &'a str,
    name: Option<&'a str>,
}

/// Links the session's account publicly to the provider's account it has just
/// authenticated with (0122 §4; 07 §3.1). An identity bound to no login becomes a sign-in
/// method of the account's login first, since a link is made through a binding (0122 A5);
/// one the account linked under an earlier username is carried to the new one.
async fn account_link(
    scope: Scope<'_>,
    me: &str,
    identity: Identity<'_>,
    was: Option<&str>,
    bound: bool,
) -> Result<Conclusion, ApiError> {
    let refused = |code| Ok(Conclusion::Refused(Refusal::of(code)));
    let Some(issuer) = Scope::registry().by_code(identity.issuer) else {
        return refused("ts-link-unavailable");
    };
    let Some(link) = link_for(issuer, identity.subject, identity.username, identity.name) else {
        return refused("ts-link-unavailable");
    };
    let store = scope.app.accounts_store();
    let tenant = scope.tenant.slug.as_str();
    let now = crate::edit::now_micros();
    let mut cx = scatter_projection::Backend::begin(store).await?;
    let done: Result<(), Result<&'static str, String>> = async {
        if !bound {
            triplespace_api_ingest::accounts::bind(
                store,
                scope.app.pipeline(),
                &mut cx,
                tenant,
                me,
                identity.issuer,
                identity.subject,
                Some(identity.username),
                me,
                now,
            )
            .await
            .map_err(|e| match e {
                CreateError::Bound => Ok("ts-oauth-bound-elsewhere"),
                CreateError::StrictIdentity => Ok("ts-strict-identity"),
                e => Err(e.to_string()),
            })?;
        }
        let failure = |e: LinkFailure| match e {
            LinkFailure::Refused(LinkError::AlreadyLinked { .. }) => Ok("ts-link-taken"),
            LinkFailure::Refused(_) => Ok("ts-link-unavailable"),
            LinkFailure::Store(e) => Err(e),
        };
        if let Some(was) = was.and_then(|u| target_for(issuer, identity.subject, u)) {
            links::refresh(
                store,
                scope.app.pipeline(),
                &mut cx,
                tenant,
                me,
                &was,
                &link,
                now,
            )
            .await
            .map_err(failure)?;
        }
        links::link(store, scope.app.pipeline(), &mut cx, tenant, me, &link, now)
            .await
            .map_err(failure)?;
        Ok(())
    }
    .await;
    match done {
        Ok(()) => {
            scatter_projection::Backend::commit(store, cx).await?;
            Ok(Conclusion::AccountLinked)
        }
        Err(Ok(code)) => {
            let _ = scatter_projection::Backend::rollback(store, cx).await;
            refused(code)
        }
        Err(Err(e)) => {
            let _ = scatter_projection::Backend::rollback(store, cx).await;
            Err(ApiError::internal(e))
        }
    }
}

/// Creates an account bound to an identity, or files a request for one under
/// `account.approval` (0088 §6); then logs in. No password and no challenge; the
/// `createaccount` throttle counts it. Under strict names the account is named after the
/// provider's `username`, and `name` is that or empty (0102 §1, `ts-strict-name`).
///
/// # Errors
///
/// If the store fails.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub async fn create_bound(
    scope: Scope<'_>,
    caller: Caller<'_>,
    issuer: &str,
    subject: &str,
    name: &str,
    username: Option<&str>,
    statement: Option<&str>,
) -> Result<Conclusion, ApiError> {
    let tenant = scope.tenant.slug.as_str();
    let login = bindings::find(scope.db, "", issuer, subject)
        .await?
        .and_then(|h| logins::id_of(&h));
    if let Some(l) = login
        && logins::account_of(scope.db, tenant, l).await?.is_some()
    {
        return Ok(Conclusion::Refused(Refusal::of("ts-oauth-bound")));
    }
    // Under random names the instance draws the name, and none is supplied (0122 §5).
    let drawn = if logins::random_names(scope.db).await? {
        if !name.trim().is_empty() {
            return Ok(Conclusion::Refused(Refusal::of("ts-random-name")));
        }
        let store = scope.app.accounts_store();
        let mut cx = scatter_projection::Backend::begin(store).await?;
        let drawn =
            triplespace_api_ingest::accounts::draw_name(&mut cx, scope.app.secret(), tenant).await;
        scatter_projection::Backend::rollback(store, cx).await?;
        Some(drawn.map_err(ApiError::internal)?)
    } else {
        None
    };
    let name = drawn.as_deref().unwrap_or(name);
    // Under strict names the name is derived, not chosen (0102 §1).
    let derived = if logins::strict_names(scope.db).await? {
        username.and_then(|u| logins::derived_name_for(Scope::registry(), issuer, u))
    } else {
        None
    };
    let name = match &derived {
        Some(d) => {
            let chosen = scatter_actors::actor::UserName::normalize(name);
            if !chosen.is_empty() && chosen.as_str() != d {
                return Ok(Conclusion::Refused(Refusal {
                    code: "ts-strict-name",
                    message: format!(
                        "On this wiki the account is named `{d}`, after the account held with the provider; the name is not chosen."
                    ),
                }));
            }
            d.as_str()
        }
        None => name,
    };
    let approval = crate::modules::account::Policy::load_for(scope.db, tenant).await?;
    if !caller.noratelimit {
        let made = crate::shared::count(
            scope.app,
            scope.db,
            tenant,
            challenge::CREATEACCOUNT,
            caller.address,
            challenge::CREATEACCOUNT_WINDOW,
        )
        .await?;
        if made >= approval.creation_limit {
            return Ok(Conclusion::Refused(Refusal {
                code: "acct_creation_throttle_hit",
                message: format!(
                    "Visitors to this wiki using your IP address have created {} accounts in the last day, which is the maximum allowed in this time period.",
                    approval.creation_limit
                ),
            }));
        }
    }
    let store = scope.app.accounts_store();
    {
        let mut cx = scatter_projection::Backend::begin(store).await?;
        let checked = if derived.is_some() || drawn.is_some() {
            triplespace_api_ingest::accounts::check_derived(
                &mut cx,
                scope.app.secret(),
                tenant,
                name,
            )
            .await
        } else {
            triplespace_api_ingest::accounts::check_available(
                &mut cx,
                scope.app.secret(),
                tenant,
                name,
            )
            .await
        };
        scatter_projection::Backend::rollback(store, cx).await?;
        match checked {
            Ok(_) => {}
            Err(CreateError::InvalidName(_) | CreateError::Taken) => {
                return Ok(Conclusion::NameTaken);
            }
            Err(CreateError::Reserved(_) | CreateError::Tombstoned) => {
                return Ok(Conclusion::Refused(Refusal::of("ts-name-reserved")));
            }
            Err(e) => return Err(ApiError::internal(e)),
        }
    }
    if approval.approval {
        let statement = (approval.statement != "off").then_some(statement).flatten();
        let filed = requests::file_external(
            scope.db,
            tenant,
            name,
            issuer,
            subject,
            statement,
            caller.address,
            approval.expiry_secs,
        )
        .await;
        if let Err(e) = filed {
            if e.to_string().contains("account_request_name") {
                return Ok(Conclusion::NameTaken);
            }
            return Err(ApiError::internal(e));
        }
        crate::shared::record(
            scope.app,
            scope.db,
            tenant,
            challenge::CREATEACCOUNT,
            caller.address,
        )
        .await?;
        return Ok(Conclusion::Requested);
    }
    let mut cx = scatter_projection::Backend::begin(store).await?;
    let created = create(
        store,
        scope.app.pipeline(),
        &mut cx,
        scope.app.secret(),
        tenant,
        name,
        Credential::External {
            issuer,
            subject,
            username,
        },
        None,
        "createaccount",
        crate::edit::now_micros(),
    )
    .await;
    let actor_key = match created {
        Ok(k) => {
            scatter_projection::Backend::commit(store, cx).await?;
            k
        }
        Err(e) => {
            let _ = scatter_projection::Backend::rollback(store, cx).await;
            return match e {
                CreateError::InvalidName(_) | CreateError::Taken => Ok(Conclusion::NameTaken),
                CreateError::Bound => Ok(Conclusion::Refused(Refusal::of("ts-oauth-bound"))),
                CreateError::Reserved(_) | CreateError::Tombstoned => {
                    Ok(Conclusion::Refused(Refusal::of("ts-name-reserved")))
                }
                CreateError::StrictName(_) => {
                    Ok(Conclusion::Refused(Refusal::of("ts-strict-name")))
                }
                CreateError::RandomName => Ok(Conclusion::Refused(Refusal::of("ts-random-name"))),
                other => Err(ApiError::internal(other)),
            };
        }
    };
    crate::shared::record(
        scope.app,
        scope.db,
        tenant,
        challenge::CREATEACCOUNT,
        caller.address,
    )
    .await?;
    log_in(scope, &actor_key, caller.session, false).await
}

/// The session's pending identity, as `GET /auth/pending` shows it: the issuer's code
/// and name and the provider's username.
///
/// # Errors
///
/// If the store fails.
pub async fn pending(scope: Scope<'_>, session: &str) -> Result<Option<(Flow, Value)>, ApiError> {
    let Some(flow) =
        crate::flows::pending(scope.app, scope.db, &scope.tenant.slug, session).await?
    else {
        return Ok(None);
    };
    let Some(Outcome::Identity { username, .. }) = &flow.outcome else {
        return Ok(None);
    };
    let name = Scope::registry()
        .by_code(&flow.issuer)
        .map_or_else(|| flow.issuer.clone(), |i| i.name.clone());
    let mut v = serde_json::json!({
        "issuer": flow.issuer,
        "issuer_name": name,
        "username": username,
    });
    // Under strict names, the name the account will have (0102 §1).
    if logins::strict_names(scope.db).await?
        && let Some(d) = logins::derived_name_for(Scope::registry(), &flow.issuer, username)
    {
        v["name"] = serde_json::Value::String(d);
    }
    // Under random names, that the name will be drawn (0122 §5).
    if logins::random_names(scope.db).await? {
        v["random"] = serde_json::Value::Bool(true);
    }
    Ok(Some((flow, v)))
}

/// The origin of an issuer's authorization endpoint, which a page posting to the API's
/// start route lets its forms be redirected to (`form-action`, 0088 §5).
#[must_use]
pub fn authorize_origin(issuer: &Issuer) -> Option<String> {
    let o = issuer.oauth.as_ref()?;
    url::Url::parse(&o.authorize)
        .ok()
        .map(|u| u.origin().ascii_serialization())
}

/// What a login button names an issuer: its `oauth.label`, else its name.
#[must_use]
pub fn label(issuer: &Issuer) -> String {
    issuer
        .oauth
        .as_ref()
        .map_or_else(|| issuer.name.clone(), |o| o.label.clone())
}

/// Whether a return URL is on the tenant's own origin (0088 §5).
#[must_use]
pub fn same_origin(tenant: &Tenant, url: &str) -> bool {
    let (Ok(u), Ok(b)) = (url::Url::parse(url), url::Url::parse(&tenant.public_base)) else {
        return false;
    };
    u.scheme() == b.scheme()
        && u.host_str() == b.host_str()
        && u.port_or_known_default() == b.port_or_known_default()
}
