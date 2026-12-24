//! Credential requests over the API (0122 §8, §9, A16–A18; 25 §4.1, §4.3): filing one,
//! the list an issuer judges from, and an issuer's refusal.
//!
//! - **Filing** is for holders of `ts-requestcredential` in a credential registry. Only
//!   the request's shape is checked: whether the holder exists, holds the required link
//!   and carries the name chosen are the issuer's checks, and a request that fails them
//!   is filed and refused, with the reason, rather than turned away. A request to award
//!   is given its award's ID here (0122 A17).
//! - **The list** is read from the log. A holder of `ts-requestcredential` reads each
//!   request with its state; a member of `credential-issuer` also reads, for each pending
//!   request, the `facts` its checks need that are not public (0122 A16).
//! - **A refusal** is a member of `credential-issuer`'s, with one of the reasons of 25
//!   §4.3, appended only while nothing answers the request.

use serde_json::{Map, Value, json};
use triplespace_api_ingest::credential_requests::{self as store, AwardAsk, Entry, RIGHT};
use triplespace_credentials::issue::{Malformed, Reason, Request, RequestRef};
use triplespace_projections::queries;

use super::credential::{ISSUERS, missing, role, settings, standing};
use crate::api::Ctx;
use crate::response::ApiError;

/// The refusal for a request that lacks what its `act` needs.
fn invalid(e: &Malformed) -> ApiError {
    ApiError::new("ts-credential-request-invalid", e.to_string())
}

/// The caller's account, or `notloggedin`.
fn account(ctx: &Ctx) -> Result<String, ApiError> {
    ctx.caller
        .identity
        .actor_key
        .clone()
        .ok_or_else(|| ApiError::new("notloggedin", "A credential request is an account's."))
}

/// Whether the caller is one of the registry's issuers now (25 §4.2).
async fn is_issuer(ctx: &Ctx, actor: &str) -> Result<bool, ApiError> {
    let now = i64::try_from(crate::edit::now_micros()).unwrap_or(i64::MAX);
    Ok(
        queries::actors::memberships(ctx.db(), &ctx.tenant.slug, actor, now)
            .await?
            .iter()
            .any(|(group, _)| group == ISSUERS),
    )
}

fn text(body: &Map<String, Value>, key: &str) -> Option<String> {
    body.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// A request's `params` and `request` from a body, checked for shape as an issuer will
/// read them. The award's ID is not known yet, so a placeholder stands for it.
fn shape(body: &Map<String, Value>) -> Result<(Value, Value), ApiError> {
    let act = text(body, "act").unwrap_or_default();
    let request = if act == "revoke" {
        json!({"award": text(body, "award"), "reason": text(body, "revocation_reason")})
    } else {
        let mut r = json!({
            "holder": text(body, "holder"),
            "name": text(body, "name"),
            "name_source": text(body, "name_source"),
        });
        if let Some(expires) = text(body, "expires") {
            if triplespace_projections::feed::parse_timestamp(&expires).is_none() {
                return Err(invalid(&Malformed("expires")));
            }
            r["expires"] = Value::String(expires);
        }
        r
    };
    let params = json!({"act": act, "achievement": text(body, "achievement"), "award": "Q0"});
    let at = RequestRef {
        partition: String::new(),
        offset: 0,
    };
    Request::read(at, "", &params, &request).map_err(|e| invalid(&e))?;
    for id in [&params["achievement"], &request["award"]] {
        let local = id.as_str().is_none_or(|id| {
            id.strip_prefix('Q')
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        });
        if !local {
            return Err(invalid(&Malformed("achievement")));
        }
    }
    Ok((params, request))
}

/// What became of a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Pending,
    Awarded,
    Revoked,
    Refused,
}

impl State {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Awarded => "awarded",
            Self::Revoked => "revoked",
            Self::Refused => "refused",
        }
    }
}

/// The role properties a request's state is read from.
struct Roles {
    /// `request`: the statement by which an award names the request it carries out.
    request: Option<String>,
    /// `revoked`.
    revoked: Option<String>,
}

impl Roles {
    fn of(settings: &triplespace_accounts::settings::Snapshot) -> Self {
        Self {
            request: role(settings, "request"),
            revoked: role(settings, "revoked"),
        }
    }
}

/// The item `id`, where there is one the caller may read.
async fn item(ctx: &Ctx, id: &str) -> Result<Option<Value>, ApiError> {
    let Ok(entity_id) = super::entities::parse_id(id) else {
        return Ok(None);
    };
    let entity = super::entities::entity_json(ctx, &entity_id, id).await?;
    Ok(entity.get("missing").is_none().then_some(entity))
}

/// Whether `entity` is the award that carries out the request at `offset` of
/// `partition`: its `request` statement holds `{partition}/{offset}` (25 §3), the
/// partition written as the record route names it. An item at the request's ID that
/// does not say so is not its award (0122 A18).
fn carries_out(entity: &Value, property: Option<&str>, partition: u64, offset: u64) -> bool {
    let named = format!("{partition}/{offset}");
    property.is_some_and(|p| {
        standing(entity, p).any(|s| s["mainsnak"]["datavalue"]["value"].as_str() == Some(&*named))
    })
}

/// A request's state: refused where a refusal names it; for an award, awarded once the
/// item its ID names exists and names the request (0122 A17, A18); for a revocation,
/// revoked once the award has a `revoked` statement.
async fn state_of(ctx: &Ctx, entry: &Entry, roles: &Roles) -> Result<State, ApiError> {
    if entry.refusal.is_some() {
        return Ok(State::Refused);
    }
    let text = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
    if entry.params["act"] == "revoke" {
        let award = match text(&entry.request, "award") {
            Some(id) => item(ctx, &id).await?,
            None => None,
        };
        let revoked = award.is_some_and(|e| {
            roles
                .revoked
                .as_deref()
                .is_some_and(|p| standing(&e, p).next().is_some())
        });
        return Ok(if revoked {
            State::Revoked
        } else {
            State::Pending
        });
    }
    let award = match text(&entry.params, "award") {
        Some(id) => item(ctx, &id).await?,
        None => None,
    };
    let awarded = award.is_some_and(|e| {
        carries_out(
            &e,
            roles.request.as_deref(),
            entry.filed.partition,
            entry.filed.offset,
        )
    });
    Ok(if awarded {
        State::Awarded
    } else {
        State::Pending
    })
}

/// A request as the API shows it. `actor` is who filed it as its reader may see them, in
/// the REST API's shape (09 §9.9): nothing here writes the entry's key.
fn entry_json(entry: &Entry, state: State, actor: Value) -> Value {
    let mut v = json!({
        "id": entry.filed.id,
        "partition": entry.filed.partition,
        "offset": entry.filed.offset,
        "time": triplespace_projections::feed::iso8601(entry.time),
        "reason": entry.reason,
        "act": entry.params["act"],
        "achievement": entry.params["achievement"],
        "award": entry.params["award"],
        "request": entry.request,
        "state": state.as_str(),
    });
    v["actor"] = actor;
    if let Some(r) = &entry.refusal {
        v["refusal"] = json!({"reason": r.code, "comment": r.why});
    }
    v
}

/// `POST /credential/requests`: files a request as the caller.
///
/// # Errors
///
/// `ts-no-credential` off a registry, `notloggedin`, `permissiondenied` without the
/// right, `ts-credential-request-invalid` for a body without what its `act` needs; the
/// store's.
pub async fn file(ctx: &mut Ctx, body: &Map<String, Value>) -> Result<Value, ApiError> {
    settings(ctx).await?;
    let actor = account(ctx)?;
    ctx.caller.require(RIGHT)?;
    let (params, request) = shape(body)?;
    let reason = text(body, "reason");
    let app = ctx.app.clone();
    let (store_, tenant) = (app.store(), ctx.tenant.slug.clone());
    let now = crate::edit::now_micros();
    let mut cx = scatter_projection::Backend::begin(store_)
        .await
        .map_err(ApiError::internal)?;
    let act = params["act"].as_str().unwrap_or_default();
    let filed = if act == "award" {
        let ask = AwardAsk {
            achievement: params["achievement"].as_str().unwrap_or_default(),
            request: &request,
        };
        store::file_award(
            store_,
            app.pipeline(),
            &mut cx,
            &tenant,
            ask,
            &actor,
            reason.as_deref(),
            now,
        )
        .await
        .map(|(filed, award)| (filed, Some(award)))
    } else {
        let event = store::event(act, None, None, &request, now);
        store::file(
            store_,
            app.pipeline(),
            &mut cx,
            &tenant,
            &event,
            &actor,
            reason.as_deref(),
            now,
        )
        .await
        .map(|filed| (filed, None))
    };
    let (filed, award) = match filed {
        Ok(f) => f,
        Err(e) => {
            let _ = scatter_projection::Backend::rollback(store_, cx).await;
            return Err(ApiError::internal(e));
        }
    };
    scatter_projection::Backend::commit(store_, cx)
        .await
        .map_err(ApiError::internal)?;
    let entry = Entry {
        filed,
        actor: Some(actor),
        time: now,
        reason,
        params: json!({"act": act, "achievement": params["achievement"], "award": award}),
        request,
        refusal: None,
    };
    // The caller's own request: its account is told to it as the session is.
    let own = crate::rest_actor::caller_json(&ctx.caller);
    Ok(json!({"request": entry_json(&entry, State::Pending, own)}))
}

/// Whether a pending request to award holds `id` for the caller (07 §5.4; 25 §4.3): the
/// tenant is a credential registry, the caller is one of its issuers, and a request that
/// no refusal answers names `id` as its award's. The request is the reservation, held
/// for the group; the create's own check that `id` has no record yet is what uses it up.
/// 0024 A36
///
/// # Errors
///
/// The store's.
pub(crate) async fn reserves(ctx: &Ctx, id: &str) -> Result<bool, ApiError> {
    if settings(ctx).await.is_err() {
        return Ok(false);
    }
    let Some(actor) = ctx.caller.identity.actor_key.as_deref() else {
        return Ok(false);
    };
    if !is_issuer(ctx, actor).await? {
        return Ok(false);
    }
    let entries = store::list(ctx.db(), &ctx.tenant.slug)
        .await
        .map_err(ApiError::internal)?;
    Ok(entries.iter().any(|e| {
        e.refusal.is_none() && e.params["act"] == "award" && e.params["award"].as_str() == Some(id)
    }))
}

/// The answer to an issuer's create under a request's ID that already has its award
/// (25 §4.3): nothing is appended, and the issuer reads this as done.
pub(crate) fn awarded(id: &str) -> ApiError {
    ApiError::new(
        "ts-credential-awarded",
        format!("{id} is already written: the request it carries out is awarded."),
    )
    .with("id", json!(id))
}

/// What an issuer's checks need of the holder a request names (25 §4.3): the account the
/// required link's name resolves to, or the account whose actor key it is where the
/// registry requires no link; its links; and the name the holder provided.
async fn holder(ctx: &Ctx, required: Option<&str>, name: &str) -> Result<Value, ApiError> {
    let (db, tenant) = (ctx.db(), ctx.tenant.slug.as_str());
    let key = match required {
        Some(issuer) => queries::actors::link_by_name(db, tenant, issuer, name)
            .await?
            .map(|l| l.local),
        // 0122 A18: with no link required the request names the account by its key,
        // since a registry's account names are placeholders (25 §2).
        None => Some(name.to_owned()),
    };
    let Some(key) = key else {
        return Ok(Value::Null);
    };
    let Some(row) = queries::actors::account(db, tenant, &key).await? else {
        return Ok(Value::Null);
    };
    // An account whose name is hidden from the issuer answers as no account does (09
    // §9.9; 0122 A7): its key, its links and the name it gave would each name it.
    if crate::activity::shown(ctx, &key).await?.is_hidden() {
        return Ok(Value::Null);
    }
    let links = queries::actors::links(db, tenant, &key).await?;
    let own = triplespace_accounts::preferences::own(ctx.accounts().await?, &key).await?;
    let subject = key.split_once(':').map_or(&*key, |(_, s)| s);
    Ok(json!({
        "key": key,
        "account": format!("{}/user/{subject}", ctx.tenant.public_base.trim_end_matches('/')),
        "vanished": row.status == "vanished",
        "links": links
            .iter()
            .map(|l| {
                let issuer_name = crate::external::Scope::registry()
                    .by_code(&l.issuer)
                    .map_or_else(|| l.issuer.clone(), |i| i.name.clone());
                json!({"issuer": l.issuer, "issuer_name": issuer_name,
                    "username": l.username, "name": l.name})
            })
            .collect::<Vec<_>>(),
        "own_name": own.get("credentials.name").and_then(Value::as_str).filter(|s| !s.is_empty()),
    }))
}

/// `GET /credential/requests`: every request, newest first, with its state; for an
/// issuer, each pending one with its `facts`.
///
/// # Errors
///
/// `ts-no-credential` off a registry, `notloggedin`, `permissiondenied` for a caller who
/// neither files requests nor issues; the store's.
pub async fn list(ctx: &mut Ctx) -> Result<Value, ApiError> {
    let settings = settings(ctx).await?;
    let actor = account(ctx)?;
    let issuer = is_issuer(ctx, &actor).await?;
    if !issuer {
        ctx.caller.require(RIGHT)?;
    }
    let roles = Roles::of(&settings);
    let required = settings
        .value("credentials.require_link")
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_else(|| "wikimedia-central".into());
    let required = (required != "none").then_some(required);
    let entries = store::list(ctx.db(), &ctx.tenant.slug)
        .await
        .map_err(ApiError::internal)?;
    // Who filed each, as the caller may see them (09 §9.9).
    let mut filers: Vec<String> = entries.iter().filter_map(|e| e.actor.clone()).collect();
    filers.sort();
    filers.dedup();
    let filers = ctx
        .viewer()
        .await?
        .actors(ctx.db(), &filers)
        .await
        .map_err(ApiError::internal)?;
    let mut out = Vec::with_capacity(entries.len());
    for entry in entries.iter().rev() {
        let state = state_of(ctx, entry, &roles).await?;
        let filer = crate::rest_actor::named_json(&filers, entry.actor.as_deref());
        let mut v = entry_json(entry, state, filer);
        if issuer && state == State::Pending {
            // 0122 A18: filing is refused without the right, so a request in
            // the log was filed by an account that held it at the request's offset.
            let mut facts = json!({"entitled": entry.actor.is_some(), "required_link": required});
            if let Some(name) = entry.request.get("holder").and_then(Value::as_str) {
                facts["holder"] = holder(ctx, required.as_deref(), name).await?;
            }
            if entry.params["act"] == "revoke" {
                // 0122 A21: an item with a `recipient` statement is an award (25 §3).
                let award = match entry.request.get("award").and_then(Value::as_str) {
                    Some(id) => item(ctx, id).await?,
                    None => None,
                };
                let is_award = |e: &Value| {
                    role(&settings, "recipient").is_some_and(|p| standing(e, &p).next().is_some())
                };
                facts["award"] = match award.filter(is_award) {
                    None => Value::Null,
                    Some(e) => {
                        let revoked = roles
                            .revoked
                            .as_deref()
                            .is_some_and(|p| standing(&e, p).next().is_some());
                        json!(if revoked { "revoked" } else { "stands" })
                    }
                };
            }
            v["facts"] = facts;
        }
        out.push(v);
    }
    let mut answer = json!({"requests": out});
    if issuer {
        answer["registry"] = registry(ctx, &settings);
    }
    Ok(answer)
}

/// The roles a registry's statements fill (25 §3).
const ROLES: [&str; 11] = [
    "achievement",
    "recipient",
    "recipient-name",
    "awarded",
    "expires",
    "revoked",
    "request",
    "credential",
    "criteria",
    "name-source",
    "revocation-reason",
];

/// What an issuer needs of the registry to build an award and its credential, so that
/// it reads no setting itself (0122 A21): the base its documents' IRIs carry, which is
/// that of the credential routes, the registry's own address and name, the
/// content language, the property each role names, and how long a status list is valid,
/// in seconds.
fn registry(ctx: &Ctx, settings: &triplespace_accounts::settings::Snapshot) -> Value {
    let text = |key: &str| {
        settings
            .value(key)
            .as_ref()
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let roles: Map<String, Value> = ROLES
        .iter()
        .map(|r| ((*r).to_owned(), json!(role(settings, r))))
        .collect();
    let validity = text("credentials.status_validity")
        .as_deref()
        .and_then(triplespace_accounts::settings::value::duration_seconds)
        .filter(|s| *s > 0.0)
        .unwrap_or(365.0 * 86_400.0);
    json!({
        "base": super::credential::base_of(ctx),
        "site": ctx.tenant.public_base,
        "name": text("site.name").unwrap_or_else(|| ctx.tenant.slug.clone()),
        "language": text("site.language").unwrap_or_else(|| "en".into()),
        "roles": roles,
        "status_validity": validity,
    })
}

/// `POST /credential/requests/{id}/refusal`: an issuer's refusal of the request `id`,
/// with `reason` one of the codes of 25 §4.3, and, signed, `time` and `ts-signature`:
/// the issuer's key over the event `{type: "credential", action: "refuse", time, target:
/// {kind: "record", partition, offset}, params: {reason}}` and the comment. Answers `refused: false` where the request
/// was answered already, which an issuer reads as done.
///
/// # Errors
///
/// `ts-no-credential` off a registry or for no such request, `notloggedin`,
/// `permissiondenied` for a caller that is no issuer, `ts-credential-request-invalid`
/// for a reason that is none of the six or a signed time far from the server's,
/// `ts-bad-signature`, `ts-signature-required`; the store's.
pub async fn refuse(ctx: &mut Ctx, id: &str, body: &Map<String, Value>) -> Result<Value, ApiError> {
    let settings = settings(ctx).await?;
    let actor = account(ctx)?;
    if !is_issuer(ctx, &actor).await? {
        return Err(ApiError::permission_denied("credential-issuer"));
    }
    let code = text(body, "reason").unwrap_or_default();
    let Some(reason) = Reason::from_code(&code) else {
        return Err(invalid(&Malformed("reason")));
    };
    let entries = store::list(ctx.db(), &ctx.tenant.slug)
        .await
        .map_err(ApiError::internal)?;
    let Some(entry) = entries.iter().find(|e| e.filed.id == id) else {
        return Err(missing());
    };
    let roles = Roles::of(&settings);
    if state_of(ctx, entry, &roles).await? != State::Pending {
        return Ok(json!({"refused": false}));
    }
    // 0122 A18: the refusal is the issuer's record. A signed one carries the time the
    // issuer signed, near the server's; an unsigned one is a subsidiary's only where
    // the tenant does not require signatures.
    let now = crate::edit::now_micros();
    let signature = match body.get(crate::signing::PARAM) {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(crate::signing::parse(s)?),
        Some(v) => Some(crate::signing::parse(&v.to_string())?),
    };
    let signature = match signature.as_deref() {
        None => None,
        Some([one]) => Some(one),
        Some(_) => return Err(crate::signing::bad("a refusal is one record")),
    };
    let time = match (signature, body.get("time").and_then(Value::as_u64)) {
        (Some(_), Some(t)) if t.abs_diff(now) <= CLOCK_SKEW => t,
        (Some(_), _) => return Err(invalid(&Malformed("time"))),
        (None, _) => {
            let bot = ctx.caller.identity.kind == Some(scatter_actors::actor::ActorKind::Bot);
            if bot && crate::signing::required(ctx).await? {
                return Err(ApiError::new(
                    "ts-signature-required",
                    "This wiki requires subsidiary accounts to sign their writes: give \
                     `ts-signature` over the refusal's event and comment, and its `time`.",
                ));
            }
            now
        }
    };
    let comment = text(body, "comment");
    let app = ctx.app.clone();
    let store_ = app.store();
    let mut cx = scatter_projection::Backend::begin(store_)
        .await
        .map_err(ApiError::internal)?;
    let done = store::refuse(
        store_,
        app.pipeline(),
        &mut cx,
        &ctx.tenant.slug,
        id,
        entry.filed.offset,
        store::Refusing {
            code: reason.code(),
            time,
            why: comment.as_deref(),
            signature,
        },
        &actor,
        now,
    )
    .await;
    match done {
        Ok(refused) => {
            scatter_projection::Backend::commit(store_, cx)
                .await
                .map_err(ApiError::internal)?;
            Ok(json!({"refused": refused}))
        }
        Err(e) => {
            let _ = scatter_projection::Backend::rollback(store_, cx).await;
            Err(crate::signing::refusal(&e).unwrap_or_else(|| ApiError::internal(e)))
        }
    }
}

/// How far a signed refusal's `time` may be from the server's clock, in microseconds:
/// five minutes.
const CLOCK_SKEW: u64 = 5 * 60 * 1_000_000;

#[cfg(test)]
mod tests {
    use super::*;

    // 0122 A17, A18; 25 §3: an item at a request's ID is its award only where its
    // `request` statement names the request.
    #[test]
    fn an_award_names_the_request_it_carries_out() {
        let with = |value: &str, rank: &str| {
            json!({"id": "Q1234", "claims": {"P9": [{"rank": rank,
                "mainsnak": {"snaktype": "value", "datavalue": {"type": "string", "value": value}}}]}})
        };
        assert!(carries_out(&with("77/41", "normal"), Some("P9"), 77, 41));
        assert!(!carries_out(&with("77/42", "normal"), Some("P9"), 77, 41));
        assert!(!carries_out(
            &with("77/41", "deprecated"),
            Some("P9"),
            77,
            41
        ));
        assert!(!carries_out(&with("77/41", "normal"), None, 77, 41));
        assert!(!carries_out(
            &json!({"id": "Q1234", "claims": {}}),
            Some("P9"),
            77,
            41
        ));
    }

    fn body(v: Value) -> Map<String, Value> {
        match v {
            Value::Object(o) => o,
            _ => Map::new(),
        }
    }

    // 0122 §8, A15; 25 §4.1: a request without the members its `act` needs is not filed.
    #[test]
    fn a_request_is_checked_for_shape_before_it_is_filed() {
        let award = json!({"act": "award", "achievement": "Q12", "holder": "Jane Doe",
            "name": "Jane Q. Doe", "name_source": "wikimedia-central"});
        let (params, request) = shape(&body(award.clone())).unwrap();
        assert_eq!(params["act"], "award");
        assert_eq!(request["holder"], "Jane Doe");
        assert!(request.get("expires").is_none());
        for missing in ["achievement", "holder", "name", "name_source"] {
            let mut b = body(award.clone());
            b.remove(missing);
            assert_eq!(
                shape(&b).unwrap_err().code,
                "ts-credential-request-invalid",
                "{missing}"
            );
        }
        let mut b = body(award.clone());
        b.insert("expires".into(), json!("next year"));
        assert!(shape(&b).is_err());
        b.insert("expires".into(), json!("2028-01-01T00:00:00Z"));
        assert_eq!(shape(&b).unwrap().1["expires"], "2028-01-01T00:00:00Z");
        // An achievement is an item of this registry.
        let mut b = body(award);
        b.insert("achievement".into(), json!("WDQ12"));
        assert!(shape(&b).is_err());

        let revoke =
            json!({"act": "revoke", "award": "Q1234", "revocation_reason": "issued in error"});
        assert_eq!(shape(&body(revoke)).unwrap().1["award"], "Q1234");
        assert!(shape(&body(json!({"act": "revoke", "award": "Q1234"}))).is_err());
        assert!(shape(&body(json!({"act": "reissue"}))).is_err());
    }
}
