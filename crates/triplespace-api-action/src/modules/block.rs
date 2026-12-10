//! `action=block` and `action=unblock` (09 §3.3, §6.3; 0016 §3; 0023 §8), in MediaWiki's
//! shapes, written through [`triplespace_api_ingest::blocks`].
//!
//! - **`action=block`**: `user` or `userid`; `expiry` (`infinite` by default); `reason`;
//!   `nocreate`, which also removes `createaccount`; `reblock` to replace a block in
//!   force (otherwise `alreadyblocked`); `hidename`, which needs `hideuser` and writes an
//!   `actor` ACL beside the block, restricting the name to the suppression group
//!   (`suppress/hide-user`); as in MediaWiki, only on an indefinite block. Triplespace adds `tsallbutread`: a block of everything but
//!   `read`, where MediaWiki's default removes `edit` and `createpage`. `autoblock` also
//!   blocks, for `autoblock.expiry`, each address the account then writes from (09
//!   §3.5). The other MediaWiki options (`noemail`, `allowusertalk`, partial blocks) are
//!   not served and are ignored with a warning.
//! - **`action=unblock`**: `user`, `userid` or `id` (a block's log ID); `reason`. An account
//!   not blocked is `cantunblock`. `user=#{id}` lifts one autoblock, as in MediaWiki;
//!   nothing is logged for it, since an autoblock is not in the log. As in MediaWiki, an unblock, or a `reblock` without
//!   `hidename`, by a caller holding `hideuser` also lifts the hide on the name (retiring
//!   the `actor` ACL, 09 §4.3); an administrator without `hideuser` lifts the block alone,
//!   and the name stays hidden.
//!
//! **An address or a CIDR range as `user`** (09 §3.5) is a block set by hand on it:
//! `expiry`, `reason`, `nocreate`, `tsallbutread` and `reblock` as for an account, and
//! MediaWiki's `anononly`, with which the block leaves requests made logged in alone
//! and without which it applies to them too, but for holders of `ipblock-exempt`;
//! `hidename` and `autoblock` mean nothing there and are ignored with a warning. A range is at most a /16, or a /19 in IPv6
//! (`rangeblock-toolarge`). It is kept in `private` and writes no record, so its `id` is
//! its own. `action=unblock` takes the same address or range, or `user=#{id}`.
//!
//! The answer's `id` is the block record's log ID: blocks have no IDs of their own.
//!
//! **`action=globalblock`** (0028 §4, §11), in GlobalBlocking's shape and at the farm
//! base only: `target` (an address or a range), `expiry`, `reason`, `anononly`, `modify`
//! to replace one in force, and `unblock` to lift it (`target` may then be `#{id}`). A
//! farm-wide block removes `edit`, `createpage` and `createaccount` on every tenant. It
//! needs `block` there, which is the primary tenant's. **`list=globalblocks`** (`bgip`,
//! `bglimit`) lists them there, `address` for holders of `block` only.
//!
//! **`list=blocks`** (`bkusers`, `bkip`, `bklimit`): the blocks in force, newest first, as
//! `Special:BlockList` shows them: `id` (the block's log ID), `user`, `userid`, `by`,
//! `byid`, `timestamp`, `expiry`, `reason`, `nocreate`, `autoblock`, and Triplespace's
//! `ts-removes`. Without `bkusers`, the autoblocks in force follow, each with `id`,
//! `automatic`, `timestamp` and `expiry` and never its address; a holder of `block` also
//! sees `ts-parent`, the account it follows, unless that name is hidden from them. Then
//! the blocks set by hand on addresses, each with `id`, `ts-address`, `anononly` where it
//! is, `by`, `timestamp`, `expiry`, `reason` and `ts-removes`; `user`, the address or
//! range, is for holders of `block` only, and everyone else sees `ts-address-withheld`.
//! `bkip` gives the blocks set by hand whose range holds an address or a range, and an
//! address or range among `bkusers` the block on exactly it; both need `block`, since
//! either would otherwise tell which address a block is on.
//! A block on an account whose name is hidden from the caller is left out, as MediaWiki
//! leaves it out for those without `hideuser` (09 §6.3), so a page may hold fewer than
//! `bklimit`; the suppression group sees the block with the name and `ts-hidden`.

use scatter_actors::Timestamp;
use scatter_actors::acl::{Acl, ReadKind, Target};
use scatter_actors::key::ActorKey;
use scatter_actors::membership::{Block, BlockScope};
use scatter_projection::Backend as _;
use serde_json::{Value, json};
use triplespace_accounts::ip_block::{Range, RangeError};
use triplespace_api_ingest::blocks::{BlockError, write};

use crate::api::Ctx;
use crate::edit::now_micros;
use crate::response::{ApiError, ApiResponse};

fn refused(e: BlockError) -> ApiError {
    match e {
        BlockError::Denied => ApiError::permission_denied("block"),
        BlockError::AlreadyBlocked => ApiError::new(
            "alreadyblocked",
            "The user you tried to block was already blocked.",
        ),
        BlockError::NotBlocked => ApiError::new(
            "cantunblock",
            "The block you specified was not found. It may have been unblocked already.",
        ),
        BlockError::Store(m) => ApiError::internal(m),
    }
}

/// The account named by `user` or `userid`, or for an unblock by `id`: key and name.
async fn target(ctx: &Ctx) -> Result<(String, String), ApiError> {
    let tenant = &ctx.tenant.slug;
    if let Some(id) = ctx.params.get("id") {
        let n: i64 = id.parse().map_err(|_| ApiError::bad_value("id", id))?;
        let row = ctx
            .db()
            .query_opt(
                "SELECT a.target_id, v.name FROM view.activity a
                 JOIN view.actor v ON v.tenant = a.tenant AND v.actor_key = a.target_id
                 WHERE a.tenant = $1 AND a.logid = $2 AND a.log_type = 'block'",
                &[tenant, &n],
            )
            .await?
            .ok_or_else(|| {
                ApiError::new("nosuchblockid", format!("There is no block with ID {n}."))
            })?;
        // A block ID reaches an account whose name may be hidden from the caller (09
        // §6.3): the account is acted on, and the name is not told.
        let key: String = row.get(0);
        let effective = &ctx.caller.effective;
        let hidden = triplespace_projections::acl_read::hidden_actors(
            ctx.db(),
            tenant,
            std::slice::from_ref(&key),
            |g| effective.reads_in(g),
            Timestamp(now_micros()),
        )
        .await
        .map_err(ApiError::internal)?;
        let name = if hidden.contains(&key) {
            String::new()
        } else {
            row.get::<_, Option<String>>(1).unwrap_or_default()
        };
        return Ok((key, name));
    }
    let row = if let Some(id) = ctx.params.get("userid") {
        let n: u64 = id.parse().map_err(|_| ApiError::bad_value("userid", id))?;
        ctx.db()
            .query_opt(
                "SELECT actor_key, name FROM view.actor
                 WHERE tenant = $1 AND name IS NOT NULL AND split_part(actor_key, ':', 2) = $2
                 ORDER BY actor_key LIMIT 1",
                &[tenant, &n.to_string()],
            )
            .await?
            .ok_or_else(|| {
                ApiError::new("nosuchuserid", format!("There is no user with ID {n}."))
            })?
    } else {
        let name = ctx.params.required("user")?;
        let key = crate::activity::actor_key_of(ctx, name)
            .await?
            .ok_or_else(|| {
                ApiError::new("nosuchuser", format!("The user \"{name}\" does not exist."))
            })?;
        ctx.db()
            .query_one(
                "SELECT actor_key, name FROM view.actor WHERE tenant = $1 AND actor_key = $2",
                &[tenant, &key],
            )
            .await?
    };
    Ok((
        row.get(0),
        row.get::<_, Option<String>>(1).unwrap_or_default(),
    ))
}

async fn save(
    ctx: &Ctx,
    account: &str,
    block: &Block,
    reblock: bool,
    reason: &str,
) -> Result<Option<u64>, ApiError> {
    let actor = ctx
        .caller
        .identity
        .actor_key
        .clone()
        .ok_or_else(|| ApiError::permission_denied("block"))?;
    let store = ctx.app.store();
    let mut cx = store.begin().await.map_err(ApiError::internal)?;
    match write(
        store,
        ctx.app.pipeline(),
        &mut cx,
        &ctx.tenant.slug,
        &actor,
        &ctx.caller.effective,
        account,
        block,
        reblock,
        reason,
        now_micros(),
    )
    .await
    {
        Ok(record) => {
            store.commit(cx).await.map_err(ApiError::internal)?;
            Ok(record.header().logid)
        }
        Err(e) => {
            let _ = store.rollback(cx).await;
            Err(refused(e))
        }
    }
}

/// `action=block`.
pub async fn block(ctx: &mut Ctx) -> Result<ApiResponse, ApiError> {
    ctx.caller.check_csrf(&ctx.app, &ctx.params)?;
    ctx.caller.require("block")?;
    let hidename = ctx.params.flag("hidename");
    if hidename {
        ctx.caller.require("hideuser")?;
    }
    match ctx.params.get("user").map(Range::parse) {
        Some(Ok(range)) => return block_address(ctx, &range).await,
        Some(Err(RangeError::TooWide)) => return Err(too_wide()),
        _ => {}
    }
    let (account, name) = target(ctx).await?;
    if Some(account.as_str()) == ctx.caller.identity.actor_key.as_deref() {
        return Err(ApiError::new(
            "ts-cantblock-self",
            "You cannot block yourself.",
        ));
    }
    let expiry_text = ctx.params.get("expiry").unwrap_or("infinite").to_string();
    let expires = super::moderation::expiry(&expiry_text)?;
    if hidename && expires.is_some() {
        return Err(ApiError::new(
            "ipb_expiry_temp",
            "Hidden username blocks must be indefinite.",
        ));
    }
    let nocreate = ctx.params.flag("nocreate");
    let removes = if ctx.params.flag("tsallbutread") {
        BlockScope::AllButRead
    } else {
        let mut p: std::collections::BTreeSet<String> =
            ["edit".to_string(), "createpage".to_string()].into();
        if nocreate {
            p.insert("createaccount".into());
        }
        BlockScope::Permissions(p)
    };
    let reason = ctx.params.get("reason").unwrap_or_default().to_string();
    let mut response = ApiResponse::default();
    let autoblock = ctx.params.flag("autoblock");
    for p in ["noemail", "allowusertalk", "partial"] {
        if ctx.params.flag(p) {
            response.warn(
                "block",
                &format!("The \"{p}\" option is not served and was ignored."),
            );
        }
    }
    let logid = save(
        ctx,
        &account,
        &Block::Block {
            removes,
            expires,
            autoblock,
        },
        ctx.params.flag("reblock"),
        &reason,
    )
    .await?;
    if hidename {
        let key = ActorKey::parse(&account).map_err(|e| ApiError::internal(e.to_string()))?;
        let (_, suppress_group) = super::moderation::groups(ctx).await?;
        let target = Target::Actor(key);
        let acl = Acl::read(target.clone(), ReadKind::Moderation, &suppress_group, None);
        super::moderation::save(ctx, target, Some(acl), &reason, &suppress_group, None).await?;
    } else if ctx.params.flag("reblock") {
        unhide(ctx, &account, &reason).await?;
    }
    let mut out = json!({"block": {
        "user": name,
        "userID": crate::activity::user_id(Some(&account)),
        "expiry": match expires {
            None => "infinite".to_string(),
            Some(Timestamp(t)) => triplespace_projections::feed::iso8601(t),
        },
        "id": logid,
        "reason": reason,
    }});
    for (flag, on) in [
        ("nocreate", nocreate),
        ("hidename", hidename),
        ("autoblock", autoblock),
    ] {
        if on {
            out["block"][flag] = json!(true);
        }
    }
    response.body = serde_json::from_value(out).unwrap_or_default();
    Ok(response)
}

/// Lifts the hide on `account`'s name, when there is one and the caller holds `hideuser`
/// (09 §4.3: an unhide is a retirement of the `actor` ACL). A caller without it leaves the
/// name hidden; nothing tells them it was.
async fn unhide(ctx: &Ctx, account: &str, reason: &str) -> Result<(), ApiError> {
    if ctx.caller.require("hideuser").is_err() {
        return Ok(());
    }
    let key = ActorKey::parse(account).map_err(|e| ApiError::internal(e.to_string()))?;
    let target = Target::Actor(key);
    let hidden = triplespace_projections::acl_read::current(
        ctx.db(),
        &ctx.tenant.slug,
        std::slice::from_ref(&target),
    )
    .await
    .map_err(ApiError::internal)?;
    if hidden.is_empty() {
        return Ok(());
    }
    let (_, suppress_group) = super::moderation::groups(ctx).await?;
    super::moderation::save(ctx, target, None, reason, &suppress_group, None).await?;
    Ok(())
}

/// `action=unblock`.
pub async fn unblock(ctx: &mut Ctx) -> Result<ApiResponse, ApiError> {
    ctx.caller.check_csrf(&ctx.app, &ctx.params)?;
    ctx.caller.require("block")?;
    if let Some(id) = ctx.params.get("user").and_then(|u| u.strip_prefix('#')) {
        // One autoblock, or one block on an address, by its ID (09 §3.5).
        let n: i64 = id.parse().map_err(|_| ApiError::bad_value("user", id))?;
        if triplespace_accounts::autoblock::lift(ctx.db(), &ctx.tenant.slug, n).await? {
            return Ok(ApiResponse::ok(
                json!({"unblock": {"id": n, "automatic": true}}),
            ));
        }
        if triplespace_accounts::ip_block::lift_id(ctx.db(), &ctx.tenant.slug, n).await? {
            return Ok(ApiResponse::ok(json!({"unblock": {"id": n}})));
        }
        return Err(refused(BlockError::NotBlocked));
    }
    match ctx.params.get("user").map(Range::parse) {
        Some(Ok(range)) => {
            if !triplespace_accounts::ip_block::lift(ctx.db(), &ctx.tenant.slug, &range).await? {
                return Err(refused(BlockError::NotBlocked));
            }
            return Ok(ApiResponse::ok(json!({"unblock": {
                "user": triplespace_accounts::ip_block::shown(&range.sql()),
            }})));
        }
        Some(Err(RangeError::TooWide)) => return Err(too_wide()),
        _ => {}
    }
    let (account, name) = target(ctx).await?;
    let reason = ctx.params.get("reason").unwrap_or_default().to_string();
    let logid = save(ctx, &account, &Block::Unblock, false, &reason).await?;
    unhide(ctx, &account, &reason).await?;
    let mut out = json!({"unblock": {
        "id": logid,
        "userid": crate::activity::user_id(Some(&account)),
        "reason": reason,
    }});
    if name.is_empty() {
        out["unblock"]["userhidden"] = json!(true);
    } else {
        out["unblock"]["user"] = json!(name);
    }
    Ok(ApiResponse::ok(out))
}

fn too_wide() -> ApiError {
    ApiError::new(
        "rangeblock-toolarge",
        format!(
            "Range blocks wider than /{} (/{} in IPv6) are not allowed.",
            triplespace_accounts::ip_block::WIDEST_V4,
            triplespace_accounts::ip_block::WIDEST_V6
        ),
    )
}

/// `action=block` on an address or a range (09 §3.5): a row in `private`, no record.
async fn block_address(ctx: &Ctx, range: &Range) -> Result<ApiResponse, ApiError> {
    let by = ctx
        .caller
        .identity
        .actor_key
        .clone()
        .ok_or_else(|| ApiError::permission_denied("block"))?;
    let expiry_text = ctx.params.get("expiry").unwrap_or("infinite").to_string();
    let expires = super::moderation::expiry(&expiry_text)?;
    let nocreate = ctx.params.flag("nocreate");
    let anononly = ctx.params.flag("anononly");
    let removes: Option<Vec<String>> = if ctx.params.flag("tsallbutread") {
        None
    } else {
        let mut p = vec!["edit".to_string(), "createpage".to_string()];
        if nocreate {
            p.push("createaccount".into());
        }
        Some(p)
    };
    let reason = ctx.params.get("reason").unwrap_or_default().to_string();
    let mut response = ApiResponse::default();
    for p in [
        "hidename",
        "autoblock",
        "noemail",
        "allowusertalk",
        "partial",
    ] {
        if ctx.params.flag(p) {
            response.warn(
                "block",
                &format!("The \"{p}\" option does not apply to an address and was ignored."),
            );
        }
    }
    let id = triplespace_accounts::ip_block::set(
        ctx.db(),
        &ctx.tenant.slug,
        range,
        removes.as_deref(),
        &by,
        &reason,
        expires.map(|t| t.0),
        ctx.params.flag("reblock"),
        anononly,
    )
    .await?
    .ok_or_else(|| refused(BlockError::AlreadyBlocked))?;
    let mut out = json!({"block": {
        "user": triplespace_accounts::ip_block::shown(&range.sql()),
        "expiry": match expires {
            None => "infinite".to_string(),
            Some(Timestamp(t)) => triplespace_projections::feed::iso8601(t),
        },
        "id": id,
        "reason": reason,
    }});
    if nocreate {
        out["block"]["nocreate"] = json!(true);
    }
    if anononly {
        out["block"]["anononly"] = json!(true);
    }
    response.body = serde_json::from_value(out).unwrap_or_default();
    Ok(response)
}

/// The blocks set by hand on addresses, as `list=blocks` shows them (09 §3.5), or with
/// `farm` the farm-wide ones as `list=globalblocks` does: the address or range itself
/// only to a holder of `block`. With `holding`, those whose range holds it.
async fn addresses(ctx: &Ctx, farm: bool, holding: Option<&Range>) -> Result<Vec<Value>, ApiError> {
    let scope = if farm {
        triplespace_accounts::ip_block::FARM
    } else {
        &ctx.tenant.slug
    };
    let listed = triplespace_accounts::ip_block::list(ctx.db(), scope, holding).await?;
    let tells = ctx.caller.effective.holds("block");
    let mut out = Vec::new();
    for a in listed {
        let mut b = json!({
            "id": a.id,
            "byid": crate::activity::user_id(Some(&a.by)),
            "timestamp": crate::entity_json::iso8601(a.created),
            "expiry": match a.expires {
                Some(t) => json!(crate::entity_json::iso8601(t)),
                None => json!("infinite"),
            },
            "reason": a.reason,
        });
        if a.anon_only {
            b["anononly"] = json!(true);
        }
        if !farm {
            b["ts-address"] = json!(true);
            b["ts-removes"] = match &a.removes {
                None => json!("all-but-read"),
                Some(p) => json!(p),
            };
        }
        let name = ctx
            .db()
            .query_opt(
                "SELECT name FROM view.actor WHERE tenant = $1 AND actor_key = $2",
                &[&ctx.tenant.slug, &a.by],
            )
            .await?
            .and_then(|n| n.get::<_, Option<String>>(0));
        b["by"] = json!(name.unwrap_or(a.by));
        if !farm
            && a.removes
                .as_ref()
                .is_some_and(|p| p.iter().any(|x| x == "createaccount"))
        {
            b["nocreate"] = json!(true);
        }
        if tells {
            b[if farm { "address" } else { "user" }] = json!(a.range);
        } else {
            b["ts-address-withheld"] = json!(true);
        }
        out.push(b);
    }
    Ok(out)
}

/// The autoblocks in force, as `list=blocks` shows them (09 §3.5): never an address. The
/// account each follows is told to a holder of `block` who may see its name.
async fn automatic(ctx: &Ctx) -> Result<Vec<Value>, ApiError> {
    let listed = triplespace_accounts::autoblock::list(ctx.db(), &ctx.tenant.slug).await?;
    let tells = ctx.caller.effective.holds("block");
    let keys: Vec<String> = listed.iter().map(|a| a.actor_key.clone()).collect();
    let effective = &ctx.caller.effective;
    let hidden = triplespace_projections::acl_read::hidden_actors(
        ctx.db(),
        &ctx.tenant.slug,
        &keys,
        |g| effective.reads_in(g),
        Timestamp(now_micros()),
    )
    .await
    .map_err(ApiError::internal)?;
    let mut out = Vec::new();
    for a in listed {
        // An autoblock that follows a hidden name would say the hidden account is blocked.
        if hidden.contains(&a.actor_key) {
            continue;
        }
        let mut b = json!({
            "id": a.id,
            "automatic": true,
            "timestamp": crate::entity_json::iso8601(a.created),
            "expiry": crate::entity_json::iso8601(a.expires),
        });
        if tells {
            let name = ctx
                .db()
                .query_opt(
                    "SELECT name FROM view.actor WHERE tenant = $1 AND actor_key = $2",
                    &[&ctx.tenant.slug, &a.actor_key],
                )
                .await?
                .and_then(|n| n.get::<_, Option<String>>(0));
            b["ts-parent"] = json!(name.unwrap_or(a.actor_key));
        }
        out.push(b);
    }
    Ok(out)
}

/// `list=blocks`.
#[allow(clippy::too_many_lines)] // one query and its row shape, read top to bottom
pub async fn list(
    ctx: &Ctx,
    query: &mut serde_json::Map<String, serde_json::Value>,
) -> Result<(), ApiError> {
    ctx.caller.require("read")?;
    let now = i64::try_from(now_micros()).unwrap_or(i64::MAX);
    let limit = i64::from(
        ctx.params
            .get("bklimit")
            .map_or(10, |l| {
                if l == "max" {
                    500
                } else {
                    l.parse::<u32>().unwrap_or(10)
                }
            })
            .clamp(1, 500),
    );
    let asked = ctx.params.get("bkusers").is_some();
    if let Some(ip) = ctx.params.get("bkip") {
        if asked {
            return Err(ApiError::new(
                "invalidparammix",
                "The parameters \"bkusers\" and \"bkip\" can not be used together.",
            ));
        }
        // Asking which blocks hold an address would tell which address a block is on.
        ctx.caller.require("block")?;
        let range = asked_range("bkip", ip)?;
        let held = addresses(ctx, false, Some(&range)).await?;
        query.insert("blocks".into(), Value::Array(held));
        return Ok(());
    }
    let mut only: Vec<String> = Vec::new();
    let mut ranges: Vec<Range> = Vec::new();
    for name in ctx.params.list("bkusers") {
        if let Ok(range) = Range::parse(&name) {
            ranges.push(range);
        } else if let Some(key) = crate::activity::actor_key_of(ctx, &name).await? {
            only.push(key);
        }
    }
    if !ranges.is_empty() {
        ctx.caller.require("block")?;
    }
    if asked && only.is_empty() && ranges.is_empty() {
        query.insert("blocks".into(), json!([]));
        return Ok(());
    }
    let rows = ctx
        .db()
        .query(
            "SELECT b.actor_key, b.removes, b.expires, a.name,
                    l.logid, l.actor_key, l.time, l.comment, b.autoblock
             FROM view.block b
             LEFT JOIN view.actor a ON a.tenant = b.tenant AND a.actor_key = b.actor_key
             LEFT JOIN LATERAL (
               SELECT logid, actor_key, time, comment FROM view.activity
               WHERE tenant = b.tenant AND target_kind = 3 AND target_id = b.actor_key
                 AND log_type = 'block' AND log_action IN ('block', 'reblock')
               ORDER BY time DESC LIMIT 1) l ON true
             WHERE b.tenant = $1 AND b.layer = 'tenant'
               AND (b.expires IS NULL OR b.expires > $2)
               AND ($3 OR b.actor_key = ANY($4))
             ORDER BY l.time DESC NULLS LAST, b.actor_key
             LIMIT $5",
            &[&ctx.tenant.slug, &now, &!asked, &only, &limit],
        )
        .await?;
    // The accounts blocked, and those who blocked them: a blocker whose name is hidden
    // is not named by the blocks they made (09 §6.3).
    let mut keys: Vec<String> = rows.iter().map(|r| r.get::<_, String>(0)).collect();
    for by in rows.iter().filter_map(|r| r.get::<_, Option<String>>(5)) {
        if !keys.contains(&by) {
            keys.push(by);
        }
    }
    let effective = &ctx.caller.effective;
    let hidden = triplespace_projections::acl_read::hidden_actors(
        ctx.db(),
        &ctx.tenant.slug,
        &keys,
        |g| effective.reads_in(g),
        Timestamp(now_micros()),
    )
    .await
    .map_err(ApiError::internal)?;
    // Which names are hidden at all, for the suppression group's column (19 §6.3).
    let hidden_at_all = triplespace_projections::acl_read::hidden_actors(
        ctx.db(),
        &ctx.tenant.slug,
        &keys,
        |_| false,
        Timestamp(now_micros()),
    )
    .await
    .map_err(ApiError::internal)?;
    let mut out = Vec::new();
    for r in &rows {
        let key: String = r.get(0);
        // A block on an account whose name is hidden from the caller is left out, as
        // MediaWiki leaves it out for those without `hideuser`: its reason, blocker and
        // time describe the person, and its `userid` leads to the account (09 §6.3).
        if hidden.contains(&key) {
            continue;
        }
        let mut b = serde_json::Map::new();
        if let Some(id) = r.get::<_, Option<i64>>(4) {
            b.insert("id".into(), json!(id));
        }
        b.insert("userid".into(), json!(crate::activity::user_id(Some(&key))));
        b.insert(
            "user".into(),
            json!(r.get::<_, Option<String>>(3).unwrap_or(key.clone())),
        );
        if hidden_at_all.contains(&key) {
            b.insert("ts-hidden".into(), json!(true));
        }
        let by = r.get::<_, Option<String>>(5);
        if by.as_ref().is_some_and(|by| hidden.contains(by)) {
            b.insert("byhidden".into(), json!(true));
        } else if let Some(by) = by {
            let name = ctx
                .db()
                .query_opt(
                    "SELECT name FROM view.actor WHERE tenant = $1 AND actor_key = $2",
                    &[&ctx.tenant.slug, &by],
                )
                .await?
                .and_then(|n| n.get::<_, Option<String>>(0));
            b.insert("by".into(), json!(name.unwrap_or(by.clone())));
            b.insert("byid".into(), json!(crate::activity::user_id(Some(&by))));
        }
        if let Some(t) = r.get::<_, Option<std::time::SystemTime>>(6) {
            let micros = t
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| u64::try_from(d.as_micros()).unwrap_or(u64::MAX));
            b.insert(
                "timestamp".into(),
                json!(crate::entity_json::iso8601(micros)),
            );
        }
        b.insert(
            "expiry".into(),
            match r.get::<_, Option<i64>>(2) {
                None => json!("infinite"),
                Some(t) => json!(crate::entity_json::iso8601(t.cast_unsigned())),
            },
        );
        b.insert(
            "reason".into(),
            json!(r.get::<_, Option<String>>(7).unwrap_or_default()),
        );
        let removes = r.get::<_, Option<Vec<String>>>(1);
        if removes
            .as_ref()
            .is_some_and(|p| p.iter().any(|x| x == "createaccount"))
        {
            b.insert("nocreate".into(), json!(true));
        }
        if r.get::<_, bool>(8) {
            b.insert("autoblock".into(), json!(true));
        }
        b.insert(
            "ts-removes".into(),
            match removes {
                None => json!("all-but-read"),
                Some(p) => json!(p),
            },
        );
        out.push(Value::Object(b));
    }
    if !asked {
        out.extend(automatic(ctx).await?);
        out.extend(addresses(ctx, false, None).await?);
    }
    for range in &ranges {
        // The block on exactly this address or range, not those that hold it.
        let exact = json!(triplespace_accounts::ip_block::shown(&range.sql()));
        let held = addresses(ctx, false, Some(range)).await?;
        out.extend(held.into_iter().filter(|b| b["user"] == exact));
    }
    query.insert("blocks".into(), Value::Array(out));
    Ok(())
}

/// An address or range a list parameter names.
fn asked_range(param: &str, value: &str) -> Result<Range, ApiError> {
    Range::parse(value).map_err(|e| match e {
        RangeError::TooWide => too_wide(),
        RangeError::NotAnAddress => ApiError::bad_value(param, value),
    })
}

/// The caller's own block in force, as `meta=userinfo&uiprop=blockinfo` reports it in
/// MediaWiki's fields (09 §3.3): the tenant's before the instance's.
pub async fn own(ctx: &Ctx) -> Result<Option<serde_json::Map<String, Value>>, ApiError> {
    let Some(key) = ctx.caller.identity.actor_key.as_deref() else {
        return Ok(None);
    };
    let now = i64::try_from(now_micros()).unwrap_or(i64::MAX);
    let Some(r) = ctx
        .db()
        .query_opt(
            "SELECT b.removes, b.expires, l.logid, l.actor_key, l.time, l.comment
             FROM view.block b
             LEFT JOIN LATERAL (
               SELECT logid, actor_key, time, comment FROM view.activity
               WHERE tenant = b.tenant AND target_kind = 3 AND target_id = b.actor_key
                 AND log_type = 'block' AND log_action IN ('block', 'reblock')
                 AND b.layer = 'tenant'
               ORDER BY time DESC LIMIT 1) l ON true
             WHERE b.tenant = $1 AND b.actor_key = $2
               AND (b.expires IS NULL OR b.expires > $3)
             ORDER BY b.layer = 'tenant' DESC LIMIT 1",
            &[&ctx.tenant.slug, &key, &now],
        )
        .await?
    else {
        return Ok(None);
    };
    let mut u = serde_json::Map::new();
    if let Some(id) = r.get::<_, Option<i64>>(2) {
        u.insert("blockid".into(), json!(id));
    }
    if let Some(by) = r.get::<_, Option<String>>(3) {
        let name = ctx
            .db()
            .query_opt(
                "SELECT name FROM view.actor WHERE tenant = $1 AND actor_key = $2",
                &[&ctx.tenant.slug, &by],
            )
            .await?
            .and_then(|n| n.get::<_, Option<String>>(0));
        u.insert("blockedby".into(), json!(name.unwrap_or(by.clone())));
        u.insert(
            "blockedbyid".into(),
            json!(crate::activity::user_id(Some(&by))),
        );
    }
    u.insert(
        "blockreason".into(),
        json!(r.get::<_, Option<String>>(5).unwrap_or_default()),
    );
    if let Some(t) = r.get::<_, Option<std::time::SystemTime>>(4) {
        let micros = t
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_micros()).unwrap_or(u64::MAX));
        u.insert(
            "blockedtimestamp".into(),
            json!(crate::entity_json::iso8601(micros)),
        );
    }
    u.insert(
        "blockexpiry".into(),
        match r.get::<_, Option<i64>>(1) {
            None => json!("infinite"),
            Some(t) => json!(crate::entity_json::iso8601(t.cast_unsigned())),
        },
    );
    if r.get::<_, Option<Vec<String>>>(0)
        .is_some_and(|p| p.iter().any(|x| x == "createaccount"))
    {
        u.insert("blocknocreate".into(), json!(true));
    }
    Ok(Some(u))
}

/// Farm-wide blocks are set and listed at the farm base, where the caller's `block` is
/// the primary tenant's (09 §2.3).
fn at_farm(ctx: &Ctx) -> Result<(), ApiError> {
    if crate::tenant::at_farm(&ctx.app, &ctx.tenant) {
        Ok(())
    } else {
        Err(ApiError::new(
            "ts-farm-base",
            "Farm-wide blocks are set and listed only at the farm base.",
        ))
    }
}

/// The target of a farm-wide block. Only addresses: a farm account's block waits on farm
/// accounts (0028 §2, §4).
fn farm_target(target: &str) -> Result<Range, ApiError> {
    Range::parse(target).map_err(|e| match e {
        RangeError::TooWide => too_wide(),
        RangeError::NotAnAddress => ApiError::new(
            "ts-globalblock-address-only",
            "Only an IP address or a range can be blocked farm-wide.",
        ),
    })
}

/// `action=globalblock` (0028 §4, §11): a farm-wide block on an address or a range, or
/// with `unblock` its lifting. A row in `private`, no record, as a tenant's own is.
pub async fn globalblock(ctx: &mut Ctx) -> Result<ApiResponse, ApiError> {
    ctx.caller.check_csrf(&ctx.app, &ctx.params)?;
    at_farm(ctx)?;
    ctx.caller.require("block")?;
    let farm = triplespace_accounts::ip_block::FARM;
    let target = ctx.params.required("target")?.to_string();
    let not_blocked = || {
        ApiError::new(
            "globalblocking-notblocked",
            "The IP address or range you specified is not globally blocked.",
        )
    };
    if ctx.params.flag("unblock") {
        if let Some(id) = target.strip_prefix('#') {
            let n: i64 = id.parse().map_err(|_| ApiError::bad_value("target", id))?;
            if !triplespace_accounts::ip_block::lift_id(ctx.db(), farm, n).await? {
                return Err(not_blocked());
            }
            return Ok(ApiResponse::ok(
                json!({"globalblock": {"id": n, "unblocked": ""}}),
            ));
        }
        let range = farm_target(&target)?;
        if !triplespace_accounts::ip_block::lift(ctx.db(), farm, &range).await? {
            return Err(not_blocked());
        }
        return Ok(ApiResponse::ok(json!({"globalblock": {
            "user": triplespace_accounts::ip_block::shown(&range.sql()),
            "unblocked": "",
        }})));
    }
    let range = farm_target(&target)?;
    let by = ctx
        .caller
        .identity
        .actor_key
        .clone()
        .ok_or_else(|| ApiError::permission_denied("block"))?;
    let expiry_text = ctx.params.get("expiry").unwrap_or("infinite").to_string();
    let expires = super::moderation::expiry(&expiry_text)?;
    let reason = ctx.params.get("reason").unwrap_or_default().to_string();
    let anononly = ctx.params.flag("anononly");
    let removes = ["edit", "createpage", "createaccount"].map(String::from);
    let id = triplespace_accounts::ip_block::set(
        ctx.db(),
        farm,
        &range,
        Some(&removes),
        &by,
        &reason,
        expires.map(|t| t.0),
        ctx.params.flag("modify"),
        anononly,
    )
    .await?
    .ok_or_else(|| {
        ApiError::new(
            "globalblocking-block-alreadyblocked",
            "The IP address or range you specified is already globally blocked.",
        )
    })?;
    let mut out = json!({"globalblock": {
        "user": triplespace_accounts::ip_block::shown(&range.sql()),
        "blocked": "",
        "id": id,
        "expiry": match expires {
            None => "infinite".to_string(),
            Some(Timestamp(t)) => triplespace_projections::feed::iso8601(t),
        },
    }});
    if anononly {
        out["globalblock"]["anononly"] = json!("");
    }
    Ok(ApiResponse::ok(out))
}

/// `list=globalblocks` (0028 §11): the farm-wide blocks in force, newest first, at the
/// farm base. `bgip` gives those whose range holds an address or range, for holders of
/// `block`, as `bkip` does.
pub async fn global_list(
    ctx: &Ctx,
    query: &mut serde_json::Map<String, serde_json::Value>,
) -> Result<(), ApiError> {
    ctx.caller.require("read")?;
    at_farm(ctx)?;
    let holding = match ctx.params.get("bgip") {
        Some(ip) => {
            ctx.caller.require("block")?;
            Some(asked_range("bgip", ip)?)
        }
        None => None,
    };
    let limit = ctx.params.get("bglimit").map_or(10, |l| {
        if l == "max" {
            500
        } else {
            l.parse::<usize>().unwrap_or(10).clamp(1, 500)
        }
    });
    let mut rows = addresses(ctx, true, holding.as_ref()).await?;
    rows.truncate(limit);
    query.insert("globalblocks".into(), Value::Array(rows));
    Ok(())
}
