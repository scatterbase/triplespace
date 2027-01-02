//! `api.php`: one handler, the request context every module works in, and the dispatch
//! on `action`.

use axum::body::Bytes;
use axum::extract::{Extension, RawQuery, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use triplespace_db::lease::Conn;

use crate::app::App;
use crate::auth::Caller;
use crate::forwarded::Origin;
use crate::http_cache::{self, Keep, TenantWide};
use crate::message::Form;
use crate::modules;
use crate::params::Params;
use crate::response::{ApiError, ApiResponse};
use crate::tenant::{self, Tenant};

/// Everything a module needs for one request.
pub struct Ctx {
    /// The state.
    pub app: App,
    /// A pooled connection; writes open their own unit of work through the store. The
    /// public API's pool, or the accounts service's for an action of
    /// [`ACCOUNTS_ACTIONS`] (0013 §4, A99).
    pub client: Conn,
    /// A connection of the accounts service's pool, opened when a public action first
    /// needs one ([`Ctx::accounts`]).
    pub accounts: tokio::sync::OnceCell<Conn>,
    /// The tenant the host named.
    pub tenant: Tenant,
    /// Where the request came from: the client address behind trusted proxies.
    pub origin: Origin,
    /// The parameters.
    pub params: Params,
    /// The caller.
    pub caller: Caller,
    /// `formatversion`.
    pub formatversion: u8,
    /// A cookie to set on the way out.
    pub set_cookie: Option<String>,
    /// Warnings gathered along the way.
    pub warnings: Vec<(String, ApiError)>,
    /// The path of the module that is running, `query+info`: what an error is about.
    pub module: String,
    /// How the module asks for its answer to be kept; the request may only lower it
    /// ([`Keep::permitted`]). An action's is set from `keep_of` before it runs.
    pub cache_class: Keep,
    /// What the response is about (0014 §5; 03 §10.5): a public answer carries their tags.
    pub subjects: Vec<http_cache::Subject>,
    /// The request's `Accept-Language`, for the preferences negotiated from it (0085 §2.2).
    pub accept_language: Option<String>,
    /// The batch the write joined (0104 §1), which the response reports; 0 for none.
    pub batch: std::sync::atomic::AtomicU64,
    /// Why the action wrote nothing, where it would normally have written and what it
    /// asked for was already so (18 §1.5): the response warns with it under the
    /// action's name ([`Ctx::unchanged`]).
    pub unchanged: std::sync::Mutex<Option<String>>,
    /// Whether the write was patched around a stale base (0006 §8): the response warns
    /// with `wikibase-conflict-patched` under the action's name.
    pub conflict_patched: std::sync::atomic::AtomicBool,
    /// The L0 epochs the request has read ([`Ctx::reader`]; 0014 A39).
    pub epochs: std::sync::Arc<crate::l0::Epochs>,
    /// The caller as this request's one viewer, built on first use ([`Ctx::viewer`]).
    pub viewer: tokio::sync::OnceCell<triplespace_projections::acl_read::Viewer>,
    /// Whether the request is a `GET`: only then does a module answer with a version
    /// `ETag` ([`crate::version_etag`]).
    pub get: bool,
    /// The request's `If-None-Match`, on a `GET`.
    pub if_none_match: Option<String>,
    /// The version `ETag` a module set for its answer (03 §9.3), in place of the hash of
    /// its body; on a `GET` only.
    pub version_etag: Option<String>,
}

impl Ctx {
    /// The connection as a plain client.
    #[must_use]
    pub fn db(&self) -> &tokio_postgres::Client {
        &self.client
    }

    /// The pooled connection, answering what L0 holds from it ([`crate::l0::Reader`]):
    /// for reads, never for a write's own unit of work.
    #[must_use]
    pub fn reader(&self) -> crate::l0::Reader<'_, Conn> {
        self.app.l0().reader_in(&self.client, &self.epochs)
    }

    /// The caller as the one viewer of this request (09 §9.2; 0118 §3): the principal, the
    /// tenant, the time and the tenant's L0 epoch, with the chain's index. Built once, on
    /// the first read that needs it, through [`Ctx::reader`], so that the index and every
    /// chain the request decides come from the same L0 entries; every list and lookup of
    /// the request then filters by the one answer.
    ///
    /// # Errors
    ///
    /// An internal error on a database failure.
    pub async fn viewer(&self) -> Result<&triplespace_projections::acl_read::Viewer, ApiError> {
        self.viewer
            .get_or_try_init(|| async {
                triplespace_projections::acl_read::Viewer::build(
                    &self.reader(),
                    &self.tenant.slug,
                    &self.caller.effective,
                    scatter_actors::Timestamp(crate::edit::now_micros()),
                )
                .await
                .map_err(ApiError::internal)
            })
            .await
    }

    /// A connection of the accounts service (0013 §4, A99), for what reads or writes
    /// `private` on an account's behalf: a session, a token, the watch set, preferences.
    /// Opened on first use and kept for the request; for an action of [`ACCOUNTS_ACTIONS`],
    /// which runs on that pool, the same connection ([`crate::lease`]).
    ///
    /// # Errors
    ///
    /// An internal error when the pool cannot give a connection.
    pub async fn accounts(&self) -> Result<&tokio_postgres::Client, ApiError> {
        let object = self
            .accounts
            .get_or_try_init(|| async {
                crate::lease::get(self.app.accounts_pool())
                    .await
                    .map_err(ApiError::internal)
            })
            .await?;
        Ok(object)
    }

    /// The tenant's table of names (0078 §3): the registry with its entity sources.
    ///
    /// # Errors
    ///
    /// An internal error when the store fails.
    pub async fn registry(&self) -> Result<&'static scatter_providers::Registry, ApiError> {
        self.app
            .registry_for(&self.client, &self.tenant.slug)
            .await
            .map_err(ApiError::internal)
    }

    /// Adds a warning under a module name.
    pub fn warn(&mut self, module: &str, what: ApiError) {
        self.warnings.push((module.to_string(), what));
    }

    /// Notes that the action changed nothing and wrote nothing, and why: what it asked
    /// for was already so. The response still succeeds, as an idempotent request should,
    /// and carries the reason as a warning under the action's name, so that a client
    /// that expected a new revision or log entry can tell there is none. A later, more
    /// exact reason replaces an earlier one.
    pub fn unchanged(&self, why: impl Into<String>) {
        *self
            .unchanged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(why.into());
    }
}

/// Adds the warning of an action that wrote nothing ([`Ctx::unchanged`]) to its answer,
/// under the action's name. An answer that is an error says why itself.
fn with_unchanged(ctx: &Ctx, response: &mut ApiResponse) {
    let why = ctx
        .unchanged
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    if let (Some(why), None) = (why, &response.error) {
        let action = ctx.params.get("action").unwrap_or("help").to_string();
        response.warn(&action, ApiError::warning("ts-apiwarn-unchanged", &[&why]));
    }
}

/// Warns of each parameter whose text was not read as it was sent ([`crate::params`]), as
/// MediaWiki does, under the action's name.
fn with_changed(ctx: &Ctx, response: &mut ApiResponse) {
    let action = ctx.params.get("action").unwrap_or("help");
    for name in ctx.params.changed() {
        response.warn(action, ApiError::warning("apiwarn-badutf8", &[&name]));
    }
}

/// What a write tells its answer beside its body: that it wrote nothing, that it was
/// patched around a stale base, and the batch it joined.
fn with_write_notes(ctx: &Ctx, response: &mut ApiResponse) {
    with_unchanged(ctx, response);
    with_conflict_patched(ctx, response);
    with_batch(ctx, response);
}

/// Adds `wikibase-conflict-patched` to the answer of a write patched around a stale base
/// (0006 §8), in the form Wikibase gives a status warning: a `messages` list under the
/// action's name.
fn with_conflict_patched(ctx: &Ctx, response: &mut ApiResponse) {
    if ctx
        .conflict_patched
        .load(std::sync::atomic::Ordering::Relaxed)
        && response.error.is_none()
    {
        let action = ctx.params.get("action").unwrap_or("help").to_string();
        response.message(&action, ApiError::warning("wikibase-conflict-patched", &[]));
    }
}

/// 421 for a host that is no tenant (0056 §10 #5).
fn misdirected(host: Option<&str>) -> Response {
    (
        StatusCode::MISDIRECTED_REQUEST,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        format!(
            "{} is not a tenant of this instance\n",
            host.unwrap_or("(no host)")
        ),
    )
        .into_response()
}

/// Reads a `multipart/form-data` body into the parameters.
async fn multipart_into(
    params: &mut Params,
    content_type: &str,
    body: Bytes,
) -> Result<(), ApiError> {
    use axum::extract::{FromRequest as _, Multipart};
    let request = axum::http::Request::builder()
        .header(header::CONTENT_TYPE, content_type)
        .body(axum::body::Body::from(body))
        .map_err(|e| ApiError::says("badupload", "ts-apierror-badupload", &[&e]))?;
    let mut multipart = Multipart::from_request(request, &())
        .await
        .map_err(|e| ApiError::says("badupload", "ts-apierror-badupload", &[&e.body_text()]))?;
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| ApiError::says("badupload", "ts-apierror-badupload", &[&e.body_text()]))?
    {
        let Some(name) = field.name().map(str::to_string) else {
            continue;
        };
        if field.file_name().is_some() {
            let bytes = field.bytes().await.map_err(|e| {
                ApiError::says("badupload", "ts-apierror-badupload", &[&e.body_text()])
            })?;
            params.add_part(&name, None, Some(bytes.to_vec()));
        } else {
            let text = field.text().await.map_err(|e| {
                ApiError::says("badupload", "ts-apierror-badupload", &[&e.body_text()])
            })?;
            params.add_part(&name, Some(text), None);
        }
    }
    Ok(())
}

/// The batch a write joined (0104 §6), reported beside the module's own answer.
/// A module's version `ETag`, which stands for its answer on a `GET` that did not fail
/// (03 §9.3); every other answer is tagged by its body.
fn version_of<'a>(ctx: &'a Ctx, response: &ApiResponse) -> Option<&'a str> {
    ctx.version_etag
        .as_deref()
        .filter(|_| ctx.get && response.error.is_none())
}

fn with_batch(ctx: &Ctx, response: &mut ApiResponse) {
    let batch = ctx.batch.load(std::sync::atomic::Ordering::Relaxed);
    if batch != 0 && response.error.is_none() {
        response
            .body
            .insert("batch".into(), serde_json::json!(batch));
    }
}

/// What a request asks, with the form its errors are said in; or the refusal of a request
/// that cannot be read, in the form it asks for as far as it could be.
async fn asked(
    query: Option<&str>,
    body: Bytes,
    method: &Method,
    headers: &HeaderMap,
) -> Result<(Params, Form), (ApiError, Form)> {
    let posted = method == Method::POST;
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let form = posted && content_type.starts_with("application/x-www-form-urlencoded");
    let text = form.then(|| String::from_utf8_lossy(&body).into_owned());
    let mut params = Params::parse(query, text.as_deref(), posted);
    if posted && content_type.starts_with("multipart/form-data") {
        // A multipart body (`action=import`'s `xml` upload): its text fields are body
        // parameters, its files kept by field name.
        if let Err(e) = multipart_into(&mut params, content_type, body).await {
            return Err((e, Form::of(&params).0));
        }
    }
    match Form::of(&params) {
        (form, None) => Ok((params, form)),
        (form, Some(e)) => Err((e, form)),
    }
}

/// The `api.php` handler.
pub async fn handle(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    method: Method,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
    body: Bytes,
) -> Response {
    let client = match crate::lease::get(app.pool()).await {
        Ok(c) => c,
        Err(e) => return ApiResponse::refused(ApiError::internal(e), &Form::default()),
    };
    let tenant = match tenant::resolve(&app, &**client, &origin, &headers).await {
        Ok(Some(t)) => t,
        Ok(None) => return misdirected(tenant::request_host(&origin, &headers).as_deref()),
        Err(e) => return ApiResponse::refused(ApiError::internal(e), &Form::default()),
    };
    let (params, form) = match asked(query.as_deref(), body, &method, &headers).await {
        Ok(read) => read,
        Err((e, form)) => return ApiResponse::refused(e, &form),
    };
    // 18 §1.7: anonymous, wherever the request says it.
    let mut headers = headers;
    let suppressed = params.from_anyone();
    if suppressed {
        crate::cors::drop_credentials(&mut headers);
    }
    let caller = match Caller::resolve(&**client, &tenant.slug, &headers).await {
        Ok(c) => c,
        Err(e) => return ApiResponse::refused(e, &form),
    };
    let client = match connection_for(&app, &params, client).await {
        Ok(c) => c,
        Err(e) => return ApiResponse::refused(e, &form),
    };
    let mut ctx = Ctx {
        accounts: tokio::sync::OnceCell::new(),
        app,
        client,
        tenant,
        origin,
        params,
        caller,
        formatversion: if form.v2 { 2 } else { 1 },
        set_cookie: None,
        warnings: Vec::new(),
        module: form.module.clone(),
        cache_class: Keep::Private,
        subjects: Vec::new(),
        accept_language: accept_language(&headers),
        batch: std::sync::atomic::AtomicU64::new(0),
        unchanged: std::sync::Mutex::new(None),
        conflict_patched: std::sync::atomic::AtomicBool::new(false),
        epochs: std::sync::Arc::default(),
        viewer: tokio::sync::OnceCell::new(),
        get: method == Method::GET,
        if_none_match: (method == Method::GET)
            .then(|| http_cache::if_none_match(&headers))
            .flatten(),
        version_etag: None,
    };
    let mut response = match dispatch(&mut ctx).await {
        Ok(r) => r,
        Err(e) => ApiResponse::err(e),
    };
    response.warnings.append(&mut ctx.warnings);
    with_changed(&ctx, &mut response);
    with_write_notes(&ctx, &mut response);
    if response.set_cookie.is_none() {
        response.set_cookie = ctx.set_cookie.take();
    }
    if suppressed {
        response.set_cookie = None;
    }
    let form = said_in(&mut ctx, form, &response).await;
    let credentialed = ctx.caller.has_session() || crate::auth::bearer(&headers).is_some();
    let class = ctx.cache_class.permitted(
        &method,
        credentialed,
        response.set_cookie.is_some(),
        response.error.is_some(),
    );
    let (content_type, body) = match response.raw.take() {
        Some((ct, body)) if response.error.is_none() => (ct, body),
        _ => {
            let value = response.to_value(&form);
            // A public answer is about the pages it lists (03 §9.6, §12.4; 0014 A36).
            if class.is_public() {
                ctx.subjects.extend(http_cache::listed_pages(&value));
            }
            ("application/json; charset=utf-8", value.to_string())
        }
    };
    let mut r = http_cache::respond_tagged(
        &headers,
        StatusCode::OK,
        content_type,
        body,
        class,
        &ctx.subjects,
        version_of(&ctx, &response),
    );
    response.headers(&mut r);
    r
}

/// The form an answer's errors and warnings are said in, once the module has run: with the
/// path of the module, and with the wiki's own texts where `errorsuselocal` asks for them
/// (0012 §4, A108). Only these can differ by language, since the build's messages are in
/// English alone, so the language is not looked for otherwise.
///
/// An outsider of a private wiki is given the build's texts, as `meta=allmessages` gives it
/// them (09 §4.7), and so is every caller when the wiki's cannot be read: the answer is worth
/// more than its wording.
async fn said_in(ctx: &mut Ctx, mut form: Form, response: &ApiResponse) -> Form {
    form.module.clone_from(&ctx.module);
    if form.lists() && ctx.params.flag("errorsuselocal") && response.says_something() {
        form.texts = local_texts(ctx).await.unwrap_or_default();
        // A page's text is in the answer, which hiding the page takes back and no purge
        // reaches (0126 A68); and the language can be the caller's own.
        ctx.cache_class = Keep::Private;
        ctx.version_etag = None;
    }
    form
}

/// The wiki's own texts in the language `errorlang` names: by default `uselang`'s, and
/// without that the caller's; `content` is the wiki's.
async fn local_texts(ctx: &Ctx) -> Result<Option<crate::interface::Texts>, ApiError> {
    if crate::pages::private_to(ctx).await? {
        return Ok(None);
    }
    let slug = &ctx.tenant.slug;
    let (settings, _) = triplespace_accounts::settings::load(ctx.db(), Some(slug)).await?;
    let content = settings
        .value("site.language")
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_else(|| "en".into());
    let uselang = ctx.params.get("uselang").filter(|l| *l != "user");
    let asked = match ctx.params.get("errorlang") {
        None | Some("uselang") => uselang,
        Some(l) => Some(l),
    };
    let lang = match asked {
        Some("content") => content.clone(),
        Some(l) => l.to_owned(),
        None => crate::prefs::resolve(
            ctx.accounts().await?,
            slug,
            ctx.caller.identity.actor_key.as_deref(),
            None,
            ctx.accept_language.as_deref(),
        )
        .await?
        .values
        .get("language")
        .and_then(|r| r.value.as_ref()?.as_str().map(str::to_owned))
        .unwrap_or_else(|| content.clone()),
    };
    crate::interface::Texts::load(ctx.db(), slug, &lang, &content)
        .await
        .map(Some)
}

/// The request's `Accept-Language`, for the preferences negotiated from it (0085 §2.2).
fn accept_language(headers: &HeaderMap) -> Option<String> {
    headers
        .get(axum::http::header::ACCEPT_LANGUAGE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
}

/// The connection an action runs on: the accounts service's pool for an action of
/// [`ACCOUNTS_ACTIONS`], which reads and writes `private`, and the private partitions, in the
/// same transaction as its records (0013 §4, A99); the public API's `client` otherwise.
async fn connection_for(app: &App, params: &Params, client: Conn) -> Result<Conn, ApiError> {
    if ACCOUNTS_ACTIONS.contains(&params.get("action").unwrap_or_default()) {
        drop(client);
        crate::lease::get(app.accounts_pool())
            .await
            .map_err(ApiError::internal)
    } else {
        Ok(client)
    }
}

/// The actions of the accounts service (0013 §4, A99), which run on its pool: sign-in and
/// sign-out, accounts and their links, preferences, renames (name tombstones), the watch
/// set and the inbox.
pub const ACCOUNTS_ACTIONS: &[&str] = &[
    "login",
    "clientlogin",
    "createaccount",
    "linkaccount",
    "unlinkaccount",
    "logout",
    "options",
    "renameuser",
    "watch",
    "setnotificationtimestamp",
    "echomarkread",
    "echomarkseen",
];

async fn dispatch(ctx: &mut Ctx) -> Result<ApiResponse, ApiError> {
    match ctx.params.get("format").unwrap_or("jsonfm") {
        "json" | "jsonfm" => {}
        other => {
            return Err(ApiError::says(
                "unknown_format",
                "apierror-unknownformat",
                &[&other],
            ));
        }
    }
    // 18 §1.8: before the module is chosen, so that no module's own refusal hides this one.
    ctx.caller.check_asserted(&ctx.params)?;
    let action = ctx.params.get("action").unwrap_or("help").to_string();
    modules::query::report_action(&action);
    ctx.cache_class = keep_of(&action);
    let answer = run_action(ctx, &action).await;
    // An answer to `assert=anon` is no answer to the same URL from someone logged in.
    if ctx.params.flag("assert") || ctx.params.flag("assertuser") {
        ctx.cache_class = Keep::Private;
    }
    answer
}

/// A module's run, boxed (see `action_modules`).
pub(crate) type ActionFuture<'a> =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<ApiResponse, ApiError>> + Send + 'a>>;

/// Declares every `action=` module once: its name, whether it must be POSTed, and what runs
/// it. [`ACTION_MODULES`], which `action=paraminfo` and the help text read, and the dispatch
/// in [`run_action`] are both generated from the one table, so a module cannot be dispatched
/// without being advertised, or advertised without being dispatched.
///
/// Each module's future is built and boxed in a function of its own. A debug build gives
/// every future a function awaits a place in that function's frame, so awaited inline the
/// modules together cost [`run_action`] some 400 kB of stack for whichever one ran, and
/// the site calling the API in-process on a test thread's 2 MiB overflowed
/// (`docs/testing/gotchas.md`). Built in `module`, a future's place is in a frame that is
/// gone before the future is polled.
macro_rules! action_modules {
    ($ctx:ident, $action:ident; $( $($name:literal)|+ , $post:literal => $run:expr ;)+) => {
        /// The `action=` modules, as `action=paraminfo` lists them: `(name, must be POSTed)`.
        pub(crate) const ACTION_MODULES: &[(&str, bool)] = &[$($(($name, $post),)+)+];

        async fn run_action($ctx: &mut Ctx, $action: &str) -> Result<ApiResponse, ApiError> {
            match $action {
                $($($name)|+ => {
                    #[allow(unused_variables)]
                    fn module<'a>($ctx: &'a mut Ctx, $action: &'a str) -> ActionFuture<'a> {
                        Box::pin(async move { $run })
                    }
                    $action.clone_into(&mut $ctx.module);
                    module($ctx, $action).await
                })+
                other => Err(ApiError::bad_value("action", other)),
            }
        }
    };
}

/// How an action's answer may be kept where the request allows it (03 §10.4): each action
/// a `GET` may run says why its answer is the tenant's alone where it names no subject,
/// and an action that must be POSTed is private, as a `POST`'s answer always is. A
/// module lowers it for what it finds (`meta=userinfo`, a watchlist).
#[must_use]
pub(crate) fn keep_of(action: &str) -> Keep {
    match action {
        // A list of pages or entities, or of none of those asked for.
        "query" | "wbgetclaims" | "wbgetentities" | "wbsearchentities" => {
            Keep::Tenant(TenantWide::List)
        }
        // The modules this API serves.
        "paraminfo" | "help" => Keep::Tenant(TenantWide::Registry),
        // About the pages they read; private where they read none, as for given text.
        // The value modules are about the entities they name, there or not, and private too
        // where they name none.
        "parse" | "compare" | "wbformatvalue" | "wbparsevalue" => Keep::About,
        _ => Keep::Private,
    }
}

action_modules! { ctx, action;
    "query", false => modules::query::run(ctx).await;
    "paraminfo", false => modules::query::paraminfo(ctx);
    "help", false => Ok(ApiResponse::ok(serde_json::json!({"help": {
        "mime": "text/plain",
        "help": modules::query::help_text(),
    }})));
    "login", true => modules::login::login(ctx).await;
    "clientlogin", true => modules::login::clientlogin(ctx).await;
    "createaccount", true => modules::account::createaccount(ctx).await;
    "linkaccount", true => modules::issuers::linkaccount(ctx).await;
    "unlinkaccount", true => modules::issuers::unlinkaccount(ctx).await;
    "logout", true => modules::login::logout(ctx).await;
    "options", true => modules::options::run(ctx).await;
    "parse", false => modules::parse::run(ctx).await;
    "purge", true => modules::purge::run(ctx).await;
    "compare", false => modules::compare::run(ctx).await;
    "edit", true => modules::editpage::run(ctx).await;
    "move", true => modules::movepage::run(ctx).await;
    "import", true => modules::import::run(ctx).await;
    "upload", true => modules::upload::run(ctx).await;
    "filerevert", true => modules::upload::revert(ctx).await;
    "delete", true => modules::moderation::delete(ctx).await;
    "undelete", true => modules::moderation::undelete(ctx).await;
    "protect", true => modules::moderation::protect(ctx).await;
    "revisiondelete", true => modules::moderation::revisiondelete(ctx).await;
    "rollback", true => modules::rollback::run(ctx).await;
    "userrights", true => modules::userrights::run(ctx).await;
    "renameuser", true => modules::renameuser::run(ctx).await;
    "block", true => modules::block::block(ctx).await;
    "unblock", true => modules::block::unblock(ctx).await;
    "globalblock", true => modules::block::globalblock(ctx).await;
    "echomarkread", true => modules::notifications::markread(ctx).await;
    "echomarkseen", true => modules::notifications::markseen(ctx).await;
    "watch", true => modules::watch::run(ctx).await;
    "setnotificationtimestamp", true => modules::watch::setnotificationtimestamp(ctx).await;
    "wbgetclaims", false => modules::claims::wbgetclaims(ctx).await;
    "wbgetentities", false => modules::entities::wbgetentities(ctx).await;
    "wbformatvalue", false => modules::values::wbformatvalue(ctx).await;
    "wbparsevalue", false => modules::values::wbparsevalue(ctx).await;
    "wbsearchentities", false => modules::search::wbsearchentities(ctx).await;
    "wbeditentity" | "wbcreateclaim" | "wbsetclaim" | "wbremoveclaims" | "wbsetlabel"
        | "wbsetdescription" | "wbsetaliases" | "wbsetclaimvalue" | "wbsetqualifier" | "wbremovequalifiers"
        | "wbsetreference" | "wbremovereferences" | "wbsetsitelink" | "wblinktitles"
        | "wbmergeitems" | "wbcreateredirect", true => modules::write::run(ctx, action).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    // 0127 §1 (A12); 03 §10.4: every action a `GET` may run says how its answer is kept,
    // and with what reason where it names no subject; an action that must be POSTed, and
    // one this API does not serve, is private.
    #[test]
    fn every_action_a_get_may_run_says_how_it_is_kept() {
        for (name, post) in ACTION_MODULES {
            assert_eq!(keep_of(name) == Keep::Private, *post, "{name}");
        }
        assert_eq!(keep_of("query"), Keep::Tenant(TenantWide::List));
        assert_eq!(keep_of("help"), Keep::Tenant(TenantWide::Registry));
        assert_eq!(keep_of("compare"), Keep::About);
        assert_eq!(keep_of("nosuchaction"), Keep::Private);
    }
}
