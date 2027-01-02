//! The moderation modules (0023 §8; 18 §2.3; 09 §6): `action=delete`, `action=undelete`,
//! `action=protect` and `action=revisiondelete`, each an ACL record written through the one
//! writer ([`triplespace_api_ingest::acl`]).
//!
//! A target has one ACL, so each module merges into it: deleting a protected page adds a
//! moderation `read` restriction beside its protection, undeleting takes that restriction
//! away and retires the ACL only when nothing is left, and protecting a deleted page keeps
//! it deleted. Hiding merges the parts already hidden with those named.
//!
//! - **`action=delete`**: `title` or `pageid`, `reason`, `deletetalk`, which takes the talk
//!   page of a page or an entity with it. Document pages, threads and local entities by
//!   title (`Q5`, `Property:P3`); a mirrored entity is its provider's to moderate
//!   (`ts-not-supported`).
//! - **`action=undelete`**: `title`, `reason`, and `pageid` (ours) to choose among several
//!   deleted pages that had the title, which is otherwise `ts-ambiguous-undelete`, listing
//!   their IDs, or to name without a title a talk page that has none. A talk page comes
//!   back whole, whether its own deletion or its subject's took it. `timestamps` or
//!   `revisions` name the revisions to restore (partial undeletion, 09 §4.3), of a page or
//!   an entity: the others stay hidden under `record` ACLs to the deletion group, written in
//!   the same transaction before the target's ACL is retired, and the `delete/restore`
//!   event lists them as `kept`. An entity's latest revision is not kept back (0023 A32).
//!   A title a new page or a reservation has taken meanwhile is `ts-title-taken`.
//! - **`action=protect`**: `title` or `pageid`, `protections` (`edit=autoconfirmed|move=sysop`,
//!   `read={group}` for a confidential restriction, `{action}=all` to lift one), `expiry`
//!   (one, or one per protection), `reason`, and `tstalk` (`1` or `0`), which takes the
//!   subject's talk page and its threads under a confidential restriction (09 §4.4). `cascade` is `ts-no-cascade`. A title with no
//!   page takes `create={group}` and `read={group}` only, and reserves the title under a
//!   new page ID (09 §4.8): a `create` there takes the ID, and is refused with
//!   `ts-restricted-title` to anyone the ACL does not admit. `read` on a deleted page is
//!   `ts-deleted`, and `create` on an existing one MediaWiki's `create-titleexists`.
//! - **`action=revisiondelete`**: `type=revision` (`archive` too) with revision `ids`, or
//!   `type=logging` with log IDs (`deletelogentry`; the event is `delete/event`, and a hidden
//!   content part is MediaWiki's `actionhidden`); `hide` and `show` (`content|comment|user`),
//!   `suppress` (`yes|no|nochange`), `reason`. For the revisions of document pages and
//!   thread posts, whose text is the `text` part, and of entities, whose change set is the
//!   `content` part. `oldimage` and `filearchive` wait on files.
//!
//! An ACL written to the target between a module's reading it and its writing is not
//! written over (0126 A67): a revision's parts are merged again with it, and any other act
//! is `editconflict`.
//!
//! The deletion and suppression groups are the tenant's `moderation.delete_group` and
//! `moderation.suppress_group`.
//!
//! `enforce` is how a write is checked against the ACLs along its target's chain
//! ([`scatter_actors::acl::check`]), with the refusals MediaWiki gives.

use scatter_actors::Timestamp;
use scatter_actors::acl::{Acl, Denied, READ, ReadKind, ReservedTitle, Restriction, Target};
use scatter_actors::evaluate::Effective;
use scatter_projection::Backend as _;
use serde_json::{Value, json};
use triplespace_api_ingest::acl::{AclWrite, AclWriteError, Over, current_to_write, lock, write};
use triplespace_projections::PgCx;
use triplespace_projections::queries::{self, activity::TargetRevision};

use crate::api::Ctx;
use crate::edit::now_micros;
use crate::pages::{self, Page, Site};
use crate::response::{ApiError, ApiResponse};
use scatter_wikibase_ids::TriplespaceId as _;

/// The tenant's deletion and suppression groups.
pub(crate) async fn groups(ctx: &Ctx) -> Result<(String, String), ApiError> {
    let (s, _) = triplespace_accounts::settings::load(ctx.db(), Some(&ctx.tenant.slug)).await?;
    let get = |k: &str, d: &str| {
        s.value(k)
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_else(|| d.to_string())
    };
    Ok((
        get("moderation.delete_group", "sysop"),
        get("moderation.suppress_group", "suppress"),
    ))
}

fn refused(e: AclWriteError) -> ApiError {
    match e {
        AclWriteError::Denied(right) => ApiError::permission_denied(right),
        AclWriteError::LockedOut(g) => {
            ApiError::says("ts-locked-out", "ts-apierror-locked-out", &[&g])
        }
        AclWriteError::Invalid(m) => {
            ApiError::says("badvalue", "ts-apierror-invalid-restriction", &[&m])
        }
        AclWriteError::Policy(m) => ApiError::says("ts-policy", "ts-apierror-policy", &[&m]),
        AclWriteError::NothingToRetire(t) => {
            ApiError::says("cantundelete", "ts-apierror-not-restricted", &[&t])
        }
        AclWriteError::Changed(t) => {
            ApiError::says("editconflict", "ts-apierror-restrictions-changed", &[&t])
        }
        AclWriteError::TitleTaken => {
            ApiError::says("editconflict", "ts-apierror-title-taken-meanwhile", &[])
        }
        AclWriteError::Store(m) => ApiError::internal(m),
    }
}

/// What an ACL made from the one [`current`] read is written over: that one, so that a
/// restriction written since is not lifted unseen (0126 A67).
pub(crate) fn over(read: Option<&Acl>) -> Over {
    Over::Read(read.cloned().map(Box::new))
}

/// The namespaces and sets enclosing a target, for a caller whose rights some scoped group
/// grants (09 §3.4); nothing for anyone else, whose rights hold everywhere or nowhere.
/// A record's are its page's; a free title's, its namespace's and its ancestors' sets.
pub(crate) async fn enclosing(
    ctx: &Ctx,
    target: &Target,
    reserve: Option<&ReservedTitle>,
) -> Result<Vec<Target>, ApiError> {
    let who = &ctx.caller.effective;
    let tenant = &ctx.tenant.slug;
    let out = match reserve {
        Some(_) if who.scoped.is_empty() => Ok(Vec::new()),
        Some(r) => {
            triplespace_projections::acl_read::title_scope(
                ctx.db(),
                tenant,
                i32::try_from(r.namespace).unwrap_or_default(),
                &r.title,
                None,
            )
            .await
        }
        None => triplespace_api_ingest::acl::enclosing(ctx.db(), tenant, who, target).await,
    };
    out.map_err(ApiError::internal)
}

/// `ts-restricted-title`: a title held by a restriction the editor does not satisfy,
/// whether a reservation or a confidential page, which the refusal does not tell apart
/// (09 §4.8, §5.3).
pub(crate) fn restricted_title(title: &str) -> ApiError {
    ApiError::says(
        "ts-restricted-title",
        "ts-apierror-restricted-title",
        &[&title],
    )
}

/// MediaWiki's refusal for an action an ACL restricts: `protectednamespace` for a
/// namespace, `protectedpage` otherwise, `permissiondenied` for a right not held.
pub(crate) fn denied(e: &Denied) -> ApiError {
    match e {
        Denied::Permission(p) => ApiError::permission_denied(p),
        Denied::Restricted { target, .. } | Denied::Nobody { target, .. }
            if target.starts_with("acl:namespace:") =>
        {
            ApiError::says(
                "protectednamespace",
                "ts-apierror-protectednamespace",
                &[&e],
            )
        }
        _ => ApiError::says("protectedpage", "ts-apierror-protectedpage", &[&e]),
    }
}

/// Checks `permission` against a chain at `at`: a chain whose `read` the actor does not
/// satisfy refuses as a restricted title (an absent target is not named), then the
/// permission's own restrictions refuse with [`denied`].
pub(crate) fn enforce(
    permission: &str,
    who: &Effective,
    scope: &[Target],
    chain: &[Acl],
    at: Timestamp,
    title: &str,
) -> Result<(), ApiError> {
    use scatter_actors::acl::{ReadDecision, check_on, read_decision};
    match read_decision(who, chain, at) {
        ReadDecision::Readable => {}
        ReadDecision::Absent => return Err(restricted_title(title)),
        ReadDecision::Removed { .. } => return Err(ApiError::permission_denied("read")),
    }
    check_on(permission, who, scope, chain, at).map_err(|e| denied(&e))
}

/// The target's current ACL.
pub(crate) async fn current(ctx: &Ctx, target: &Target) -> Result<Option<Acl>, ApiError> {
    Ok(triplespace_projections::acl_read::current(
        ctx.db(),
        &ctx.tenant.slug,
        std::slice::from_ref(target),
    )
    .await
    .map_err(ApiError::internal)?
    .pop())
}

/// Takes the locks the ACL of `target` is written under and then joins the request's batch:
/// the record that opens a batch dates the unit of work (03 §2.1), so what the ACL rests on
/// is held before it (03 §9.10).
pub(crate) async fn lock_and_join(
    ctx: &Ctx,
    cx: &mut PgCx,
    target: &Target,
) -> Result<Option<u64>, ApiError> {
    lock(ctx.app.store(), cx, &ctx.tenant.slug, target)
        .await
        .map_err(ApiError::internal)?;
    crate::batch::join(ctx, cx).await
}

/// Writes one ACL in its own unit of work and returns the record's log ID and its
/// target, which for a reservation names the page ID reserved. Where `acl` was made from
/// the target's current one, `written_over` is that one ([`over`]), and another by the
/// time of the write is `editconflict`.
pub(crate) async fn save(
    ctx: &Ctx,
    target: Target,
    acl: Option<Acl>,
    written_over: Over,
    reason: &str,
    suppress_group: &str,
    reserve: Option<ReservedTitle>,
) -> Result<(Option<u64>, Target), ApiError> {
    let actor = ctx
        .caller
        .identity
        .actor_key
        .clone()
        .ok_or_else(|| ApiError::permission_denied("delete"))?;
    let enclosing = enclosing(ctx, &target, reserve.as_ref()).await?;
    let store = ctx.app.store();
    let mut cx = store.begin().await.map_err(ApiError::internal)?;
    // A reservation is written as the ACL of a page, whose ID it has yet to take.
    let written_to = match &reserve {
        Some(_) => Target::Page(0),
        None => target.clone(),
    };
    let job = match lock_and_join(ctx, &mut cx, &written_to).await {
        Ok(j) => j,
        Err(e) => {
            let _ = store.rollback(cx).await;
            return Err(e);
        }
    };
    let out = write(
        store,
        ctx.app.pipeline(),
        &mut cx,
        &ctx.tenant.slug,
        &actor,
        &ctx.caller.effective,
        AclWrite {
            target,
            acl,
            over: written_over,
            reason: reason.to_string(),
            suppress_group: suppress_group.to_string(),
            reserve,
            enclosing,
            job,
        },
        now_micros(),
    )
    .await;
    match out {
        Ok(record) => {
            store.commit(cx).await.map_err(ApiError::internal)?;
            let h = record.header();
            let target = Target::parse(h.key.as_deref().unwrap_or_default())
                .map_err(|e| ApiError::internal(e.to_string()))?;
            Ok((h.logid, target))
        }
        Err(e) => {
            let _ = store.rollback(cx).await;
            Err(refused(e))
        }
    }
}

/// What a moderation module may do with a page: whether the caller may know it exists,
/// and whether the module's own permission passes the ACLs on its chain.
enum Admit {
    /// The caller may act.
    Yes,
    /// A confidential restriction the caller does not satisfy makes the page absent for
    /// it: the module answers as it would for a page that does not exist (09 §5.3).
    Absent,
}

/// Admits `permission` on a page: absent when a confidential restriction on its chain
/// refuses the caller; otherwise the permission is checked against the chain as an edit
/// is (09 §4.4), and refused with [`denied`]. A deleted page is not absent: undeleting
/// and protecting it are what its deletion group does (0056 A18).
async fn admit(ctx: &Ctx, page_id: u64, permission: &str) -> Result<Admit, ApiError> {
    use scatter_actors::acl::{ReadDecision, check_on, read_decision};
    let chain = triplespace_projections::acl_read::page_chain(ctx.db(), &ctx.tenant.slug, page_id)
        .await
        .map_err(ApiError::internal)?;
    let at = Timestamp(now_micros());
    let who = &ctx.caller.effective;
    if read_decision(who, &chain, at) == ReadDecision::Absent {
        return Ok(Admit::Absent);
    }
    let scope = enclosing(ctx, &Target::Page(page_id), None).await?;
    check_on(permission, who, &scope, &chain, at).map_err(|e| denied(&e))?;
    Ok(Admit::Yes)
}

/// [`admit`] for an entity: its chain (09 §4.4), with the graph serving it when it is
/// held. `Absent` for an entity under a confidential restriction the caller does not
/// satisfy, or a deleted one outside its group, so that a request names only what the
/// caller could read (09 §5.3).
async fn admit_entity(ctx: &Ctx, id: &str, permission: &str) -> Result<Admit, ApiError> {
    use scatter_actors::acl::{ReadDecision, check_on};
    let current = crate::edit::current(ctx, &crate::modules::entities::parse_id(id)?).await?;
    // An entity no graph holds does not exist, as a title with no page.
    let Some(current) = current else {
        return Ok(Admit::Absent);
    };
    let chain = triplespace_projections::acl_read::entity_chain(
        ctx.db(),
        &ctx.tenant.slug,
        id,
        &crate::pages::Held::of(&current),
    )
    .await
    .map_err(ApiError::internal)?;
    let at = Timestamp(now_micros());
    let who = &ctx.caller.effective;
    if scatter_actors::read_decision(who, &chain, at) != ReadDecision::Readable {
        return Ok(Admit::Absent);
    }
    let scope = if who.scoped.is_empty() {
        Vec::new()
    } else {
        triplespace_projections::acl_read::entity_scope(ctx.db(), &ctx.tenant.slug, id)
            .await
            .map_err(ApiError::internal)?
    };
    check_on(permission, who, &scope, &chain, at).map_err(|e| denied(&e))?;
    Ok(Admit::Yes)
}

/// The entity a `title` names, when it names one the tenant holds and the caller may
/// read; `None` for a title that is not an entity's. A local entity only: a mirrored one
/// is the provider's to moderate (09 §5.6), `ts-not-supported`.
fn entity_of(site: &Site, title: &str) -> Result<Option<String>, ApiError> {
    let Some(id) = pages::entity_of_title(site, title) else {
        return Ok(None);
    };
    if id.form() == scatter_wikibase_ids::IdForm::Foreign {
        return Err(ApiError::says(
            "ts-not-supported",
            "ts-apierror-mirrored-not-moderated",
            &[],
        ));
    }
    Ok(Some(id.as_str().to_string()))
}

/// The page a request names by `title` or `pageid`, not deleted, admitted for
/// `permission` ([`admit`]); a page absent for the caller is missing.
async fn admitted_page(ctx: &Ctx, site: &Site, permission: &str) -> Result<Page, ApiError> {
    let page = page_of(ctx, site).await?;
    match admit(ctx, page.page_id, permission).await? {
        Admit::Yes => Ok(page),
        Admit::Absent => Err(missing_page(ctx)),
    }
}

/// The refusal for a page that does not exist, as the request named it.
fn missing_page(ctx: &Ctx) -> ApiError {
    match ctx.params.get("pageid") {
        Some(n) => ApiError::says("nosuchpageid", "apierror-nosuchpageid", &[&n]),
        None => ApiError::says("missingtitle", "apierror-missingtitle", &[]),
    }
}

/// The page a request names by `title` or `pageid`, not deleted.
async fn page_of(ctx: &Ctx, site: &Site) -> Result<Page, ApiError> {
    let tenant = ctx.tenant.slug.clone();
    if let Some(id) = ctx.params.get("pageid") {
        let n: u64 = id.parse().map_err(|_| ApiError::bad_value("pageid", id))?;
        return pages::by_id(ctx.db(), &tenant, &pages::Hidden::NONE, n)
            .await?
            .ok_or_else(|| ApiError::says("nosuchpageid", "apierror-nosuchpageid", &[&n]));
    }
    let name = ctx.params.required("title")?;
    if pages::names_entity(site, name) {
        return Err(ApiError::says(
            "ts-not-supported",
            "ts-apierror-entity-pages-not-moderated",
            &[],
        ));
    }
    let t = pages::resolve_title(site, name).ok_or_else(|| ApiError::bad_title(name))?;
    pages::by_title(ctx.db(), &tenant, &pages::Hidden::NONE, &t)
        .await?
        .ok_or_else(|| ApiError::says("missingtitle", "apierror-missingtitle", &[]))
}

/// `action=delete`.
pub async fn delete(ctx: &mut Ctx) -> Result<ApiResponse, ApiError> {
    ctx.caller.check_csrf(&ctx.app, &ctx.params)?;
    ctx.caller.require_somewhere("delete")?;
    let site = Site::load(ctx).await?;
    let (target, title) = match ctx.params.get("title") {
        Some(t) if entity_of(&site, t)?.is_some() => {
            let id = entity_of(&site, t)?.unwrap_or_default();
            match admit_entity(ctx, &id, "delete").await? {
                Admit::Yes => {}
                Admit::Absent => return Err(missing_page(ctx)),
            }
            // A deleted entity is missing already (09 §6.2); deleting it twice is as
            // MediaWiki's deleting a missing page.
            if current(ctx, &Target::Entity(id.clone()))
                .await?
                .is_some_and(|a| a.read_kind == Some(ReadKind::Moderation))
            {
                return Err(missing_page(ctx));
            }
            (Target::Entity(id), t.to_string())
        }
        _ => {
            let page = admitted_page(ctx, &site, "delete").await?;
            (
                Target::Page(page.page_id),
                site.prefixed(page.ns, &page.title),
            )
        }
    };
    let (delete_group, suppress_group) = groups(ctx).await?;
    let reason = ctx.params.get("reason").unwrap_or_default().to_string();
    let existing = current(ctx, &target).await?;
    let read = over(existing.as_ref());
    let mut acl = existing
        .unwrap_or_else(|| Acl::read(target.clone(), ReadKind::Moderation, &delete_group, None));
    // A confidential page keeps its group beside the deletion group, so that the deleted
    // page is seen by members of both and stays absent for everyone else (09 §5.2).
    if acl.read_kind == Some(ReadKind::Confidential) {
        acl.confidential = acl.restrictions.remove(READ);
        acl.confidential_talk = acl.talk;
    }
    acl.restrictions
        .insert(READ.into(), Restriction::to_group(&delete_group, None));
    acl.read_kind = Some(ReadKind::Moderation);
    acl.talk = ctx.params.flag("deletetalk") && takes_talk(ctx, &target).await?;
    let (logid, _) = save(ctx, target, Some(acl), read, &reason, &suppress_group, None).await?;
    Ok(ApiResponse::ok(json!({"delete": {
        "title": title,
        "reason": reason,
        "logid": logid,
    }})))
}

/// Whether a deletion with `deletetalk` takes the talk page of the target, a page or an
/// entity: the talk page is a target of the deletion too, so `delete` is checked on its
/// chain as on its subject's (09 §4.4, §5.5). A talk page the caller may not read does not
/// exist for it and is left as it is, as a page with no talk page is; one whose ACL keeps
/// `delete` from the caller refuses the request.
async fn takes_talk(ctx: &Ctx, target: &Target) -> Result<bool, ApiError> {
    use scatter_actors::acl::{ReadDecision, check_on, read_decision};
    use triplespace_projections::acl_read::{entity_page, listing_chain, listing_scope};
    // A talk page is kept under its subject's page ID, which an entity has too.
    let page = match target {
        Target::Page(page) => Some(*page),
        Target::Entity(id) => entity_page(ctx.db(), &ctx.tenant.slug, id)
            .await
            .map_err(ApiError::internal)?,
        _ => None,
    };
    let Some(page) = page else {
        return Ok(false);
    };
    let listed = scatter_threads::Target::Page(page);
    let chain = listing_chain(ctx.db(), &ctx.tenant.slug, &listed)
        .await
        .map_err(ApiError::internal)?;
    let at = Timestamp(now_micros());
    let who = &ctx.caller.effective;
    if read_decision(who, &chain, at) == ReadDecision::Absent {
        return Ok(false);
    }
    let scope = if who.scoped.is_empty() {
        Vec::new()
    } else {
        listing_scope(ctx.db(), &ctx.tenant.slug, &listed)
            .await
            .map_err(ApiError::internal)?
    };
    check_on("delete", who, &scope, &chain, at).map_err(|e| denied(&e))?;
    Ok(true)
}

/// The deleted page an undeletion names: by `title`, with `pageid` to choose where several
/// had it; or by `pageid` alone, which is the way to a talk page that has no title, its
/// page having been erased (09 §6.2). Its title is given as its row has it, where it has one.
///
/// A deleted page that is confidential to a group the caller is outside is not one of its
/// deleted pages to undelete, list or count (09 §5.3).
async fn deleted_page(ctx: &Ctx, site: &Site) -> Result<(u64, Option<(i32, String)>), ApiError> {
    let tenant = &ctx.tenant.slug;
    let asked = match ctx.params.get("pageid") {
        Some(p) => Some(
            p.parse::<u64>()
                .map_err(|_| ApiError::bad_value("pageid", p))?,
        ),
        None => None,
    };
    let (ids, title) = if let (None, Some(n)) = (ctx.params.get("title"), asked) {
        let named = queries::pages::named(ctx.db(), tenant, n).await?;
        let deleted = match &named {
            Some(page) => page.deleted,
            None => queries::threads::untitled_deleted(ctx.db(), tenant, n).await?,
        };
        let title = named.map(|p| (p.ns, p.title));
        (deleted.then_some(n).into_iter().collect(), title)
    } else {
        let name = ctx.params.required("title")?;
        let t = pages::resolve_title(site, name).ok_or_else(|| ApiError::bad_title(name))?;
        let ids = queries::pages::deleted_ids(ctx.db(), tenant, &t).await?;
        (ids, Some((t.namespace(), t.text().to_string())))
    };
    let mut seen = Vec::with_capacity(ids.len());
    for id in ids {
        if matches!(admit(ctx, id, "undelete").await?, Admit::Yes) {
            seen.push(id);
        }
    }
    let page_id = match (asked, seen.as_slice()) {
        (Some(n), ids) if ids.contains(&n) => n,
        (Some(n), _) => {
            return Err(ApiError::says(
                "cantundelete",
                "ts-apierror-not-deleted-page",
                &[&n],
            ));
        }
        (None, []) => return Err(no_deleted_revisions()),
        (None, [one]) => *one,
        // Several deleted pages may have had the title; which one is the caller's to say.
        (None, many) => {
            return Err(ApiError::says(
                "ts-ambiguous-undelete",
                "ts-apierror-ambiguous-undelete",
                &[&many.len()],
            )
            .with("pageids", json!(many)));
        }
    };
    Ok((page_id, title))
}

/// A target's ACL once its deletion is lifted, or `None` where nothing is left of it:
/// undeleting a confidential target restores its confidential restriction (09 §5.2), with
/// the talk page under it where the restriction took it (`talk`, kept in the ACL's
/// `confidential_talk` while deleted).
fn undeleted(mut acl: Acl) -> Option<Acl> {
    acl.restrictions.remove(READ);
    acl.read_kind = None;
    acl.talk = false;
    if let Some(c) = acl.confidential.take() {
        acl.restrictions.insert(READ.into(), c);
        acl.read_kind = Some(ReadKind::Confidential);
        acl.talk = std::mem::take(&mut acl.confidential_talk);
    }
    (!acl.restrictions.is_empty()).then_some(acl)
}

/// An ACL that an undeletion writes: its target, what it is to be, and the one it is made
/// from and written over.
struct Lift {
    target: Target,
    acl: Option<Acl>,
    over: Over,
}

/// What lifts the deletion of a page: its own ACL without it, and for a talk page that the
/// deletion of its subject took, the subject's ACL with the talk page let go (09 §6.2).
/// The subject stays deleted, and a confidential restriction that it keeps goes on reaching
/// the talk page where it did. The right was asked on the talk page, which is all that
/// comes back.
///
/// A subject that is confidential to a group the caller is outside cannot be written to
/// by it, and is not named: nothing is deleted there for the caller.
async fn lifts(ctx: &Ctx, page: u64) -> Result<Vec<Lift>, ApiError> {
    let mut out = Vec::new();
    let subject = triplespace_projections::acl_read::talk_subject(ctx.db(), &ctx.tenant.slug, page)
        .await
        .map_err(ApiError::internal)?;
    if let Some(target) = subject
        && let Some(mut acl) = current(ctx, &target).await?
        && acl.talk
        && acl.read_kind == Some(ReadKind::Moderation)
    {
        let who = &ctx.caller.effective;
        if scatter_actors::acl::check_lock_out_change(Some(&acl), Some(&acl), who).is_err() {
            return Err(no_deleted_revisions());
        }
        let over = over(Some(&acl));
        acl.talk = false;
        out.push(Lift {
            target,
            acl: Some(acl),
            over,
        });
    }
    let target = Target::Page(page);
    let own = current(ctx, &target).await?;
    // A talk page with no deletion of its own keeps what else restricts it.
    if out.is_empty()
        || own
            .as_ref()
            .is_some_and(|a| a.read_kind == Some(ReadKind::Moderation))
    {
        let over = over(own.as_ref());
        out.push(Lift {
            target,
            acl: own.and_then(undeleted),
            over,
        });
    }
    Ok(out)
}

/// `action=undelete`.
pub async fn undelete(ctx: &mut Ctx) -> Result<ApiResponse, ApiError> {
    ctx.caller.check_csrf(&ctx.app, &ctx.params)?;
    ctx.caller.require_somewhere("undelete")?;
    let site = Site::load(ctx).await?;
    if let Some(name) = ctx.params.get("title").map(str::to_string)
        && let Some(id) = entity_of(&site, &name)?
    {
        return undelete_entity(ctx, &id, &name).await;
    }
    let tenant = ctx.tenant.slug.clone();
    let (page_id, title) = deleted_page(ctx, &site).await?;
    // A page or a reservation that has taken the title since.
    if let Some((ns, t)) = &title
        && queries::pages::live_id_recorded(ctx.db(), &tenant, *ns, t)
            .await?
            .is_some()
    {
        return Err(title_taken());
    }
    let (delete_group, suppress_group) = groups(ctx).await?;
    let reason = ctx.params.get("reason").unwrap_or_default().to_string();
    let lifts = lifts(ctx, page_id).await?;
    // Partial undeletion (09 §4.3): the revisions named by `timestamps` or `revisions`
    // come back; every other revision of the page stays hidden under a `record` ACL to
    // the deletion group, written before the page ACL is retired so that the restore
    // event can list what stays. With neither, every revision comes back.
    all_listed(ctx, "pages").await?;
    let talk = queries::threads::talk_target(ctx.db(), &tenant, page_id)
        .await?
        .is_some_and(|(_, about)| about != page_id.to_string());
    let revisions = if talk {
        queries::activity::talk_revisions(ctx.db(), &tenant, page_id).await?
    } else {
        queries::activity::page_revisions(ctx.db(), &tenant, page_id).await?
    };
    let kept = kept_back(ctx, &revisions)?;
    // A talk page's revisions are its threads', which other talk pages may list and which
    // are hidden one by one: it comes back whole, were every thread gone from it (16 §6.1).
    if talk && !kept.is_empty() {
        return Err(ApiError::says(
            "cantundelete",
            "ts-apierror-undelete-talk-whole",
            &[],
        ));
    }
    let restored = revisions.len() - kept.len();
    if restored == 0 && !talk {
        return Err(none_named());
    }
    restore(
        ctx,
        &Target::Page(page_id),
        lifts,
        &kept,
        &reason,
        (&delete_group, &suppress_group),
    )
    .await?;
    ctx.subjects.push(crate::http_cache::Subject::Page(page_id));
    let mut out = json!({
        "pageid": page_id,
        "revisions": restored,
        "fileversions": 0,
        "reason": reason,
        "ts-kept": kept.iter().map(|r| r.revid).collect::<Vec<_>>(),
    });
    if let Some((ns, t)) = title {
        out["title"] = json!(site.prefixed(ns, &t));
    }
    Ok(ApiResponse::ok(json!({"undelete": out})))
}

/// The refusal of an undeletion whose title is another's by now.
fn title_taken() -> ApiError {
    ApiError::says("ts-title-taken", "ts-apierror-title-taken", &[])
}

/// Writes an undeletion of `target` in one transaction: a `record` ACL that hides each of
/// `kept` whole, then `lifts`, which are what lifts the deletion ([`lifts`]). Each carries
/// the job of the batch the request names, and is written with the rights the person has on
/// the target. A revision's ACL is made from the one it has, read under the
/// partition's lock: what is hidden of it stays hidden for the group it names, so that a
/// suppression is not undone by the deletion group's (0023 A31), and one hidden whole is
/// left alone.
async fn restore(
    ctx: &Ctx,
    target: &Target,
    lifts: Vec<Lift>,
    kept: &[&TargetRevision],
    reason: &str,
    (delete_group, suppress_group): (&str, &str),
) -> Result<(), ApiError> {
    let actor = ctx
        .caller
        .identity
        .actor_key
        .clone()
        .ok_or_else(|| ApiError::permission_denied("undelete"))?;
    let enclosing = enclosing(ctx, target, None).await?;
    let tenant = &ctx.tenant.slug;
    let store = ctx.app.store();
    let pipeline = ctx.app.pipeline();
    let mut cx = store.begin().await.map_err(ApiError::internal)?;
    let job = match lock_and_join(ctx, &mut cx, target).await {
        Ok(j) => j,
        Err(e) => {
            let _ = store.rollback(cx).await;
            return Err(e);
        }
    };
    let mut writes: Vec<AclWrite> = Vec::with_capacity(kept.len() + lifts.len());
    for r in kept {
        let record = Target::Record {
            partition: r.partition,
            offset: r.offset,
        };
        // The part a page's or a post's text is, or an entity change set's content.
        let content_part = if r.source == "pages" {
            "text"
        } else {
            "content"
        };
        let standing = match current_to_write(store, &mut cx, tenant, &record).await {
            Ok(a) => a.filter(|a| a.restrictions.contains_key(READ)),
            Err(e) => {
                let _ = store.rollback(cx).await;
                return Err(ApiError::internal(e));
            }
        };
        let whole = [content_part, "comment", "attestation"];
        let hides = |a: &Acl, p: &str| a.parts.is_empty() || a.parts.iter().any(|x| x == p);
        if standing
            .as_ref()
            .is_some_and(|a| whole.iter().all(|p| hides(a, p)))
        {
            continue;
        }
        let mut a = standing
            .unwrap_or_else(|| Acl::read(record.clone(), ReadKind::Moderation, delete_group, None));
        for p in whole {
            if !a.parts.iter().any(|x| x == p) {
                a.parts.push(p.to_string());
            }
        }
        writes.push(AclWrite {
            target: record,
            acl: Some(a),
            over: Over::Any,
            reason: reason.to_string(),
            suppress_group: suppress_group.to_string(),
            reserve: None,
            enclosing: enclosing.clone(),
            job,
        });
    }
    writes.extend(lifts.into_iter().map(|l| AclWrite {
        target: l.target,
        acl: l.acl,
        over: l.over,
        reason: reason.to_string(),
        suppress_group: suppress_group.to_string(),
        reserve: None,
        enclosing: enclosing.clone(),
        job,
    }));
    for w in writes {
        if let Err(e) = write(
            store,
            pipeline,
            &mut cx,
            tenant,
            &actor,
            &ctx.caller.effective,
            w,
            now_micros(),
        )
        .await
        {
            let _ = store.rollback(cx).await;
            return Err(match e {
                AclWriteError::TitleTaken => title_taken(),
                e => refused(e),
            });
        }
    }
    store.commit(cx).await.map_err(ApiError::internal)
}

/// Composes what a graph holds uncomposed where the undeletion names revisions, before the
/// target's are listed: one that is not composed yet is in no list, so it would come back
/// though nobody named it.
async fn all_listed(ctx: &Ctx, graph: &str) -> Result<(), ApiError> {
    if ctx.params.get("revisions").is_none() && ctx.params.get("timestamps").is_none() {
        return Ok(());
    }
    triplespace_api_ingest::composition::caught_up(
        ctx.app.store(),
        ctx.app.pipeline(),
        ctx.db(),
        &ctx.tenant.slug,
        &[graph],
    )
    .await
    .map_err(ApiError::internal)
}

/// The revisions an undeletion keeps back (09 §4.3): those that neither `timestamps` nor
/// `revisions` names, and none where neither is given. An undeletion that names no revision
/// of the target restores nothing and is refused.
fn kept_back<'r>(
    ctx: &Ctx,
    revisions: &'r [TargetRevision],
) -> Result<Vec<&'r TargetRevision>, ApiError> {
    let Some(restore) = partial_undelete(ctx, revisions)? else {
        return Ok(Vec::new());
    };
    let kept: Vec<&TargetRevision> = revisions
        .iter()
        .filter(|r| !restore.contains(&r.revid))
        .collect();
    if kept.len() == revisions.len() {
        return Err(none_named());
    }
    Ok(kept)
}

fn none_named() -> ApiError {
    ApiError::says("cantundelete", "apierror-cantundelete", &[])
}

/// The revisions `timestamps` or `revisions` name among a target's, or `None` when neither
/// is given and the whole of it comes back. A timestamp names every revision in its
/// second, as `basetimestamp` does (`editpage`).
fn partial_undelete(ctx: &Ctx, revisions: &[TargetRevision]) -> Result<Option<Vec<u64>>, ApiError> {
    let mut named: Vec<u64> = Vec::new();
    let mut any = false;
    if let Some(r) = ctx.params.get("revisions") {
        any = true;
        for s in r.split('|').filter(|s| !s.is_empty()) {
            named.push(s.parse().map_err(|_| ApiError::bad_value("revisions", s))?);
        }
    }
    if let Some(ts) = ctx.params.get("timestamps") {
        any = true;
        for s in ts.split('|').filter(|s| !s.is_empty()) {
            let at = triplespace_projections::feed::parse_timestamp(s)
                .ok_or_else(|| ApiError::bad_value("timestamps", s))?;
            let second = at / 1_000_000;
            named.extend(
                revisions
                    .iter()
                    .filter(|r| r.time / 1_000_000 == second)
                    .map(|r| r.revid),
            );
        }
    }
    Ok(any.then_some(named))
}

fn no_deleted_revisions() -> ApiError {
    ApiError::says("cantundelete", "apierror-cantundelete", &[])
}

/// `action=undelete` on an entity: an entity has one page and one ID, so there is nothing
/// to choose among and no title to have been taken. Those who read in the deletion's group
/// undelete, its members and those of a group that includes it; anyone else finds nothing
/// deleted (09 §4.3, §5.3; 0023 A31). Of its own revisions some may be kept back, as a
/// page's may, but not the latest: what an entity says is the state its latest revision
/// left, which every read of it answers with (0023 A32).
async fn undelete_entity(ctx: &Ctx, id: &str, title: &str) -> Result<ApiResponse, ApiError> {
    let target = Target::Entity(id.to_string());
    let existing = current(ctx, &target).await?;
    let deleted = existing
        .as_ref()
        .is_some_and(|a| a.read_kind == Some(ReadKind::Moderation));
    // The read test admits the deletion group to its own deletion (`Removed` is not
    // `Absent`); `admit_entity` would call a deleted entity absent, so the test is made
    // here from the chain.
    let chain =
        triplespace_projections::acl_read::held_entity_chain(ctx.db(), &ctx.tenant.slug, id)
            .await
            .map_err(ApiError::internal)?;
    let at = Timestamp(now_micros());
    let who = &ctx.caller.effective;
    let none = no_deleted_revisions;
    match scatter_actors::read_decision(who, &chain, at) {
        scatter_actors::ReadDecision::Absent => return Err(none()),
        scatter_actors::ReadDecision::Removed { .. } | scatter_actors::ReadDecision::Readable => {}
    }
    if !deleted {
        return Err(none());
    }
    let scope = if who.scoped.is_empty() {
        Vec::new()
    } else {
        triplespace_projections::acl_read::entity_scope(ctx.db(), &ctx.tenant.slug, id)
            .await
            .map_err(ApiError::internal)?
    };
    // The deletion restricts `read` to its group, which the undeleter must read in; the
    // chain test is against the rest of the chain. Its credential need not reach what is
    // hidden: undeleting shows it nothing (0126 A72).
    if !existing
        .as_ref()
        .and_then(|a| a.restrictions.get(READ))
        .and_then(|r| r.group.as_deref())
        .is_some_and(|g| who.reads_in(g))
    {
        return Err(none());
    }
    scatter_actors::acl::check_on(
        "undelete",
        who,
        &scope,
        chain.iter().filter(|a| a.target != target),
        at,
    )
    .map_err(|e| denied(&e))?;
    all_listed(ctx, "local").await?;
    let revisions = queries::activity::entity_revisions(ctx.db(), &ctx.tenant.slug, id).await?;
    let kept = kept_back(ctx, &revisions)?;
    if let (Some(latest), Some(last)) = (revisions.last(), kept.last())
        && latest.revid == last.revid
    {
        return Err(ApiError::says(
            "cantundelete",
            "ts-apierror-undelete-latest",
            &[&latest.revid],
        ));
    }
    let (delete_group, suppress_group) = groups(ctx).await?;
    let reason = ctx.params.get("reason").unwrap_or_default().to_string();
    let lift = Lift {
        target: target.clone(),
        over: over(existing.as_ref()),
        acl: existing.and_then(undeleted),
    };
    restore(
        ctx,
        &target,
        vec![lift],
        &kept,
        &reason,
        (&delete_group, &suppress_group),
    )
    .await?;
    Ok(ApiResponse::ok(json!({"undelete": {
        "title": title,
        "revisions": revisions.len() - kept.len(),
        "fileversions": 0,
        "reason": reason,
        "ts-kept": kept.iter().map(|r| r.revid).collect::<Vec<_>>(),
    }})))
}

/// An expiry: `infinite` and its synonyms are none; a time; or, as MediaWiki's forms
/// take it, a span from now (`1 week`, `3 days`, `2 hours`, `6 months`, `1 year`).
///
/// # Errors
///
/// `invalidexpiry` for anything else.
pub fn expiry(text: &str) -> Result<Option<Timestamp>, ApiError> {
    match text.trim() {
        "" | "infinite" | "indefinite" | "infinity" | "never" => Ok(None),
        t => triplespace_projections::feed::parse_timestamp(t)
            .or_else(|| relative_expiry(t))
            .map(|us| Some(Timestamp(us)))
            .ok_or_else(|| ApiError::says("invalidexpiry", "apierror-invalidexpiry", &[&t])),
    }
}

/// `N unit[s]` from now, in microseconds; months are 30 days and years 365.
fn relative_expiry(text: &str) -> Option<u64> {
    let (n, unit) = text.split_once(char::is_whitespace)?;
    let n: u64 = n.trim().parse().ok()?;
    let unit = unit.trim().to_ascii_lowercase();
    let unit = unit.strip_suffix('s').unwrap_or(&unit);
    let seconds: u64 = match unit {
        "second" | "sec" => 1,
        "minute" | "min" => 60,
        "hour" => 3_600,
        "day" => 86_400,
        "week" => 7 * 86_400,
        "month" => 30 * 86_400,
        "year" => 365 * 86_400,
        _ => return None,
    };
    now_micros().checked_add(n.checked_mul(seconds)?.checked_mul(1_000_000)?)
}

/// What `action=protect` acts on: a page, or a title with no page, reserved or not yet.
enum Protected {
    Page(Page),
    Entity(String),
    Title {
        ns: i32,
        title: String,
        reserved: Option<u64>,
    },
}

/// The page or free title a protection names.
async fn protected_of(ctx: &Ctx, site: &Site) -> Result<Protected, ApiError> {
    if ctx.params.get("pageid").is_some() {
        return admitted_page(ctx, site, "protect")
            .await
            .map(Protected::Page);
    }
    let name = ctx.params.required("title")?;
    if let Some(id) = entity_of(site, name)? {
        return match admit_entity(ctx, &id, "protect").await? {
            Admit::Yes => Ok(Protected::Entity(id)),
            Admit::Absent => Err(restricted_title(name)),
        };
    }
    let t = pages::resolve_title(site, name).ok_or_else(|| ApiError::bad_title(name))?;
    let tenant = ctx.tenant.slug.clone();
    if let Some(p) = pages::by_title(ctx.db(), &tenant, &pages::Hidden::NONE, &t).await? {
        // A title held by a page the caller may not read is refused as a reserved title
        // is, which tells the caller only that something holds it (09 §5.3, §4.8).
        return match admit(ctx, p.page_id, "protect").await? {
            Admit::Yes => Ok(Protected::Page(p)),
            Admit::Absent => Err(restricted_title(&site.prefixed(p.ns, &p.title))),
        };
    }
    if !site.holds_pages(t.namespace()) {
        return Err(ApiError::says(
            "ts-not-supported",
            "ts-apierror-reserve-documents-only",
            &[],
        ));
    }
    let reserved =
        triplespace_projections::acl_read::reservation(ctx.db(), &tenant, t.namespace(), t.text())
            .await
            .map_err(ApiError::internal)?;
    if let Some(id) = reserved
        && matches!(admit(ctx, id, "protect").await?, Admit::Absent)
    {
        return Err(restricted_title(&site.prefixed(t.namespace(), t.text())));
    }
    // A free title is inside its namespace, its ancestors and their sets (09 §4.4): a
    // reservation is written there, so the chain a page created at the title would answer
    // to is the one `protect` answers to, and a title under a page the caller may not
    // read is a restricted title for it (09 §5.5).
    if reserved.is_none() {
        use scatter_actors::acl::{check_on, read_decision};
        let chain = triplespace_projections::acl_read::title_chain(
            ctx.db(),
            &tenant,
            t.namespace(),
            t.text(),
            None,
        )
        .await
        .map_err(ApiError::internal)?;
        let at = Timestamp(now_micros());
        let who = &ctx.caller.effective;
        if read_decision(who, &chain, at) != scatter_actors::ReadDecision::Readable {
            return Err(restricted_title(&site.prefixed(t.namespace(), t.text())));
        }
        let scope = if who.scoped.is_empty() {
            Vec::new()
        } else {
            triplespace_projections::acl_read::title_scope(
                ctx.db(),
                &tenant,
                t.namespace(),
                t.text(),
                None,
            )
            .await
            .map_err(ApiError::internal)?
        };
        check_on("protect", who, &scope, &chain, at).map_err(|e| denied(&e))?;
    }
    Ok(Protected::Title {
        ns: t.namespace(),
        title: t.text().to_string(),
        reserved,
    })
}

/// `action=protect`.
#[allow(clippy::too_many_lines)]
pub async fn protect(ctx: &mut Ctx) -> Result<ApiResponse, ApiError> {
    ctx.caller.check_csrf(&ctx.app, &ctx.params)?;
    ctx.caller.require_somewhere("protect")?;
    if ctx.params.flag("cascade") {
        return Err(ApiError::says(
            "ts-no-cascade",
            "ts-apierror-no-cascade",
            &[],
        ));
    }
    let site = Site::load(ctx).await?;
    let protected = protected_of(ctx, &site).await?;
    let (_, suppress_group) = groups(ctx).await?;
    let reason = ctx.params.get("reason").unwrap_or_default().to_string();
    let protections: Vec<(String, String)> = ctx
        .params
        .required("protections")?
        .split('|')
        .filter(|p| !p.is_empty())
        .map(|p| match p.split_once('=') {
            Some((a, g)) => Ok((a.trim().to_string(), g.trim().to_string())),
            None => Err(ApiError::says(
                "invalidprotection",
                "apierror-protect-invalidaction",
                &[&p],
            )),
        })
        .collect::<Result<_, _>>()?;
    let expiries: Vec<&str> = ctx
        .params
        .get("expiry")
        .unwrap_or("infinite")
        .split('|')
        .collect();
    if expiries.len() != 1 && expiries.len() != protections.len() {
        return Err(ApiError::says(
            "toofewexpiries",
            "apierror-toofewexpiries",
            &[&expiries.len(), &protections.len()],
        ));
    }
    let (target, title, reserve) = match &protected {
        Protected::Page(p) => (Target::Page(p.page_id), site.prefixed(p.ns, &p.title), None),
        Protected::Entity(id) => (
            Target::Entity(id.clone()),
            ctx.params.get("title").unwrap_or_default().to_string(),
            None,
        ),
        Protected::Title {
            ns,
            title,
            reserved: Some(id),
        } => (Target::Page(*id), site.prefixed(*ns, title), None),
        Protected::Title {
            ns,
            title,
            reserved: None,
        } => (
            // The writer replaces the placeholder with the ID it reserves.
            Target::Page(0),
            site.prefixed(*ns, title),
            Some(ReservedTitle {
                namespace: i64::from(*ns),
                title: title.clone(),
            }),
        ),
    };
    let existing = match &reserve {
        Some(_) => None,
        None => current(ctx, &target).await?,
    };
    let exists = matches!(protected, Protected::Page(_) | Protected::Entity(_));
    let mut acl = existing
        .clone()
        .unwrap_or_else(|| Acl::protect(target.clone(), &[], "", None));
    let mut shown = Vec::new();
    let mut named = Vec::new();
    for (k, (action, group)) in protections.iter().enumerate() {
        let lift = group == "all" || group.is_empty();
        if !lift {
            named.push(group.clone());
        }
        // A title with no page takes `create` and `read` only, as MediaWiki's
        // create-protection takes `create` only; a page cannot be create-protected.
        let permission = match (action.as_str(), exists) {
            ("edit" | "move" | "read", true) | ("read", false) => action.as_str(),
            ("create", false) => "createpage",
            ("create", true) if lift => "createpage",
            ("create", true) => {
                return Err(ApiError::says(
                    "create-titleexists",
                    "apierror-create-titleexists",
                    &[],
                ));
            }
            ("edit" | "move", false) => {
                return Err(ApiError::says(
                    "missingtitle-createonly",
                    "apierror-missingtitle-createonly",
                    &[],
                ));
            }
            _ => {
                return Err(ApiError::says(
                    "protect-invalidaction",
                    "apierror-protect-invalidaction",
                    &[&action],
                ));
            }
        };
        let ex_text = expiries
            .get(k)
            .or_else(|| expiries.first())
            .copied()
            .unwrap_or("infinite");
        let ex = expiry(ex_text)?;
        if permission == READ && acl.read_kind == Some(ReadKind::Moderation) {
            return Err(ApiError::says(
                "ts-deleted",
                "ts-apierror-deleted-before-restricting",
                &[],
            ));
        }
        if lift {
            acl.restrictions.remove(permission);
            if permission == READ {
                acl.read_kind = None;
            }
        } else {
            acl.restrictions
                .insert(permission.to_string(), Restriction::to_group(group, ex));
            if permission == READ {
                acl.read_kind = Some(ReadKind::Confidential);
            }
        }
        shown.push(json!({action.as_str(): group, "expiry": if ex.is_none() { "infinite".to_string() } else { ex_text.to_string() }}));
    }
    // A group the tenant does not have is refused as `/acl` refuses it, before the writer
    // can answer `ts-locked-out` for a restriction to a group nobody is in.
    crate::acl_api::known_groups(ctx, &named).await?;
    // `tstalk`: a confidential restriction takes the subject's talk page and its threads
    // with it (09 §4.4; 0056 A24), while `read` is set. What a deletion took stays taken.
    match acl.read_kind {
        Some(ReadKind::Moderation) => {}
        Some(ReadKind::Confidential) if ctx.params.get("tstalk").is_none() => {}
        Some(ReadKind::Confidential) => acl.talk = ctx.params.flag("tstalk"),
        None => acl.talk = false,
    }
    let acl = (!acl.restrictions.is_empty()).then_some(acl);
    if acl.is_none() && existing.is_none() {
        // Nothing was protected and nothing is: there is nothing to write.
        ctx.unchanged("The page was not protected, and the request protects nothing.");
        return Ok(ApiResponse::ok(json!({"protect": {
            "title": title,
            "reason": reason,
            "protections": shown,
        }})));
    }
    let read = match &reserve {
        // The reservation's own record is new.
        Some(_) => Over::Any,
        None => over(existing.as_ref()),
    };
    let (_, written) = save(ctx, target, acl, read, &reason, &suppress_group, reserve).await?;
    let mut out = json!({"protect": {
        "title": title,
        "reason": reason,
        "protections": shown,
    }});
    // A title with no page names the page ID its reservation holds, which a `create`
    // there will take.
    if let (Protected::Title { .. }, Target::Page(id)) = (&protected, written) {
        out["protect"]["pageid"] = json!(id);
    }
    Ok(ApiResponse::ok(out))
}

/// The record a revision ID names: its partition and offset, and its graph.
async fn record_of(ctx: &Ctx, revid: u64) -> Result<Option<(u64, u64, String)>, ApiError> {
    let Some(row) = queries::activity::revisions(ctx.db(), &ctx.tenant.slug, revid)
        .await?
        .into_iter()
        .next()
    else {
        return Ok(None);
    };
    // A revision of a page or entity the caller may not read does not exist for it
    // (09 §5.3). A refusal of the action on its chain is the request's answer: it is not
    // set aside, and nothing is written for a target whose ACL keeps the right from the
    // caller (09 §4.4).
    let kind = row.target_kind;
    let target = row.target_id.clone();
    if kind == Some(triplespace_projections::feed::target_kind::PAGE)
        && let Some(page) = target.as_deref().and_then(|id| id.parse::<u64>().ok())
        && matches!(admit(ctx, page, "deleterevision").await?, Admit::Absent)
    {
        return Ok(None);
    }
    if kind == Some(triplespace_projections::feed::target_kind::ENTITY)
        && let Some(id) = target.as_deref()
        && matches!(
            admit_entity(ctx, id, "deleterevision").await?,
            Admit::Absent
        )
    {
        return Ok(None);
    }
    Ok(Some((row.partition, row.offset, row.source)))
}

/// The record a log ID names, for `type=logging`: a log event in any partition, which a
/// revision-deletion hides as `delete/event` (09 §4.3). An event about a page or entity
/// the caller may not read does not exist for it (09 §5.3), and so does one restricted to
/// a group the caller is outside (a `suppress/*` event).
async fn record_of_event(ctx: &Ctx, logid: u64) -> Result<Option<(u64, u64, String)>, ApiError> {
    let Some(row) = queries::activity::event(ctx.db(), &ctx.tenant.slug, logid).await? else {
        return Ok(None);
    };
    let kind = row.target_kind;
    let target = row.target_id.clone();
    if kind == Some(triplespace_projections::feed::target_kind::PAGE)
        && let Some(page) = target.as_deref().and_then(|id| id.parse::<u64>().ok())
        && matches!(admit(ctx, page, "deletelogentry").await?, Admit::Absent)
    {
        return Ok(None);
    }
    if kind == Some(triplespace_projections::feed::target_kind::ENTITY)
        && let Some(id) = target.as_deref()
        && matches!(
            admit_entity(ctx, id, "deletelogentry").await?,
            Admit::Absent
        )
    {
        return Ok(None);
    }
    if row.log_type.as_deref() == Some("suppress")
        && !ctx.caller.effective.holds("suppressrevision")
    {
        return Ok(None);
    }
    Ok(Some((row.partition, row.offset, row.source)))
}

/// How often `action=revisiondelete` merges the parts it hides with those hidden meanwhile
/// before it gives up with `editconflict`.
const MERGE_TRIES: u32 = 8;

/// `action=revisiondelete`.
#[allow(clippy::too_many_lines)]
pub async fn revisiondelete(ctx: &mut Ctx) -> Result<ApiResponse, ApiError> {
    ctx.caller.check_csrf(&ctx.app, &ctx.params)?;
    let kind = ctx.params.required("type")?.to_string();
    if !matches!(kind.as_str(), "revision" | "archive" | "logging") {
        // `oldimage` and `filearchive` wait on files (0039).
        return Err(ApiError::says(
            "ts-not-supported",
            "ts-apierror-revisiondelete-type",
            &[&kind],
        ));
    }
    let logging = kind == "logging";
    if logging {
        ctx.caller.require_somewhere("deletelogentry")?;
    }
    let names = |p: Option<&str>| -> Result<Vec<String>, ApiError> {
        p.unwrap_or_default()
            .split('|')
            .filter(|s| !s.is_empty())
            .map(|s| match s {
                "content" | "comment" | "user" => Ok(s.to_string()),
                other => Err(ApiError::bad_value("hide", other)),
            })
            .collect()
    };
    let hide = names(ctx.params.get("hide"))?;
    let show = names(ctx.params.get("show"))?;
    if hide.is_empty() && show.is_empty() {
        return Err(ApiError::says(
            "revdelete-nooversight",
            "apierror-revdel-paramneeded",
            &[],
        ));
    }
    if hide.iter().any(|h| show.contains(h)) {
        return Err(ApiError::says(
            "badparams",
            "apierror-revdel-mutuallyexclusive",
            &[],
        ));
    }
    let suppress = ctx.params.get("suppress").unwrap_or("nochange").to_string();
    let (delete_group, suppress_group) = groups(ctx).await?;
    let reason = ctx.params.get("reason").unwrap_or_default().to_string();
    let ids: Vec<u64> = ctx
        .params
        .required("ids")?
        .split('|')
        .map(|s| s.parse().map_err(|_| ApiError::bad_value("ids", s)))
        .collect::<Result<_, _>>()?;
    let mut items = Vec::new();
    // Whether any item's visibility was written.
    let mut wrote = false;
    'ids: for revid in ids {
        let found = if logging {
            record_of_event(ctx, revid).await?
        } else {
            record_of(ctx, revid).await?
        };
        let Some((partition, offset, source)) = found else {
            let code = if logging {
                "nosuchlogid"
            } else {
                "nosuchrevid"
            };
            items.push(json!({"id": revid, "status": "Fail", "errors": [{"code": code}]}));
            continue;
        };
        // The part a page's or a post's text is, or an entity change set's content.
        let content_part = if source == "pages" { "text" } else { "content" };
        let part = |n: &str| match n {
            "content" => content_part.to_string(),
            "comment" => "comment".to_string(),
            _ => "attestation".to_string(),
        };
        let target = Target::Record { partition, offset };
        let mut tries = 0;
        let (parts, group) = loop {
            let existing = current(ctx, &target).await?;
            let mut parts: Vec<String> = match &existing {
                Some(a) if a.parts.is_empty() => {
                    vec![content_part.into(), "comment".into(), "attestation".into()]
                }
                Some(a) => a.parts.clone(),
                None => Vec::new(),
            };
            for h in &hide {
                let p = part(h);
                if !parts.contains(&p) {
                    parts.push(p);
                }
            }
            parts.retain(|p| !show.iter().any(|s| part(s) == *p));
            parts.sort();
            let group = match suppress.as_str() {
                "yes" => suppress_group.clone(),
                "no" => delete_group.clone(),
                _ => existing
                    .as_ref()
                    .and_then(|a| a.restrictions.get(READ))
                    .and_then(|r| r.group.clone())
                    .unwrap_or_else(|| delete_group.clone()),
            };
            let acl = (!parts.is_empty()).then(|| {
                let mut a = Acl::read(target.clone(), ReadKind::Moderation, &group, None);
                a.parts.clone_from(&parts);
                a
            });
            if acl.is_none() && existing.is_none() {
                items.push(json!({"id": revid, "status": "Success"}));
                continue 'ids;
            }
            let read = over(existing.as_ref());
            match save(
                ctx,
                target.clone(),
                acl,
                read,
                &reason,
                &suppress_group,
                None,
            )
            .await
            {
                Ok(_) => break (parts, group),
                // Another part was hidden or shown since: the merge is made again with it,
                // so that both stand.
                Err(e) if e.code == "editconflict" && tries < MERGE_TRIES => tries += 1,
                Err(e) => return Err(e),
            }
        };
        wrote = true;
        let mut item = json!({"id": revid, "status": "Success"});
        for (flag, p) in [
            ("texthidden", content_part),
            ("commenthidden", "comment"),
            ("userhidden", "attestation"),
        ] {
            if parts.iter().any(|x| x == p) {
                item[flag] = Value::Bool(true);
            }
        }
        if group == suppress_group && !parts.is_empty() {
            item["suppressed"] = Value::Bool(true);
        }
        items.push(item);
    }
    // Every item found had nothing hidden and was asked to show: nothing to write.
    if !wrote && items.iter().any(|i| i["status"] == "Success") {
        ctx.unchanged("Nothing of these was hidden, and the request hides nothing.");
    }
    Ok(ApiResponse::ok(json!({"revisiondelete": {
        "status": "Success",
        "type": kind,
        "items": items,
    }})))
}
