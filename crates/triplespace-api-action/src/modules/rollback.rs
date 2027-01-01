//! `action=rollback` (compat `#mod-rollback`; 18 §2.3; 09 §6.7), in MediaWiki's shape:
//! `title` or `pageid`, `user`, `summary`, `markbot`, `tags`, `watchlist`, with a token of
//! type `rollback`. It undoes every consecutive edit the latest actor made to a document
//! page or a local entity, restoring the state the previous other actor left, as one unit
//! of work tagged `mw-rollback` (`triplespace_api_ingest::rollback`).
//!
//! **Who may** (0117 §3): a holder of `rollback` who may also `edit` the target, both
//! checked along the target's ACL chain, so a protected page is rolled back only by
//! someone its protection admits.
//!
//! **Refusals** are MediaWiki's where it has one: `alreadyrolled` when the latest revision
//! is not `user`'s (someone edited or rolled back first, or the page changed while the
//! rollback ran), `onlyauthor` when `user` wrote every revision, `notvisiblerev` when the
//! revision to go back to is hidden, whoever asks (0126 A67), `missingtitle` and
//! `nosuchuser`. Triplespace's own: `ts-rollback-thread` for a thread, whose posts have no
//! inverse (0117 §2), and `ts-rollback-nostate` where the earlier state cannot be put back.
//!
//! `markbot`, for a holder of `bot`, makes the rollback a bot edit, and the activity view
//! then makes the edits it undid bot edits too, as MediaWiki does.
//!
//! A name hidden from the caller (09 §6.3) is not named in an error, and one hidden from
//! anyone is not written into the default summary, which the log keeps for every reader
//! (0117 A6). The author hidden on a revision is named in neither, whoever asks (A8).
//!
//! implements 0117 §3
//! implements 0117 §4 (A1)

use serde_json::{Map, Value, json};
use triplespace_api_ingest::rollback::{
    Rollback, RollbackError, Subject, TAG, goes_back_to, rollback,
};

use crate::activity::actor_key_of;
use crate::api::Ctx;
use crate::edit::now_micros;
use crate::modules::moderation;
use crate::pages::{self, Site};
use crate::response::{ApiError, ApiResponse};

/// Who may see a name (09 §6.3): the caller, for what only the caller is answered, or
/// everyone, for the summary the log keeps, which any reader is shown.
#[derive(Clone, Copy)]
enum Shown {
    ToCaller,
    ToEveryone,
}

/// What an answer says in place of a name its reader may not see.
const HIDDEN_USER: &str = "a hidden user";

/// A name to show for an actor key: the account's, or the key where it has none; `None`
/// where the name is hidden from whoever it is `shown` to (09 §6.3; 0117 A6), so that
/// neither the name nor the key that leads to the account is written. Failing to decide
/// hides it.
async fn name_of(ctx: &Ctx, key: &str, shown: Shown) -> Result<Option<String>, ApiError> {
    let Ok(viewer) = ctx.viewer().await else {
        return Ok(None);
    };
    let keys = [key.to_string()];
    let actors = match shown {
        Shown::ToCaller => viewer.actors(ctx.db(), &keys).await,
        Shown::ToEveryone => viewer.actors_for_every_reader(ctx.db(), &keys).await,
    };
    Ok(actors.ok().and_then(|a| {
        let a = a.get(key)?;
        Some(a.name().or(a.key())?.to_string())
    }))
}

/// MediaWiki's default summary (`revertpage`, and `revertpage-nouser` where the name of
/// the author reverted is hidden), in the content language's English. An author restored
/// to whose name is hidden is not named (0117 A6).
fn default_summary(from: Option<&str>, to: Option<&str>) -> String {
    let by = from.map_or_else(
        || HIDDEN_USER.to_string(),
        |from| format!("[[Special:Contributions/{from}|{from}]] ([[User talk:{from}|talk]])"),
    );
    match to {
        Some(to) => format!("Reverted edits by {by} to last revision by [[User:{to}|{to}]]"),
        None => format!("Reverted edits by {by} to the last revision by another user"),
    }
}

/// `action=rollback`.
#[allow(clippy::too_many_lines)]
pub async fn run(ctx: &mut Ctx) -> Result<ApiResponse, ApiError> {
    ctx.caller
        .check_token(&ctx.app, &ctx.params, "rollback")
        .or_else(|e| {
            // A CSRF token is accepted too: the site's own form holds one, and the two
            // are bound to the same session.
            if e.code == "badtoken" {
                ctx.caller.check_csrf(&ctx.app, &ctx.params)
            } else {
                Err(e)
            }
        })?;
    ctx.caller.require_somewhere("rollback")?;
    ctx.caller.require_somewhere("edit")?;
    let site = Site::load(ctx).await?;
    let tenant = ctx.tenant.slug.clone();
    if let Some(w) = ctx.params.get("watchlist")
        && !matches!(w, "watch" | "unwatch" | "preferences" | "nochange")
    {
        return Err(ApiError::bad_value("watchlist", w));
    }
    let user = ctx.params.required("user")?.to_string();
    let from = actor_key_of(ctx, &user).await?.ok_or_else(|| {
        ApiError::new(
            "nosuchuser",
            format!("There is no user by the name \"{user}\"."),
        )
    })?;
    let actor = ctx
        .caller
        .identity
        .actor_key
        .clone()
        .ok_or_else(|| ApiError::permission_denied("rollback"))?;
    let at = scatter_actors::Timestamp(now_micros());
    let who = ctx.caller.effective.clone();
    let missing = || {
        ApiError::new(
            "missingtitle",
            "The page you specified doesn't exist.".to_string(),
        )
    };

    // The subject: an entity named by its title, or a document page.
    let mut out = Map::new();
    let entity = match ctx.params.get("title") {
        Some(name) if ctx.params.get("pageid").is_none() => pages::entity_of_title(&site, name),
        _ => None,
    };
    let (subject, page_id) = if let Some(id) = entity {
        let held = pages::held(ctx, id.as_str(), None).await?;
        super::write::enforce(ctx, &id, &held, "edit").await?;
        super::write::enforce(ctx, &id, &held, "rollback").await?;
        out.insert(
            "title".into(),
            json!(ctx.params.get("title").unwrap_or_default()),
        );
        out.insert("id".into(), json!(id.as_str()));
        (Subject::Entity(id.as_str().to_string()), None)
    } else {
        let page = if let Some(id) = ctx.params.get("pageid") {
            let n: u64 = id.parse().map_err(|_| ApiError::bad_value("pageid", id))?;
            pages::by_id(ctx.db(), &tenant, &pages::Hidden::NONE, n)
                .await?
                .ok_or_else(|| ApiError::says("nosuchpageid", "apierror-nosuchpageid", &[&n]))?
        } else {
            let name = ctx.params.required("title")?;
            let t = pages::resolve_title(&site, name)
                .ok_or_else(|| ApiError::new("invalidtitle", format!("Bad title \"{name}\".")))?;
            pages::by_title(ctx.db(), &tenant, &pages::Hidden::NONE, &t)
                .await?
                .ok_or_else(missing)?
        };
        let prefixed = site.prefixed(page.ns, &page.title);
        let scope = if who.scoped.is_empty() {
            Vec::new()
        } else {
            triplespace_projections::acl_read::title_scope(
                ctx.db(),
                &tenant,
                page.ns,
                &page.title,
                Some(page.page_id),
            )
            .await
            .map_err(ApiError::internal)?
        };
        let chain = triplespace_projections::acl_read::page_chain(ctx.db(), &tenant, page.page_id)
            .await
            .map_err(ApiError::internal)?;
        // A page absent for the caller is missing, not restricted: a rollback creates
        // nothing, so there is no title to refuse. Named by its ID it is the answer for an
        // ID with no page, so that the IDs of hidden pages cannot be told from unused
        // ones (09 §5.3).
        let by_id = ctx.params.get("pageid").is_some();
        moderation::enforce("edit", &who, &scope, &chain, at, &prefixed).map_err(|e| {
            if e.code != "ts-restricted-title" {
                e
            } else if by_id {
                ApiError::new(
                    "nosuchpageid",
                    format!("There is no page with ID {}.", page.page_id),
                )
            } else {
                missing()
            }
        })?;
        moderation::enforce("rollback", &who, &scope, &chain, at, &prefixed)?;
        if page.ns == scatter_titles::INTERFACE && !who.holds_on("editinterface", &scope) {
            return Err(ApiError::permission_denied("editinterface"));
        }
        out.insert("title".into(), json!(prefixed));
        out.insert("pageid".into(), json!(page.page_id));
        (Subject::Page(page.page_id), Some(page.page_id))
    };

    let from_name = name_of(ctx, &from, Shown::ToCaller)
        .await?
        .unwrap_or_else(|| HIDDEN_USER.to_string());
    let mut tags = crate::edit::tags(ctx)?;
    if ctx.params.flag("markbot") && ctx.caller.effective.holds("bot") {
        tags.push("bot".into());
    }
    let given = ctx
        .params
        .get("summary")
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let from_keys = std::slice::from_ref(&from);
    // The default summary names the author restored to, who is known only once the history
    // is read: ahead of the rollback, which refuses where it finds another under its lock.
    let mut names = None;
    let summary = if let Some(s) = &given {
        s.clone()
    } else {
        names = goes_back_to(ctx.db(), &tenant, &subject, from_keys)
            .await
            .map_err(ApiError::internal)?;
        let to = match names.as_ref().and_then(|r| r.actor.as_deref()) {
            Some(k) => name_of(ctx, k, Shown::ToEveryone).await?,
            None => None,
        };
        let from_public = name_of(ctx, &from, Shown::ToEveryone).await?;
        default_summary(from_public.as_deref(), to.as_deref())
    };
    let registry = ctx.registry().await?;
    let done = rollback(
        ctx.app.store(),
        ctx.app.pipeline(),
        &Rollback {
            tenant: &tenant,
            actor: &actor,
            subject,
            from: from_keys,
            attestation: None,
            summary: Some(&summary),
            names,
            tags,
        },
        registry,
        now_micros(),
    )
    .await;
    let done = match done {
        Ok(d) => d,
        Err(RollbackError::Missing) => return Err(missing()),
        Err(RollbackError::AlreadyRolled { current, revid }) => {
            let by = match current {
                Some(k) => name_of(ctx, &k, Shown::ToCaller).await?,
                None => None,
            };
            // Of a hidden author no more is said, not even that it is another than the
            // one named, who it may be.
            let why = match by {
                Some(by) => format!(
                    "the latest revision is by {by}; someone else has edited or rolled back already."
                ),
                None => format!("the latest revision is by {HIDDEN_USER}."),
            };
            return Err(ApiError::new(
                "alreadyrolled",
                format!("Cannot roll back the last edit by {from_name}: {why}"),
            )
            .with("currentrevid", json!(revid)));
        }
        Err(RollbackError::Conflict) => {
            return Err(ApiError::new(
                "alreadyrolled",
                format!(
                    "Cannot roll back the last edit by {from_name}: the page changed while the rollback ran."
                ),
            ));
        }
        Err(RollbackError::OnlyAuthor) => {
            return Err(ApiError::new(
                "onlyauthor",
                format!(
                    "Cannot roll back: {from_name} is the only author, so there is no earlier revision by anyone else."
                ),
            ));
        }
        Err(RollbackError::Thread) => {
            return Err(ApiError::new(
                "ts-rollback-thread",
                "A thread cannot be rolled back: a post has no earlier state to return to. Hide the post instead.",
            ));
        }
        Err(RollbackError::Hidden) => {
            return Err(ApiError::new(
                "notvisiblerev",
                "The last revision by a different user has been deleted.",
            ));
        }
        Err(RollbackError::Taken(taken)) => {
            return Err(super::sitelinks::refusal(ctx, &taken).await?);
        }
        Err(RollbackError::NoState(why)) => {
            return Err(ApiError::new(
                "ts-rollback-nostate",
                format!("Cannot roll back: {why}."),
            ));
        }
        Err(e @ RollbackError::ViewShort(_)) => {
            return Err(ApiError::new(
                "failed-save",
                format!("Cannot roll back: {e}."),
            ));
        }
        Err(RollbackError::Store(e)) => return Err(ApiError::new("failed-save", e.to_string())),
    };
    if done.records == 0 {
        ctx.unchanged("The content is already as the rollback would leave it.");
    }
    out.insert("summary".into(), json!(summary));
    out.insert("revid".into(), json!(done.revid.unwrap_or(0)));
    out.insert("old_revid".into(), json!(done.old_revid.unwrap_or(0)));
    out.insert("last_revid".into(), json!(done.last_revid.unwrap_or(0)));
    out.insert("records".into(), json!(done.records));
    debug_assert!(TAG.starts_with("mw-"));
    if let Some(p) = page_id {
        if let Some(target) = crate::watching::target_of_page(ctx, p).await?
            && crate::watching::after_write(ctx, &actor, &target, crate::watching::Auto::Edit)
                .await?
        {
            out.insert(
                "watched".into(),
                if ctx.formatversion == 2 {
                    json!(true)
                } else {
                    json!("")
                },
            );
        }
        ctx.subjects.push(crate::http_cache::Subject::Page(p));
    }
    Ok(ApiResponse::ok(json!({"rollback": Value::Object(out)})))
}
