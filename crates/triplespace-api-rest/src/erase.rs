//! The erase routes (01 §5.1; 0006 §7, A38, A39), with `ts-erase`:
//! `POST /record/{partition}/{offset}/erase` erases parts of one revision of the tenant's
//! `local` or `pages` partition; `POST /entity/{id}/erase` and `POST /page/{id}/erase`
//! erase every revision of an entity or a page, with no `parts` all of each, so that it
//! is gone, or with `parts` naming only `comment` and `attestation` those alone. An entity
//! or page the caller may not read is absent, as on every other route. A thread keeps its
//! shell with no `parts`, and is gone where `parts` names `content`, `text`, `comment` and
//! `attestation` (0006 A64).
//!
//! The same route reaches the records of the tenant's `actors`, `log` and `config`
//! partitions, which are not revisions (03 §9.10; 0126 A29, A31): an account's record is
//! refused (`ts-erase-actor`), a surrogate's may lose its `content`, the name or address of
//! an upstream author who is no account here (0126 A61), a setting's record may lose its
//! `content`, and every other record its `comment` alone (`ts-erase-act`), but a job's
//! event that carries rejected lines, which may lose its `content` too (0126 A32).
//!
//! `POST /entity/{id}/mirror/erase` is the takedown of a mirrored entity (01 §5.4; 0006
//! A66): every record under its key in the provider's mirror partition, which is the
//! instance's and which every tenant reads, so it is asked at the primary tenant by a
//! holder of `ts-erase` there. An item of an entity source of a tenant's is in a partition
//! of the tenant's own, so it is asked at that tenant, by a holder of `ts-erase` there
//! (0126 A64). The key is then held: nothing writes it until
//! `POST /entity/{id}/mirror/release` lifts the hold.
//!
//! The body is a JSON object: `reason`, a reason class (`legal`, `privacy`, `upstream`,
//! `operational`, or one the `site` setting `erasure.reasons` adds; 0006 A53); `authority`, the reference to what the erasure answers (a ticket, a
//! notice); `parts`: for an entity's change set any of `content`, `comment` and
//! `attestation`, all three where absent, and for a page revision any of `text`, `comment`
//! and `attestation`, likewise; `comment`, the public reason, which the `erase` record's
//! comment part holds; and with a session, `token`, its CSRF token. The answer names the
//! `erase` record and the parts erased. The reason class and the authority are that
//! record's `basis`, which `GET /record` gives to a holder of `ts-viewerasures` alone (09
//! §6.6); nothing erases it, and `parts` that name it are refused (`ts-erase-part`). A page
//! record's `content`, which sets its title
//! and model, is refused (`ts-erase-structural`), and so is the text of a page's latest
//! revision (`ts-erase-current`): the page is drawn from it, and is edited first. A file
//! version, an `upload` record, may lose its `content`, which names its bytes (12 §5.2):
//! for a `legal` or `privacy` reason.

use axum::body::Bytes;
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use scatter_projection::Backend;
use scatter_wikibase_ids::IdForm;
use scatter_wikibase_ids::TriplespaceId as _;
use scatter_wikibase_model::id::EntityId;
use serde_json::{Map, Value, json};
use triplespace_api_action::App;
use triplespace_api_action::auth::Caller;
use triplespace_api_action::entity_json::{canonical_in, is_source_id};
use triplespace_api_action::forwarded::Origin;
use triplespace_api_action::http_cache::{self, Class};
use triplespace_api_action::modules::entities::check_written;
use triplespace_api_action::tenant;
use triplespace_api_ingest::erasure::{
    Asked, EraseError, Erased, Subject, erase, erase_mirror, erase_subject, release_mirror,
};
use triplespace_projections::common::indexable;
use triplespace_projections::erasure::{Erase, Targets};

use crate::entity_route::{self, Merged, error, internal};
use crate::settings::check_token;

/// The permission an erasure needs (09 §2.2).
pub const RIGHT: &str = "ts-erase";

fn refused(e: &EraseError) -> Response {
    let (status, code) = match e {
        EraseError::Partition => (StatusCode::BAD_REQUEST, "ts-erase-partition"),
        EraseError::NoRecord(_) => (StatusCode::NOT_FOUND, "ts-no-record"),
        EraseError::NotRevision(_) => (StatusCode::BAD_REQUEST, "ts-erase-not-revision"),
        EraseError::CurrentRevision(_) => (StatusCode::CONFLICT, "ts-erase-current"),
        EraseError::Structural(_) | EraseError::Minted(_) => {
            (StatusCode::BAD_REQUEST, "ts-erase-structural")
        }
        EraseError::Actor(_) => (StatusCode::BAD_REQUEST, "ts-erase-actor"),
        EraseError::Act(_)
        | EraseError::Surrogate(_)
        | EraseError::InstanceAct(_)
        | EraseError::Authority(_) => (StatusCode::BAD_REQUEST, "ts-erase-act"),
        EraseError::Part(_) | EraseError::Empty => (StatusCode::BAD_REQUEST, "ts-erase-part"),
        EraseError::Reason(_) => (StatusCode::BAD_REQUEST, "ts-erase-reason"),
        EraseError::NoSubject => (StatusCode::NOT_FOUND, "ts-erase-no-revisions"),
        EraseError::Keyed => (StatusCode::BAD_REQUEST, "ts-erase-keyed"),
        EraseError::NotMirrored(_) => (StatusCode::NOT_FOUND, "ts-erase-not-mirrored"),
        EraseError::NotHeld(_) => (StatusCode::CONFLICT, "ts-not-held"),
        EraseError::SubjectParts | EraseError::ThreadContent | EraseError::MirrorParts => {
            (StatusCode::BAD_REQUEST, "ts-erase-subject-parts")
        }
        // No route builds a key target: one is a bug, not a request to refuse.
        EraseError::Store(_) | EraseError::KeyTarget => return internal(e),
    };
    error(status, code, e.to_string())
}

/// The parts a body names: `None` where it names none.
fn parts_of(body: &Map<String, Value>) -> Result<Option<Vec<String>>, Response> {
    Ok(match body.get("parts") {
        None | Some(Value::Null) => None,
        Some(Value::Array(a)) => Some(
            a.iter()
                .map(|p| {
                    p.as_str().map(str::to_owned).ok_or_else(|| {
                        error(
                            StatusCode::BAD_REQUEST,
                            "ts-erase-part",
                            "`parts` is a list of part names",
                        )
                    })
                })
                .collect::<Result<Vec<_>, _>>()?,
        ),
        Some(_) => {
            return Err(error(
                StatusCode::BAD_REQUEST,
                "ts-erase-part",
                "`parts` is a list of part names",
            ));
        }
    })
}

/// The `erase` record a body asks for, of the record at `offset`.
fn erase_of(offset: u64, body: &Map<String, Value>) -> Result<Erase, Response> {
    let text = |name: &str| body.get(name).and_then(Value::as_str).map(str::to_owned);
    let missing = |name: &str| {
        error(
            StatusCode::BAD_REQUEST,
            "missingparam",
            format!("an erasure needs `{name}`"),
        )
    };
    let parts = parts_of(body)?;
    Ok(Erase {
        targets: Targets::Offsets(vec![offset]),
        parts,
        reason: text("reason").ok_or_else(|| missing("reason"))?,
        authority: text("authority").ok_or_else(|| missing("authority"))?,
        stood: Vec::new(),
    })
}

/// A caller allowed to erase, with the body it sent.
struct Allowed {
    actor: String,
    object: Map<String, Value>,
}

/// Whether `caller` may erase: logged in, holding `ts-erase`, with a JSON object for a
/// body and, with a session, its CSRF token in it.
fn allowed(
    app: &App,
    caller: &Caller,
    headers: &HeaderMap,
    body: &Bytes,
) -> Result<Allowed, Response> {
    let Some(actor) = caller.identity.actor_key.clone() else {
        return Err(error(
            StatusCode::UNAUTHORIZED,
            "notloggedin",
            "erasing needs an account; log in",
        ));
    };
    if !caller.effective.holds(RIGHT) {
        return Err(error(
            StatusCode::FORBIDDEN,
            "permissiondenied",
            "erasing needs `ts-erase`",
        ));
    }
    let object: Map<String, Value> = match serde_json::from_slice(body) {
        Ok(Value::Object(o)) => o,
        Ok(_) | Err(_) => {
            return Err(error(
                StatusCode::BAD_REQUEST,
                "badbody",
                "the body is a JSON object",
            ));
        }
    };
    check_token(app, caller, headers, &object)?;
    Ok(Allowed { actor, object })
}

/// Opens the erasure's unit of work.
async fn begin(app: &App) -> Result<triplespace_projections::PgCx, Response> {
    app.store().begin().await.map_err(|e| internal(&e))
}

/// Commits an erasure, or rolls it back with its refusal, and addresses what it took out:
/// addressing is a step after the commit (03 §6.1), so the inbox rows go now, not at the
/// next write. From the commit on the erasure is done, and is answered so.
async fn finish(
    app: &App,
    cx: triplespace_projections::PgCx,
    result: Result<Erased, EraseError>,
) -> Result<Erased, Response> {
    let store = app.store();
    let erased = match result {
        Ok(e) => e,
        Err(e) => {
            let _ = store.rollback(cx).await;
            return Err(refused(&e));
        }
    };
    store.commit(cx).await.map_err(|e| internal(&e))?;
    app.catch_up_committed().await;
    Ok(erased)
}

fn answer(headers: &HeaderMap, body: &Value) -> Response {
    http_cache::respond(
        headers,
        StatusCode::OK,
        "application/json; charset=utf-8",
        body.to_string(),
        Class::Private,
        &[],
    )
}

/// What an erasure by subject asks for, from its body.
fn asked<'a>(object: &'a Map<String, Value>, actor: &'a str) -> Result<Asked<'a>, Response> {
    let text = |name: &str| {
        object
            .get(name)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| {
                error(
                    StatusCode::BAD_REQUEST,
                    "missingparam",
                    format!("an erasure needs `{name}`"),
                )
            })
    };
    Ok(Asked {
        parts: parts_of(object)?,
        reason: text("reason")?,
        authority: text("authority")?,
        comment: object.get("comment").and_then(Value::as_str),
        actor,
        now: triplespace_api_action::edit::now_micros(),
    })
}

/// `POST /record/{partition}/{offset}/erase`.
pub async fn post(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    headers: HeaderMap,
    Path((partition, offset)): Path<(u64, u64)>,
    body: Bytes,
) -> Response {
    let client = match triplespace_api_action::lease::get(app.pool()).await {
        Ok(c) => c,
        Err(e) => return internal(&e),
    };
    let tenant = match tenant::resolve(&app, &**client, &origin, &headers).await {
        Ok(Some(t)) => t,
        Ok(None) => {
            return error(
                StatusCode::MISDIRECTED_REQUEST,
                "misdirected",
                "not a tenant of this instance",
            );
        }
        Err(e) => return internal(&e),
    };
    let caller = match Caller::resolve(&**client, &tenant.slug, &headers).await {
        Ok(c) => c,
        Err(e) => return internal(&e.info),
    };
    drop(client);
    let Allowed { actor, object } = match allowed(&app, &caller, &headers, &body) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let request = match erase_of(offset, &object) {
        Ok(e) => e,
        Err(r) => return r,
    };
    let comment = object.get("comment").and_then(Value::as_str);
    let mut cx = match begin(&app).await {
        Ok(cx) => cx,
        Err(r) => return r,
    };
    let result = erase(
        app.store(),
        app.pipeline(),
        &mut cx,
        &tenant.slug,
        partition,
        &request,
        comment,
        &actor,
        triplespace_api_action::edit::now_micros(),
    )
    .await;
    let erased = match finish(&app, cx, result).await {
        Ok(e) => e,
        Err(r) => return r,
    };
    let mut body = json!({
        "erase": {"partition": partition.to_string(), "offset": erased.offset},
        "erased": {
            "partition": partition.to_string(),
            "offset": offset,
            "parts": erased.parts,
        },
    });
    // The creation record of a first upload's page, which lost its comment with the
    // version's, and its text where that was the comment (0126 A29, A35, A36); the events
    // of the log that quoted an erased setting, each named with its partition, which is not
    // the target's (0126 A59); and a job's start, which lost its content with its comment
    // where that gave the reason (0126 A60).
    if !erased.also.is_empty() {
        body["erased"]["also"] = erased
            .also
            .iter()
            .map(|a| {
                let mut v = json!({"offset": a.offset, "parts": a.parts});
                if a.partition != partition {
                    v["partition"] = json!(a.partition.to_string());
                }
                if !a.kept.is_empty() {
                    v["kept"] = json!(a.kept);
                }
                v
            })
            .collect();
    }
    answer(&headers, &body)
}

/// `POST /entity/{id}/erase`: every change set of a local entity, or of the tenant's own
/// revisions of a foreign one (0006 A39).
pub async fn entity(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    headers: HeaderMap,
    Path(id_text): Path<String>,
    body: Bytes,
) -> Response {
    let client = match triplespace_api_action::lease::get(app.pool()).await {
        Ok(c) => c,
        Err(e) => return internal(&e),
    };
    let r = match entity_route::resolve(&app, &client, &origin, &headers, &id_text, Merged::Itself)
        .await
    {
        Ok(r) => r,
        Err(r) => return r,
    };
    let caller = match Caller::resolve(&**client, &r.tenant.slug, &headers).await {
        Ok(c) => c,
        Err(e) => return internal(&e.info),
    };
    let registry = match app.registry_for(&**client, &r.tenant.slug).await {
        Ok(registry) => registry,
        Err(e) => return internal(&e),
    };
    drop(client);
    let Allowed { actor, object } = match allowed(&app, &caller, &headers, &body) {
        Ok(a) => a,
        Err(r) => return r,
    };
    if let Err(e) = check_written(&r.id, registry) {
        return crate::acl::refused(&e);
    }
    let asked = match asked(&object, &actor) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let subject = Subject::Entity(r.id.clone());
    let mut cx = match begin(&app).await {
        Ok(cx) => cx,
        Err(r) => return r,
    };
    let result = erase_subject(
        app.store(),
        app.pipeline(),
        &mut cx,
        &r.tenant.slug,
        &subject,
        &asked,
    )
    .await;
    let erased = match finish(&app, cx, result).await {
        Ok(e) => e,
        Err(r) => return r,
    };
    answer(
        &headers,
        &json!({
            "erase": {"offset": erased.offset},
            "erased": {"entity": r.id.as_str(), "parts": erased.parts},
        }),
    )
}

/// `POST /page/{id}/erase`: every revision of a page, by page ID (0006 A39).
pub async fn page(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    headers: HeaderMap,
    Path(page_id): Path<u64>,
    body: Bytes,
) -> Response {
    let client = match triplespace_api_action::lease::get(app.pool()).await {
        Ok(c) => c,
        Err(e) => return internal(&e),
    };
    let tenant = match tenant::resolve(&app, &**client, &origin, &headers).await {
        Ok(Some(t)) => t,
        Ok(None) => {
            return error(
                StatusCode::MISDIRECTED_REQUEST,
                "misdirected",
                "not a tenant of this instance",
            );
        }
        Err(e) => return internal(&e),
    };
    let caller = match Caller::resolve(&**client, &tenant.slug, &headers).await {
        Ok(c) => c,
        Err(e) => return internal(&e.info),
    };
    // A page the caller may not read is absent (09 §5.3), as it is to every route.
    match triplespace_projections::acl_read::page_readable(
        &**client,
        &tenant.slug,
        &caller.effective,
        page_id,
    )
    .await
    {
        Ok(true) => {}
        Ok(false) => {
            return error(
                StatusCode::NOT_FOUND,
                "ts-no-page",
                format!("there is no page with ID {page_id}"),
            );
        }
        Err(e) => return internal(&e),
    }
    drop(client);
    let Allowed { actor, object } = match allowed(&app, &caller, &headers, &body) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let asked = match asked(&object, &actor) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let subject = Subject::Page(page_id);
    let mut cx = match begin(&app).await {
        Ok(cx) => cx,
        Err(r) => return r,
    };
    let result = erase_subject(
        app.store(),
        app.pipeline(),
        &mut cx,
        &tenant.slug,
        &subject,
        &asked,
    )
    .await;
    let erased = match finish(&app, cx, result).await {
        Ok(e) => e,
        Err(r) => return r,
    };
    answer(
        &headers,
        &json!({
            "erase": {"offset": erased.offset},
            "erased": {"page": page_id, "parts": erased.parts},
        }),
    )
}

/// A caller allowed to take down a mirrored entity or release it ([`operator`]).
struct Operator {
    /// The tenant the request is to.
    tenant: String,
    /// That tenant's table of names (0078 §3).
    registry: &'static scatter_providers::Registry,
    /// The entity, as the table writes its ID.
    id: EntityId,
    allowed: Allowed,
}

/// A caller allowed to take down the mirrored entity `id_text` names, or to release it
/// (01 §5.4; 0006 A66; 0126 A64). The caller holds `ts-erase` at the tenant the request
/// is to. For an entity of a registered provider that is the primary tenant, whose actors
/// attest every instance act; an item of an entity source is the tenant's that declares
/// it. A source's ID at a tenant without that source names no mirror anywhere, and is
/// answered so.
async fn operator(
    app: &App,
    origin: &Origin,
    headers: &HeaderMap,
    id_text: &str,
    body: &Bytes,
) -> Result<Operator, Response> {
    let client = triplespace_api_action::lease::get(app.pool())
        .await
        .map_err(|e| internal(&e))?;
    let tenant = match tenant::resolve(app, &**client, origin, headers).await {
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
    let caller = Caller::resolve(&**client, &tenant.slug, headers)
        .await
        .map_err(|e| internal(&e.info))?;
    let primary = triplespace_projections::tenants::primary(&**client)
        .await
        .map_err(|e| internal(&e))?;
    let registry = app
        .registry_for(&**client, &tenant.slug)
        .await
        .map_err(|e| internal(&e))?;
    drop(client);
    let allowed = allowed(app, &caller, headers, body)?;
    let id = canonical_in(entity_id(id_text)?, registry);
    // Only a keyed entity's ID and a source's have a colon, and a keyed entity's records
    // are the instance's (0009 §7).
    let own = id.form() == IdForm::Keyed && !triplespace_projections::common::is_keyed(&id);
    if !own && primary.as_deref() != Some(tenant.slug.as_str()) {
        return Err(error(
            StatusCode::FORBIDDEN,
            "permissiondenied",
            "a provider's mirror is the instance's: its data is taken down and released at the primary tenant, with `ts-erase` there",
        ));
    }
    if own && !is_source_id(&id, registry) {
        return Err(refused(&EraseError::NotMirrored(id.as_str().to_string())));
    }
    Ok(Operator {
        tenant: tenant.slug,
        registry,
        id,
        allowed,
    })
}

/// The ID a route names. One that no index can hold is no mirrored entity's, and could not be
/// held (03 §4.3).
fn entity_id(text: &str) -> Result<EntityId, Response> {
    EntityId::parse(text)
        .ok()
        .filter(|id| indexable(&[id.as_str()]))
        .ok_or_else(|| {
            error(
                StatusCode::BAD_REQUEST,
                "invalid-entity-id",
                format!("`{text}` is not an entity ID"),
            )
        })
}

/// `POST /entity/{id}/mirror/erase`: the takedown of a mirrored entity (01 §5.4; 0006
/// A66; 0126 A64). Every record under its key in the partition that mirrors it, its
/// provider's or that of the tenant's own entity source, loses every part, and the key is
/// held. `reason`, `authority` and `comment` as for any
/// erasure; `parts` is refused, since a takedown takes all. An entity the mirror has no
/// record of is held all the same, and the answer's `erase` is `null`.
pub async fn mirror(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    headers: HeaderMap,
    Path(id_text): Path<String>,
    body: Bytes,
) -> Response {
    let Operator {
        tenant,
        registry,
        id,
        allowed: Allowed { actor, object },
    } = match operator(&app, &origin, &headers, &id_text, &body).await {
        Ok(x) => x,
        Err(r) => return r,
    };
    let asked = match asked(&object, &actor) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let mut cx = match begin(&app).await {
        Ok(cx) => cx,
        Err(r) => return r,
    };
    let result = erase_mirror(
        app.store(),
        app.pipeline(),
        &mut cx,
        registry,
        &tenant,
        &id,
        &asked,
    )
    .await;
    let store = app.store();
    let taken = match result {
        Ok(t) => t,
        Err(e) => {
            let _ = store.rollback(cx).await;
            return refused(&e);
        }
    };
    if let Err(e) = store.commit(cx).await {
        return internal(&e);
    }
    app.catch_up_committed().await;
    let partition = taken.partition.to_string();
    answer(
        &headers,
        &json!({
            "erase": taken.erased.as_ref().map(|e| json!({"partition": partition, "offset": e.offset})),
            "hold": {"partition": partition, "offset": taken.hold},
            "erased": {
                "entity": id.as_str(),
                "parts": taken.erased.as_ref().map_or_else(Vec::new, |e| e.parts.clone()),
            },
        }),
    )
}

/// `POST /entity/{id}/mirror/release`: lifts the hold a takedown put on a mirrored
/// entity's key (01 §5.4; 0006 A66; 0126 A64), asked where the takedown is, so that a
/// sync or a load writes it again. `comment` is the
/// public reason. A key that is not held is refused (`ts-not-held`).
pub async fn release(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    headers: HeaderMap,
    Path(id_text): Path<String>,
    body: Bytes,
) -> Response {
    let Operator {
        tenant,
        registry,
        id,
        allowed: Allowed { actor, object },
    } = match operator(&app, &origin, &headers, &id_text, &body).await {
        Ok(x) => x,
        Err(r) => return r,
    };
    let mut cx = match begin(&app).await {
        Ok(cx) => cx,
        Err(r) => return r,
    };
    let result = release_mirror(
        app.store(),
        app.pipeline(),
        &mut cx,
        registry,
        &tenant,
        &id,
        object.get("comment").and_then(Value::as_str),
        &actor,
        triplespace_api_action::edit::now_micros(),
    )
    .await;
    let store = app.store();
    let (partition, offset) = match result {
        Ok(x) => x,
        Err(e) => {
            let _ = store.rollback(cx).await;
            return refused(&e);
        }
    };
    if let Err(e) = store.commit(cx).await {
        return internal(&e);
    }
    answer(
        &headers,
        &json!({
            "release": {"partition": partition.to_string(), "offset": offset},
            "released": {"entity": id.as_str()},
        }),
    )
}
