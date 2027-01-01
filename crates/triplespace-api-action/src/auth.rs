//! Who is asking (0013 §7 step 1; 0024 §4; 0056 §1): the session cookie or the bearer
//! header, resolved through `triplespace-accounts`; the CSRF check every write makes; and
//! the cookie attributes a session is sent with.

use axum::http::HeaderMap;
use scatter_actors::UserName;
use scatter_actors::evaluate::{Effective, Narrowing, Taken};
use tokio_postgres::GenericClient;
use triplespace_accounts::identity::{Auth, Identity, resolve};
use triplespace_accounts::session::COOKIE;
use triplespace_accounts::token;

use crate::app::{App, Mode};
use crate::params::Params;
use crate::response::ApiError;

/// The request's session cookie value, if any.
#[must_use]
pub fn session_cookie(headers: &HeaderMap) -> Option<String> {
    for v in headers.get_all(axum::http::header::COOKIE) {
        let Ok(text) = v.to_str() else { continue };
        for pair in text.split(';') {
            let pair = pair.trim();
            if let Some(value) = pair.strip_prefix(COOKIE).and_then(|r| r.strip_prefix('=')) {
                return Some(value.trim().to_string());
            }
        }
    }
    None
}

/// The bearer credential, if any. A credential in a URL is never accepted (0056 §1).
#[must_use]
pub fn bearer(headers: &HeaderMap) -> Option<String> {
    headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(|v| v.trim().to_string())
}

/// The resolved caller.
#[derive(Debug, Clone)]
pub struct Caller {
    /// Who.
    pub identity: Identity,
    /// What they may do.
    pub effective: Effective,
    /// The block the request's address is under (09 §3.5).
    pub address_block: Option<AddressBlocked>,
    /// What the credential and the blocks on the address leave out of the account's rights,
    /// for a job the request queues (09 §9.5).
    pub narrowing: Narrowing,
}

/// A block on the request's address: one set by hand, or an autoblock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddressBlocked {
    /// Its ID.
    pub id: i64,
    /// What it removes; `None` is everything but `read`.
    pub removes: Option<Vec<String>>,
    /// When it lapses, in microseconds since the epoch; `None` is never.
    pub expires: Option<u64>,
    /// Whether it is an autoblock.
    pub automatic: bool,
    /// Why it was set; empty for an autoblock.
    pub reason: String,
    /// Whether it leaves requests made logged in alone.
    pub anon_only: bool,
    /// Whether it is the farm's, in force on every tenant (0028 §4).
    pub farm: bool,
}

impl Caller {
    /// Resolves the request's caller on the tenant. A session or API key is looked up through
    /// `ops.caller_session` and `ops.caller_key`, so that the public API's own connection,
    /// which may not read `private`, resolves it (0013 §4, A101).
    pub async fn resolve<C: GenericClient>(
        client: &C,
        tenant: &str,
        headers: &HeaderMap,
    ) -> Result<Self, ApiError> {
        let cookie = session_cookie(headers);
        let bearer = bearer(headers);
        // Resolved once per request, and once per page of the embedded site (0057 §4).
        if let Some(held) = crate::rate::held_caller(tenant, cookie.as_deref(), bearer.as_deref()) {
            return Ok(held);
        }
        let caller =
            Self::resolve_at(client, tenant, headers, crate::rate::client_address()).await?;
        crate::rate::hold_caller(tenant, cookie.as_deref(), bearer.as_deref(), &caller);
        Ok(caller)
    }

    /// [`Self::resolve`] for a request from `address`, as things are now: for a response that
    /// goes on after its request was handled, as a stream does. What the request's own
    /// handling knows of itself, its address among it, is gone by then, so the response keeps
    /// the address ([`crate::rate::client_address`]) and asks with it.
    ///
    /// # Errors
    ///
    /// As [`Self::resolve`].
    pub async fn resolve_at<C: GenericClient>(
        client: &C,
        tenant: &str,
        headers: &HeaderMap,
        address: Option<std::net::IpAddr>,
    ) -> Result<Self, ApiError> {
        let cookie = session_cookie(headers);
        let bearer = bearer(headers);
        let auth = match (&bearer, &cookie) {
            (Some(b), _) => Auth::Bearer(b),
            (None, Some(c)) => Auth::Cookie(c),
            (None, None) => Auth::None,
        };
        let r = resolve(client, tenant, auth).await?;
        let mut caller = Self {
            narrowing: Narrowing {
                grants: r.identity.credential.as_ref().map(|c| c.grants.clone()),
                blocks: Vec::new(),
            },
            identity: r.identity,
            effective: r.effective,
            address_block: None,
        };
        if let Some(address) = address {
            caller.apply_address_blocks(client, tenant, address).await?;
        }
        Ok(caller)
    }

    /// Takes away what the blocks on the request's address remove (09 §3.5). A block
    /// set by hand on the address or a range holding it, by the tenant or farm-wide,
    /// applies to an anonymous caller, and unless it is `anon_only` to every account
    /// but a holder of `ipblock-exempt`. An autoblock, on an address a blocked account
    /// wrote from, applies to an anonymous caller and to every other account but a
    /// holder of `ipblock-exempt`.
    async fn apply_address_blocks<C: GenericClient>(
        &mut self,
        client: &C,
        tenant: &str,
        address: std::net::IpAddr,
    ) -> Result<(), ApiError> {
        let anonymous = self.identity.actor_key.is_none();
        let exempt = self.effective.holds("ipblock-exempt");
        let held = triplespace_accounts::ip_block::of_address(client, tenant, address).await?;
        let mut blocks: Vec<AddressBlocked> = held
            .into_iter()
            .filter(|b| anonymous || !(b.anon_only || exempt))
            .map(|b| AddressBlocked {
                id: b.id,
                removes: b.removes,
                expires: b.expires,
                automatic: false,
                reason: b.reason,
                anon_only: b.anon_only,
                farm: b.farm,
            })
            .collect();
        if !exempt {
            let auto = triplespace_accounts::autoblock::of_address(
                client,
                tenant,
                address,
                self.identity.actor_key.as_deref(),
            )
            .await?;
            blocks.extend(auto.into_iter().map(|b| AddressBlocked {
                id: b.id,
                removes: b.removes,
                expires: Some(b.expires),
                automatic: true,
                reason: String::new(),
                anon_only: false,
                farm: false,
            }));
        }
        if blocks.is_empty() {
            return Ok(());
        }
        let suppression = triplespace_accounts::groups::suppress_group(client, tenant).await?;
        for block in blocks {
            let taken = Taken(block.removes.clone());
            self.effective.take(|p| taken.takes(p), &suppression);
            self.narrowing.blocks.push(taken);
            // A refusal names one: a block set by hand before an autoblock, and among
            // each kind the first found (the tenant's before the farm's and the
            // narrowest range of each; the newest autoblock).
            if self.address_block.is_none() {
                self.address_block = Some(block);
            }
        }
        Ok(())
    }

    /// Whether a session is attached (anonymous ones included).
    #[must_use]
    pub fn has_session(&self) -> bool {
        self.identity.session.is_some()
    }

    /// Checks what the client says of who is asking, `assert` and `assertuser` (18 §1.8):
    /// whether the request still has the account the client thinks it has. A bot whose
    /// session has expired is refused by it, and does not write as no one.
    ///
    /// # Errors
    ///
    /// `assertanonfailed`, `assertuserfailed`, `assertbotfailed` or
    /// `assertnameduserfailed`; `badvalue` for an `assert` there is none of.
    pub fn check_asserted(&self, params: &Params) -> Result<(), ApiError> {
        let (code, key) = match params.get("assert") {
            Some("anon") if self.identity.is_authenticated() => {
                ("assertanonfailed", "apierror-assertanonfailed")
            }
            Some("user") if !self.identity.is_authenticated() => {
                ("assertuserfailed", "apierror-assertuserfailed")
            }
            Some("bot") if !self.effective.holds("bot") => {
                ("assertbotfailed", "apierror-assertbotfailed")
            }
            None | Some("anon" | "user" | "bot") => return self.check_named(params),
            Some(other) => return Err(ApiError::bad_value("assert", other)),
        };
        Err(ApiError::says(code, key, &[]))
    }

    /// `assertuser`: the caller is the account of that name, compared as every account
    /// name is ([`UserName::normalize`]).
    fn check_named(&self, params: &Params) -> Result<(), ApiError> {
        let Some(asserted) = params.get("assertuser") else {
            return Ok(());
        };
        let name = self.identity.name.as_deref();
        if name.is_some_and(|n| UserName::normalize(n) == UserName::normalize(asserted)) {
            return Ok(());
        }
        Err(ApiError::says(
            "assertnameduserfailed",
            "apierror-assertnameduserfailed",
            &[&asserted],
        ))
    }

    /// The token of a type for this caller: derived from the session or key; the
    /// anonymous constant without either.
    #[must_use]
    pub fn token(&self, app: &App, token_type: &str) -> String {
        match self.identity.token_binding() {
            Some(b) => app.secret().token(token_type, b),
            None => token::ANONYMOUS.to_string(),
        }
    }

    /// Checks a write's CSRF token (compat §2.5; 0056 §1): required in the body of a POST.
    pub fn check_csrf(&self, app: &App, params: &Params) -> Result<(), ApiError> {
        self.check_token(app, params, "csrf")
    }

    /// Checks a write's token of the given type (`csrf`, or `userrights` for
    /// `action=userrights`, as MediaWiki has it): required in the body of a POST.
    pub fn check_token(
        &self,
        app: &App,
        params: &Params,
        token_type: &str,
    ) -> Result<(), ApiError> {
        if !params.posted {
            return Err(ApiError::must_be_posted(
                params.get("action").unwrap_or_default(),
            ));
        }
        let Some(presented) = params.get("token") else {
            return Err(ApiError::missing_param("token"));
        };
        if !params.in_body("token") {
            return Err(ApiError::says(
                "mustpostparams",
                "apierror-mustpostparams",
                &[&"token"],
            ));
        }
        let ok = match self.identity.token_binding() {
            Some(b) => app.secret().check(token_type, b, presented),
            None => presented == token::ANONYMOUS,
        };
        if ok {
            Ok(())
        } else {
            Err(ApiError::says("badtoken", "apierror-badtoken", &[]))
        }
    }

    /// `permissiondenied` unless the permission is held anywhere, scoped or not (09
    /// §3.4): for a module that then checks it on its target, with the target's
    /// enclosures ([`scatter_actors::acl::check_on`]).
    pub fn require_somewhere(&self, permission: &str) -> Result<(), ApiError> {
        if self.effective.holds_somewhere(permission) {
            Ok(())
        } else {
            Err(self.denied(permission))
        }
    }

    /// The refusal for a permission not held: MediaWiki's `blocked` where the account's
    /// own block removes it (09 §3.3), `blocked` or `autoblocked` where a block on the
    /// request's address does (09 §3.5), and `permissiondenied` otherwise.
    fn denied(&self, permission: &str) -> ApiError {
        if self.identity.blocked.contains(permission) {
            return ApiError::says("blocked", "apierror-blocked", &[]);
        }
        let by_address = self.address_block.as_ref().filter(|b| {
            b.removes
                .as_ref()
                .is_none_or(|list| list.iter().any(|p| p == permission))
                && permission != "read"
        });
        match by_address {
            Some(b) if b.automatic => ApiError::says("autoblocked", "apierror-autoblocked", &[]),
            Some(b) if b.farm => ApiError::says("blocked", "ts-apierror-blocked-address-farm", &[]),
            Some(_) => ApiError::says("blocked", "ts-apierror-blocked-address", &[]),
            None => ApiError::permission_denied(permission),
        }
    }

    /// `permissiondenied` unless the permission is held everywhere.
    pub fn require(&self, permission: &str) -> Result<(), ApiError> {
        if self.effective.holds(permission) {
            Ok(())
        } else {
            Err(self.denied(permission))
        }
    }
}

/// The `Set-Cookie` header for a session (0056 §1): `HttpOnly`, `SameSite=Lax`, `Secure`
/// except in development mode over plain HTTP.
#[must_use]
pub fn set_cookie(app: &App, session_id: &str, max_age_secs: u64) -> String {
    let secure = if app.config().mode == Mode::Development {
        ""
    } else {
        "; Secure"
    };
    format!("{COOKIE}={session_id}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age_secs}{secure}")
}

/// The `Set-Cookie` header that ends a session.
#[must_use]
pub fn clear_cookie() -> String {
    format!("{COOKIE}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0")
}
