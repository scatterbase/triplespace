//! `action=userrights` (09 §3.3; 0016 A35–A38): MediaWiki's module for changing an
//! account's groups, written through [`triplespace_api_ingest::membership`].
//!
//! Parameters as MediaWiki's: `user` or `userid`; `add`, `remove` (`|`-separated);
//! `expiry`, one for every added group or one for them all (`infinite` by default);
//! `reason`; and the `userrights` token. The answer is MediaWiki's,
//! `{"userrights": {"user", "userid", "added", "removed"}}`, where a removal from a group
//! the account was not in is left out.
//!
//! **Unlike MediaWiki,** a group the caller may not change is refused (`permissiondenied`
//! naming the group) and nothing is written, where MediaWiki leaves such a group out and
//! writes the rest; a membership change is a public act, and half of one is a surprise.
//! Removing the last member of `owner` while something still needs it is
//! `ts-last-owner`, naming the permission nobody else would hold (09 §3.6).
//!
//! **`list=users`** (`ususers`, `usprop=groups|groupmemberships|blockinfo`) is what
//! `Special:UserRights` and `Special:Block` read: each named account's `userid`, `name`,
//! its groups (explicit memberships with `*` and `user`), `groupmemberships` with each
//! expiry, and `blockinfo` for a block in force (`blockexpiry`, `ts-blockremoves`). A name
//! hidden from the caller, or unknown, is `missing`, as MediaWiki answers. Triplespace adds
//! `usprop=operator`, for a subsidiary: its operator's name, its `subsidiarystatus`, and,
//! while it is not in `bot`, `botrequestpage` where `subsidiaries.request_page` is set; and
//! `usprop=subsidiaries`, for a primary account: its subsidiaries' names and statuses
//! (0024 §8, A24). An operator or subsidiary whose name is hidden from the caller is left
//! out, as the name would be.

use std::collections::BTreeMap;

use scatter_actors::Timestamp;
use scatter_actors::evaluate::Effective;
use scatter_actors::group::GroupRegistry;
use scatter_projection::Backend as _;
use serde_json::{Map, Value, json};
use triplespace_api_ingest::membership::{Change, MembershipError, Writer, change};
use triplespace_projections::queries;
use triplespace_projections::shown::ShownActor;

use crate::activity::{Names, named, write_user};
use crate::api::Ctx;
use crate::edit::now_micros;
use crate::response::{ApiError, ApiResponse};

/// The account a request names by `user` or `userid`: the key the change is written on,
/// and the account as the caller may see it (09 §9.9). A user ID reaches an account whose
/// name is hidden from the caller, and nothing of it is told.
async fn account(ctx: &Ctx) -> Result<(String, ShownActor), ApiError> {
    let tenant = &ctx.tenant.slug;
    let key = if let Some(id) = ctx.params.get("userid") {
        let n: u64 = id.parse().map_err(|_| ApiError::bad_value("userid", id))?;
        queries::actors::account_by_user_id(ctx.db(), tenant, n, false)
            .await?
            .ok_or_else(|| ApiError::says("nosuchuserid", "apierror-nosuchuserid", &[&n]))?
    } else {
        let name = ctx.params.required("user")?;
        let key = crate::activity::actor_key_of(ctx, name)
            .await?
            .ok_or_else(|| no_such_user(name))?;
        queries::actors::account(ctx.db(), tenant, &key)
            .await?
            .ok_or_else(|| no_such_user(name))?
            .key
    };
    let shown = crate::activity::shown(ctx, &key).await?;
    Ok((key, shown))
}

fn no_such_user(name: &str) -> ApiError {
    ApiError::says("nosuchuser", "ts-apierror-nosuchuser", &[&name])
}

/// The expiry of each added group: one each, or one for them all.
fn expiries(ctx: &Ctx, add: &[String]) -> Result<Vec<Option<Timestamp>>, ApiError> {
    let given = ctx.params.list("expiry");
    let parse = |t: &str| super::moderation::expiry(t);
    match given.len() {
        0 => Ok(vec![None; add.len()]),
        1 => {
            let e = parse(&given[0])?;
            Ok(vec![e; add.len()])
        }
        n if n == add.len() => given.iter().map(|t| parse(t)).collect(),
        _ => Err(ApiError::new(
            "toofewexpiries",
            format!(
                "{} expiry timestamps were provided where {} were needed.",
                given.len(),
                add.len()
            ),
        )),
    }
}

fn refused(e: MembershipError) -> ApiError {
    match e {
        MembershipError::Refused(r) => ApiError::new("permissiondenied", r.to_string()),
        MembershipError::UnknownGroup(g) => ApiError::bad_value("add", &g),
        MembershipError::LastOwner(p) => ApiError::new(
            "ts-last-owner",
            format!(
                "The last member of owner may leave only once a group other than owner, with a member, holds \"{p}\"."
            ),
        ),
        MembershipError::Store(m) => ApiError::internal(m),
    }
}

/// `action=userrights`.
pub async fn run(ctx: &mut Ctx) -> Result<ApiResponse, ApiError> {
    ctx.caller
        .check_token(&ctx.app, &ctx.params, "userrights")?;
    let actor = ctx
        .caller
        .identity
        .actor_key
        .clone()
        .ok_or_else(|| ApiError::permission_denied("userrights"))?;
    let (key, shown) = account(ctx).await?;
    let add = ctx.params.list("add");
    let remove = ctx.params.list("remove");
    let expires = expiries(ctx, &add)?;
    let registry = triplespace_accounts::groups::registry(ctx.db(), &ctx.tenant.slug).await?;
    let c = Change {
        account: key.clone(),
        add: add.into_iter().zip(expires).collect(),
        remove,
        reason: ctx.params.get("reason").unwrap_or_default().to_string(),
    };
    let store = ctx.app.store();
    let mut cx = store.begin().await.map_err(ApiError::internal)?;
    let out = change(
        store,
        ctx.app.pipeline(),
        &mut cx,
        &ctx.tenant.slug,
        &actor,
        Writer::Actor(&ctx.caller.effective),
        &registry,
        &c,
        now_micros(),
    )
    .await;
    let out = match out {
        Ok(o) => {
            store.commit(cx).await.map_err(ApiError::internal)?;
            o
        }
        Err(e) => {
            let _ = store.rollback(cx).await;
            return Err(refused(e));
        }
    };
    // Nothing to add, and the groups to remove were not held (16 §2.3: no event).
    if out.added.is_empty() && out.removed.is_empty() {
        ctx.unchanged("The user holds none of the groups to remove, and none was added.");
    }
    let mut answer = Map::new();
    write_user(&mut answer, Some(&shown), false, named(Names::USER));
    answer.insert("added".into(), json!(out.added));
    answer.insert("removed".into(), json!(out.removed));
    Ok(ApiResponse::ok(json!({ "userrights": answer })))
}

/// The groups an actor may change, as `meta=userinfo&uiprop=changeablegroups` and
/// `meta=siteinfo&siprop=usergroups` report them: `add`, `remove`, `add-self`,
/// `remove-self`.
#[must_use]
pub fn changeable(who: &Effective, registry: &GroupRegistry) -> Value {
    let mut out: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for (key, adding, own) in [
        ("add", true, false),
        ("remove", false, false),
        ("add-self", true, true),
        ("remove-self", false, true),
    ] {
        let list = out.entry(key).or_default();
        for g in registry.groups() {
            if scatter_actors::may_change_membership(who, registry, &g.name, adding, own).is_ok() {
                list.push(g.mediawiki_name.clone());
            }
        }
    }
    json!(out)
}

/// A group's own delegation lists, as `siprop=usergroups` reports them beside its rights.
#[must_use]
pub fn delegates(g: &scatter_actors::group::Group) -> Value {
    let mut m = serde_json::Map::new();
    for (key, list) in [
        ("add", &g.adds),
        ("remove", &g.removes),
        ("add-self", &g.adds_self),
        ("remove-self", &g.removes_self),
    ] {
        if !list.is_empty() {
            m.insert(key.into(), json!(list));
        }
    }
    Value::Object(m)
}

/// `list=users`.
pub async fn users(ctx: &Ctx, query: &mut Map<String, Value>) -> Result<(), ApiError> {
    ctx.caller.require("read")?;
    let props = ctx.params.list("usprop");
    let want = |p: &str| props.iter().any(|x| x == p);
    let now = i64::try_from(now_micros()).unwrap_or(i64::MAX);
    let mut out = Vec::new();
    for name in ctx.params.list("ususers") {
        // A key leads to its account even when the name is hidden (09 §6.3), but the
        // answer names the account, so it is `missing` to whoever may not see the name,
        // however the account was asked for. Failing to decide hides it.
        let mut found = None;
        if let Some(key) = crate::activity::actor_key_of(ctx, &name).await?
            && let Ok(shown) = crate::activity::shown(ctx, &key).await
            && !shown.is_hidden()
            && queries::actors::account(ctx.db(), &ctx.tenant.slug, &key)
                .await?
                .is_some()
        {
            found = Some((key, shown));
        }
        let Some((key, shown)) = found else {
            out.push(json!({"name": name, "missing": true}));
            continue;
        };
        let mut u = Map::new();
        write_user(&mut u, Some(&shown), false, named(Names::LISTED));
        if want("groups") || want("groupmemberships") {
            let rows = queries::actors::memberships(ctx.db(), &ctx.tenant.slug, &key, now).await?;
            if want("groups") {
                let mut groups = vec![json!("*"), json!("user")];
                groups.extend(rows.iter().map(|(group, _)| json!(group)));
                u.insert("groups".into(), Value::Array(groups));
            }
            if want("groupmemberships") {
                let list: Vec<Value> = rows
                    .iter()
                    .map(|(group, expires)| {
                        json!({
                            "group": group,
                            "expiry": match expires {
                                None => "infinity".to_string(),
                                Some(t) => crate::entity_json::iso8601(t.cast_unsigned()),
                            },
                        })
                    })
                    .collect();
                u.insert("groupmemberships".into(), Value::Array(list));
            }
        }
        if want("blockinfo")
            && let Some((removes, expires)) =
                queries::actors::tenant_block(ctx.db(), &ctx.tenant.slug, &key, now).await?
        {
            u.insert(
                "blockexpiry".into(),
                match expires {
                    None => json!("infinite"),
                    Some(t) => json!(crate::entity_json::iso8601(t.cast_unsigned())),
                },
            );
            u.insert(
                "ts-blockremoves".into(),
                match removes {
                    None => json!("all-but-read"),
                    Some(p) => json!(p),
                },
            );
        }
        // Where a surrogate's actor record is, for the one route that asks for it: the
        // erasure of its raw value (01 §5.1; 0126 A61). No other read names the record.
        if want("record")
            && ctx.caller.effective.holds("ts-erase")
            && let Some(offset) =
                queries::actors::surrogate_record(ctx.db(), &ctx.tenant.slug, &key).await?
            && let Some(partition) =
                triplespace_projections::common::partition_of(ctx.db(), &ctx.tenant.slug, "actors")
                    .await
                    .map_err(ApiError::internal)?
        {
            u.insert(
                "record".into(),
                json!({"partition": partition, "offset": offset}),
            );
        }
        if want("operator") || want("subsidiaries") {
            subsidiary_props(ctx, &key, want("operator"), want("subsidiaries"), &mut u).await?;
        }
        out.push(Value::Object(u));
    }
    query.insert("users".into(), Value::Array(out));
    Ok(())
}

/// `usprop=operator` and `usprop=subsidiaries` (0024 §8, A24): the operator relation, which
/// is public (07 §4.1), from either end.
async fn subsidiary_props(
    ctx: &Ctx,
    key: &str,
    operator: bool,
    subsidiaries: bool,
    u: &mut Map<String, Value>,
) -> Result<(), ApiError> {
    let Some(row) = queries::actors::account(ctx.db(), &ctx.tenant.slug, key).await? else {
        return Ok(());
    };
    let (kind, status) = (row.kind, row.status);
    if operator
        && kind == "bot"
        && let Some(op) = row.operator
        && let Ok(viewer) = ctx.viewer().await
        && let Ok(op) = viewer.actor(ctx.db(), &op).await
        && op.name().is_some()
    {
        // Named as a feed's row names it (09 §9.9); an operator the reader may not see
        // leaves the relation out, as a bot whose operator is nobody's to know.
        write_user(u, Some(&op), false, named(Names::OPERATOR));
        u.insert("subsidiarystatus".into(), json!(status));
        let flagged = queries::actors::memberships(
            ctx.db(),
            &ctx.tenant.slug,
            key,
            i64::try_from(now_micros()).unwrap_or(i64::MAX),
        )
        .await?
        .iter()
        .any(|(group, _)| group == "bot");
        if !flagged && status != "retired" {
            let (settings, _) =
                triplespace_accounts::settings::load(ctx.db(), Some(&ctx.tenant.slug)).await?;
            if let Some(page) = settings
                .value("subsidiaries.request_page")
                .and_then(|v| v.as_str().map(str::to_string))
                .filter(|p| !p.is_empty())
            {
                u.insert("botrequestpage".into(), json!(page));
            }
        }
    }
    if subsidiaries && kind == "registered" {
        let rows = queries::actors::subsidiaries(ctx.db(), &ctx.tenant.slug, key).await?;
        let keys: Vec<String> = rows.iter().map(|(sub, _)| sub.clone()).collect();
        let shown = ctx
            .viewer()
            .await?
            .actors(ctx.db(), &keys)
            .await
            .map_err(ApiError::internal)?;
        let list = rows
            .iter()
            .filter_map(|(sub, status)| {
                let sub = shown.get(sub).filter(|s| s.name().is_some())?;
                let mut listed = Map::new();
                write_user(&mut listed, Some(sub), false, named(Names::LISTED));
                listed.insert("status".into(), json!(status));
                Some(Value::Object(listed))
            })
            .collect();
        u.insert("subsidiaries".into(), Value::Array(list));
    }
    Ok(())
}
