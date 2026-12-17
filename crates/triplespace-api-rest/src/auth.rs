//! Login through external issuers, the site's door (0088 §5–§7; 18 §3.2): the browser
//! posts an issuer's button straight here, the provider returns here, and the API
//! redirects to the page the site passed, so the provider's code never reaches the web
//! tier (0057 §7).
//!
//! - `POST /auth/{issuer}/start`: `purpose=login` with the session's `logintoken`, or
//!   `purpose=link` with its CSRF `token`, and `returnto`, a title; `303` to the
//!   provider.
//! - `GET /auth/{issuer}/callback`: the URL registered with the provider. For a flow the
//!   site began, the outcome is applied to the session it began in and the answer is a
//!   `303` to `returnto`, to `Special:CreateAccount` for an identity with no account, or
//!   to `Special:UserLogin` (`Special:Account` for `link`) with `tserror`. For a flow
//!   the Action API began, a `303` to its return URL with `state`.
//! - `GET /auth/pending`: the session's pending identity, to that session only.
//! - `GET /account`: the holder's name, sign-in methods and public account links.
//! - `POST /account/links`: `issuer` and the CSRF `token`; begins the flow that links the
//!   session's account publicly to the account it holds with that provider (0122 §4), a
//!   `303` to the provider, which returns to the callback above.
//! - `DELETE /account/links/{target}?token=…`: unlinks, by erasing the link's record.
//!
//! Every answer is `no-store`.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use axum::body::Bytes;
use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse as _, Response};
use percent_encoding::utf8_percent_encode;
use serde_json::{Value, json};
use triplespace_accounts::oauth::{Door, Purpose};
use triplespace_accounts::requests::Outcome as RequestOutcome;
use triplespace_accounts::{bindings, password};
use triplespace_api_action::App;
use triplespace_api_action::auth::{Caller, set_cookie};
use triplespace_api_action::external::{self, Conclusion, Scope};
use triplespace_api_action::forwarded::Origin;
use triplespace_api_action::http_cache::{self, Class};
use triplespace_api_action::tenant::{self, Tenant};
use triplespace_api_action::{QUERY, TITLE_SEGMENT};
use triplespace_api_ingest::links;

use crate::entity_route::{error, internal};

/// A `303 See Other`, never stored, with a session cookie where one is set.
fn see_other(location: &str, cookie: Option<String>) -> Response {
    let mut r = StatusCode::SEE_OTHER.into_response();
    let h = r.headers_mut();
    if let Ok(v) = HeaderValue::from_str(location) {
        h.insert(header::LOCATION, v);
    }
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    if let Some(c) = cookie
        && let Ok(v) = HeaderValue::from_str(&c)
    {
        h.insert(header::SET_COOKIE, v);
    }
    r
}

fn enc(s: &str) -> String {
    utf8_percent_encode(s, QUERY).to_string()
}

/// A page of the site by title, as a path.
fn wiki(title: &str) -> String {
    format!(
        "/wiki/{}",
        utf8_percent_encode(&title.replace(' ', "_"), TITLE_SEGMENT)
    )
}

/// A `returnto` the site passed: a title, never a URL or a path (0057 §7).
fn title_of(returnto: Option<&str>) -> Option<String> {
    let t = returnto?.trim();
    (!t.is_empty() && !t.contains("://") && !t.starts_with('/') && !t.starts_with('\\'))
        .then(|| t.to_string())
}

/// Where a refusal sends the person: the login page, or for `link` and an account link
/// the account page.
fn refused(purpose: Purpose, code: &str, returnto: Option<&str>) -> Response {
    let location = if purpose == Purpose::Link || purpose == Purpose::AccountLink {
        format!(
            "{}?tserror={}#{}",
            wiki("Special:Account"),
            enc(code),
            if purpose == Purpose::Link {
                "sign-in-methods"
            } else {
                "linked-accounts"
            }
        )
    } else {
        let mut l = format!("{}?tserror={}", wiki("Special:UserLogin"), enc(code));
        if let Some(t) = returnto {
            let _ = write!(l, "&returnto={}", enc(t));
        }
        l
    };
    see_other(&location, None)
}

/// Where a link that was just made sends the person.
fn linked() -> Response {
    see_other(
        &format!(
            "{}?tsnotice=ts-link-made#linked-accounts",
            wiki("Special:Account")
        ),
        None,
    )
}

/// Where a registry sends a person whose account was just created: to link the accounts
/// they hold (25 §2.1).
fn link_prompt() -> String {
    format!(
        "{}?tsnotice=ts-link-prompt#linked-accounts",
        wiki("Special:Account")
    )
}

async fn prelude(
    app: &App,
    client: &tokio_postgres::Client,
    origin: &Origin,
    headers: &HeaderMap,
) -> Result<(Tenant, Caller), Response> {
    let tenant = match tenant::resolve(app, client, origin, headers).await {
        Ok(Some(t)) => t,
        Ok(None) => {
            return Err(error(
                StatusCode::MISDIRECTED_REQUEST,
                "misdirected",
                "not a tenant of this instance",
            ));
        }
        Err(e) => return Err(internal(&e)),
    };
    let caller = Caller::resolve(client, &tenant.slug, headers)
        .await
        .map_err(|e| internal(&e.info))?;
    Ok((tenant, caller))
}

/// `POST /auth/{issuer}/start`.
pub async fn start(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    Path(issuer): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let client = match triplespace_api_action::lease::get(app.accounts_pool()).await {
        Ok(c) => c,
        Err(e) => return internal(&e),
    };
    let (tenant, caller) = match prelude(&app, &client, &origin, &headers).await {
        Ok(t) => t,
        Err(r) => return r,
    };
    let form: BTreeMap<String, String> = url::form_urlencoded::parse(&body).into_owned().collect();
    let purpose = match form.get("purpose").map_or("login", String::as_str) {
        "link" => Purpose::Link,
        _ => Purpose::Login,
    };
    begin(&app, &client, &tenant, &caller, &issuer, purpose, &form).await
}

/// `POST /account/links`: begins the flow that links the session's account publicly to
/// the account it holds with `issuer` (0122 §4; 07 §3.1), which authenticates the holder
/// again. The callback concludes it.
pub async fn link_start(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let client = match triplespace_api_action::lease::get(app.accounts_pool()).await {
        Ok(c) => c,
        Err(e) => return internal(&e),
    };
    let (tenant, caller) = match prelude(&app, &client, &origin, &headers).await {
        Ok(t) => t,
        Err(r) => return r,
    };
    let form: BTreeMap<String, String> = url::form_urlencoded::parse(&body).into_owned().collect();
    let issuer = form.get("issuer").cloned().unwrap_or_default();
    begin(
        &app,
        &client,
        &tenant,
        &caller,
        &issuer,
        Purpose::AccountLink,
        &form,
    )
    .await
}

/// Begins a flow in the caller's session, checking the token its purpose takes.
async fn begin(
    app: &App,
    client: &tokio_postgres::Client,
    tenant: &Tenant,
    caller: &Caller,
    issuer: &str,
    purpose: Purpose,
    form: &BTreeMap<String, String>,
) -> Response {
    let returnto = title_of(form.get("returnto").map(String::as_str));
    let (token_type, field) = match purpose {
        Purpose::Link | Purpose::AccountLink => ("csrf", "token"),
        _ => ("login", "logintoken"),
    };
    let session = caller.identity.session.as_ref().map(|s| s.id.clone());
    let token_ok = match (&session, form.get(field)) {
        (Some(s), Some(t)) => app.secret().check(token_type, s, t),
        _ => false,
    };
    let Some(session) = session.filter(|_| token_ok) else {
        return refused(purpose, "ts-oauth-state", returnto.as_deref());
    };
    if (purpose == Purpose::Link || purpose == Purpose::AccountLink)
        && (caller.identity.actor_key.is_none() || caller.identity.operator.is_some())
    {
        return refused(purpose, "ts-oauth-state", returnto.as_deref());
    }
    let scope = Scope {
        app,
        db: client,
        tenant,
    };
    // On a registry, the authentication that just created the account stands in for
    // authenticating again (0122 §4).
    if purpose == Purpose::AccountLink
        && let Some(me) = caller.identity.actor_key.as_deref()
    {
        match external::link_fresh(scope, me, issuer).await {
            Ok(Some(Conclusion::AccountLinked)) => return linked(),
            Ok(Some(Conclusion::Refused(r))) => {
                return refused(purpose, r.code, returnto.as_deref());
            }
            Ok(_) => {}
            Err(e) => return internal(&e.info),
        }
    }
    match external::start(
        scope,
        &session,
        issuer,
        purpose,
        Door::Site,
        None,
        returnto.as_deref(),
    )
    .await
    {
        Ok(Ok(url)) => see_other(&url, None),
        Ok(Err(r)) => refused(purpose, r.code, returnto.as_deref()),
        Err(e) => internal(&e.info),
    }
}

/// `GET /auth/{issuer}/callback`.
#[allow(clippy::too_many_lines)]
pub async fn callback(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    Path(issuer): Path<String>,
    Query(q): Query<BTreeMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let client = match triplespace_api_action::lease::get(app.accounts_pool()).await {
        Ok(c) => c,
        Err(e) => return internal(&e),
    };
    let (tenant, caller) = match prelude(&app, &client, &origin, &headers).await {
        Ok(t) => t,
        Err(r) => return r,
    };
    let scope = Scope {
        app: &app,
        db: &client,
        tenant: &tenant,
    };
    let Some(state) = q.get("state") else {
        return refused(Purpose::Login, "ts-oauth-state", None);
    };
    let flow = match external::answer(
        scope,
        &issuer,
        state,
        q.get("code").map(String::as_str),
        q.get("error").map(String::as_str),
    )
    .await
    {
        Ok(Ok(f)) => f,
        Ok(Err(r)) => return refused(Purpose::Login, r.code, None),
        Err(e) => return internal(&e.info),
    };
    if flow.door == Door::Action {
        let back = flow.returnto.clone().unwrap_or_default();
        let sep = if back.contains('?') { '&' } else { '?' };
        return see_other(&format!("{back}{sep}state={}", enc(state)), None);
    }
    let address = triplespace_accounts::challenge::address_key(origin.client.or(origin.peer));
    let conclusion = external::conclude(
        scope,
        &flow,
        external::Caller {
            session: caller.identity.session.as_ref().map(|s| s.id.as_str()),
            actor_key: caller.identity.actor_key.as_deref(),
            address: &address,
            noratelimit: caller.effective.holds("noratelimit"),
        },
    )
    .await;
    let returnto = flow.returnto.as_deref();
    match conclusion {
        Ok(Conclusion::LoggedIn {
            session, reclaimed, ..
        }) => {
            let cookie = set_cookie(
                &app,
                &session.id,
                triplespace_accounts::session::LIFETIME.as_secs(),
            );
            let location = if reclaimed {
                let mut l = format!("{}?tsnotice=ts-reclaimed", wiki("Special:UserLogin"));
                if let Some(t) = returnto {
                    let _ = write!(l, "&returnto={}", enc(t));
                }
                l
            } else if flow.purpose == Purpose::Create
                && external::registry(scope).await.unwrap_or(false)
            {
                link_prompt()
            } else {
                wiki(returnto.unwrap_or("Main Page"))
            };
            see_other(&location, Some(cookie))
        }
        Ok(Conclusion::Pending { .. }) => {
            let mut l = wiki("Special:CreateAccount");
            if let Some(t) = returnto {
                let _ = write!(l, "?returnto={}", enc(t));
            }
            see_other(&l, None)
        }
        Ok(Conclusion::Requested) => refused(flow.purpose, "ts-account-requested", returnto),
        Ok(Conclusion::Linked) => see_other(
            &format!(
                "{}?tsnotice=ts-linked#sign-in-methods",
                wiki("Special:Account")
            ),
            None,
        ),
        Ok(Conclusion::AccountLinked) => linked(),
        Ok(Conclusion::Refused(r)) => refused(flow.purpose, r.code, returnto),
        Ok(Conclusion::Request(RequestOutcome::Pending)) => {
            refused(flow.purpose, "ts-account-pending", returnto)
        }
        Ok(Conclusion::Request(RequestOutcome::Rejected(_))) => {
            refused(flow.purpose, "ts-account-rejected", returnto)
        }
        Ok(Conclusion::NameTaken) => refused(flow.purpose, "userexists", returnto),
        Err(e) => internal(&e.info),
    }
}

fn no_store(headers: &HeaderMap, body: &Value) -> Response {
    http_cache::respond(
        headers,
        StatusCode::OK,
        "application/json; charset=utf-8",
        body.to_string(),
        Class::Private,
        &[],
    )
}

/// `GET /auth/pending`.
pub async fn pending(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    headers: HeaderMap,
) -> Response {
    let client = match triplespace_api_action::lease::get(app.accounts_pool()).await {
        Ok(c) => c,
        Err(e) => return internal(&e),
    };
    let (tenant, caller) = match prelude(&app, &client, &origin, &headers).await {
        Ok(t) => t,
        Err(r) => return r,
    };
    let Some(session) = caller.identity.session.as_ref() else {
        return error(
            StatusCode::NOT_FOUND,
            "ts-no-pending",
            "no pending identity",
        );
    };
    let scope = Scope {
        app: &app,
        db: &client,
        tenant: &tenant,
    };
    match external::pending(scope, &session.id).await {
        Ok(Some((_, v))) => no_store(&headers, &v),
        Ok(None) => error(
            StatusCode::NOT_FOUND,
            "ts-no-pending",
            "no pending identity",
        ),
        Err(e) => internal(&e.info),
    }
}

fn seconds(t: std::time::SystemTime) -> u64 {
    t.duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// `GET /account`: the holder's name and sign-in methods (0088 §7; 19 §2.4).
pub async fn account(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    headers: HeaderMap,
) -> Response {
    let client = match triplespace_api_action::lease::get(app.accounts_pool()).await {
        Ok(c) => c,
        Err(e) => return internal(&e),
    };
    let (tenant, caller) = match prelude(&app, &client, &origin, &headers).await {
        Ok(t) => t,
        Err(r) => return r,
    };
    let Some(me) = caller.identity.actor_key.clone() else {
        return error(
            StatusCode::UNAUTHORIZED,
            "notloggedin",
            "an account page belongs to an account; log in",
        );
    };
    let scope = Scope {
        app: &app,
        db: &client,
        tenant: &tenant,
    };
    let result: Result<Value, triplespace_api_action::ApiError> = async {
        let offered = external::offered(scope).await?;
        let registry = scatter_actors::issuer::IssuerRegistry::default_registry();
        // The login's sign-in methods (0089 §3); an account bound to none has none.
        let login = caller.identity.login;
        let mine = match login {
            Some(l) => bindings::of_login(&**client, l).await?,
            None => Vec::new(),
        };
        let has_password = match login {
            Some(l) => password::has(&**client, l).await?,
            None => false,
        };
        let rows: Vec<Value> = mine
            .iter()
            .map(|b| {
                let label = registry
                    .by_code(&b.issuer)
                    .map_or_else(|| b.issuer.clone(), external::label);
                json!({
                    "issuer": b.issuer,
                    "label": label,
                    "added": seconds(b.added),
                    "last_used": b.last_used.map(seconds),
                    "available": offered.iter().any(|i| i.code == b.issuer),
                })
            })
            .collect();
        let can_add: Vec<Value> = offered
            .iter()
            .filter(|i| !mine.iter().any(|b| b.issuer == i.code))
            .map(|i| json!({"issuer": i.code, "label": external::label(i)}))
            .collect();
        // Whether the last external identity must stay (0101 §1).
        let external_required = triplespace_accounts::logins::external_required(&**client).await?;
        // The public links (0122 §4), and the issuers still to link: each offered
        // issuer the account holds no link under.
        let held = links::of(&**client, &tenant.slug, &me)
            .await
            .map_err(triplespace_api_action::ApiError::internal)?;
        let links: Vec<Value> = held
            .iter()
            .map(|(target, row)| {
                let issuer = registry.by_code(&row.issuer);
                json!({
                    "target": target.to_string(),
                    "issuer": row.issuer,
                    "label": issuer.map_or_else(|| row.issuer.clone(), external::label),
                    "username": row.username,
                    "name": row.name,
                    "url": row.username.as_deref().and_then(|u| {
                        issuer.and_then(|i| i.oauth.as_ref()).and_then(|o| o.page_for(u))
                    }),
                })
            })
            .collect();
        let can_link: Vec<Value> = if caller.identity.operator.is_some() {
            Vec::new()
        } else {
            offered
                .iter()
                .filter(|i| !held.iter().any(|(_, row)| row.issuer == i.code))
                .map(|i| json!({"issuer": i.code, "label": external::label(i)}))
                .collect()
        };
        Ok(json!({
            "links": links,
            "can_link": can_link,
            "actor": me,
            "name": caller.identity.name,
            "password": has_password,
            "bindings": rows,
            "can_add": can_add,
            "ways": rows.len() + usize::from(has_password),
            "external_required": external_required,
        }))
    }
    .await;
    match result {
        Ok(v) => no_store(&headers, &v),
        Err(e) => internal(&e.info),
    }
}

/// `DELETE /account/links/{target}?token=…`: removes the link the caller's account holds
/// to `target`, as `GET /account` lists it, by erasing the link's record (0007 §7). The
/// sign-in method behind it stays.
pub async fn unlink(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    headers: HeaderMap,
    Path(target): Path<String>,
    Query(q): Query<BTreeMap<String, String>>,
) -> Response {
    let client = match triplespace_api_action::lease::get(app.accounts_pool()).await {
        Ok(c) => c,
        Err(e) => return internal(&e),
    };
    let (tenant, caller) = match prelude(&app, &client, &origin, &headers).await {
        Ok(t) => t,
        Err(r) => return r,
    };
    let Some(me) = caller.identity.actor_key.clone() else {
        return error(
            StatusCode::UNAUTHORIZED,
            "notloggedin",
            "a link belongs to an account; log in",
        );
    };
    // A DELETE has no body to carry the token, so a session's token comes as `token=`.
    let token: serde_json::Map<String, Value> = q
        .get("token")
        .map(|t| serde_json::Map::from_iter([("token".to_string(), Value::String(t.clone()))]))
        .unwrap_or_default();
    if let Err(r) = crate::settings::check_token(&app, &caller, &headers, &token) {
        return r;
    }
    let none = || {
        error(
            StatusCode::NOT_FOUND,
            "ts-no-link",
            "the account holds no such link",
        )
    };
    let registry = scatter_actors::issuer::IssuerRegistry::default_registry();
    let Some(target) = scatter_actors::LinkTarget::parse(&target, registry) else {
        return none();
    };
    let store = app.accounts_store();
    let mut cx = match scatter_projection::Backend::begin(store).await {
        Ok(cx) => cx,
        Err(e) => return internal(&e),
    };
    let done = links::unlink(
        store,
        app.pipeline(),
        &mut cx,
        &tenant.slug,
        &me,
        &target,
        triplespace_api_action::edit::now_micros(),
    )
    .await;
    match done {
        Ok(true) => match scatter_projection::Backend::commit(store, cx).await {
            Ok(()) => no_store(&headers, &json!({"unlinked": target.to_string()})),
            Err(e) => internal(&e),
        },
        Ok(false) => {
            let _ = scatter_projection::Backend::rollback(store, cx).await;
            none()
        }
        Err(e) => {
            let _ = scatter_projection::Backend::rollback(store, cx).await;
            internal(&e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::title_of;

    // 0057 §7: the auth routes take a `returnto` that is a title of the wiki, never a URL
    // or a path, so a sign-in never ends by sending the browser somewhere else.
    #[test]
    fn returnto_is_a_title_never_a_url() {
        assert_eq!(title_of(Some("Main Page")).as_deref(), Some("Main Page"));
        assert_eq!(title_of(Some(" Item:Q1 ")).as_deref(), Some("Item:Q1"));
        for not_a_title in [
            "https://evil.example/",
            "//evil.example/",
            "/wiki/Main_Page",
            "\\\\evil.example",
            "javascript://x",
            "",
            "  ",
        ] {
            assert_eq!(title_of(Some(not_a_title)), None, "{not_a_title}");
        }
        assert_eq!(title_of(None), None);
    }
}
