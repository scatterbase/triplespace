//! `action=move` (18 §2.3; 10 §2.5): renames a document page. A move is one `move`
//! record on the page and, where the old title may hold `wikitext`, a `create` record for
//! a new redirect page at the old title, both in one transaction with one base check
//! against the page's latest record. The log event is the `move/move` (`move/move_redir` over a redirect) the `move` record
//! projects to, titled by the old title with the new one in its parameters.
//!
//! - `from` or `fromid`, `to`, `reason`, `tags`.
//! - `noredirect` leaves no redirect; needs `suppressredirect`. Where the old title cannot
//!   hold `wikitext` (a Table or Scope title, a Module's code page) no redirect is left
//!   either way, and the event says so.
//! - `movetalk` is accepted and does nothing: a talk page is attached to its subject by
//!   identifier, so its threads are already the new title's (0019 §2).
//! - `movesubpages` moves every subpage under the old title in the same transaction, each
//!   leaving its own redirect; needs `move-subpages`, and a namespace with subpages.
//!   A subpage the mover may not read stays where it is and is not named in the reply.
//!
//! **Which pages move.** A page whose model is a directly edited text model, to a title
//! in a namespace that allows that model (10 §1.4). An entity's, a thread's, a board's or
//! a talk page's title is not a page's to change: `immobilenamespace`, as MediaWiki
//! answers for a namespace that disallows moves.
//!
//! **ACLs at both ends** (09 §3.4, §4.8, §5.3). The source is checked as a moderation
//! module checks its page: a confidential page the caller may not read is missing, and
//! `move` and `edit` are tested against its chain and the scope of the caller's groups.
//! The destination is checked as a create is: a title another page holds is
//! `articleexists`, whether or not the caller may see that page; a title held by a
//! reservation or restriction the caller does not satisfy is `ts-restricted-title`; and
//! `createpage` and `edit` are tested against the title's chain and scope. A scoped group
//! therefore cannot carry a page out of its scope. MediaWiki's own gates hold as well:
//! `movefile` in the File namespace, `move-rootuserpages` for a user's root page,
//! `move-categorypages` for a category.
//!
//! **Moving over a redirect.** A title occupied by a redirect with one revision that
//! points at the page being moved is freed first: the redirect is deleted (a moderation
//! `read` ACL on its page ID, logged as `delete/delete` with the move's reason) in the
//! same transaction; needs `delete-redirect`. Any other occupant is `articleexists`.

use scatter_actors::acl::{Acl, READ, ReadKind, Restriction, Target};
use scatter_ingest::IngestError;
use scatter_ingest::store::{IngestStore as _, Sequence};
use scatter_ingest::write::{Attestation, RawRecord, Request, write_raw};
use scatter_log::cbor::Value as Cbor;
use scatter_pages::{PAYLOAD_PAGE, PageOp, validate};
use scatter_projection::Backend as _;
use scatter_titles::Namespaces;
use serde_json::{Value, json};
use triplespace_api_ingest::acl::{AclWrite, AclWriteError, write as write_acl};

use crate::api::Ctx;
use crate::edit::now_micros;
use crate::modules::moderation;
use crate::pages::{self, Page, Site};
use crate::response::{ApiError, ApiResponse};

/// MediaWiki's refusal for a title whose namespace disallows moves.
fn immobile(title: &str) -> ApiError {
    ApiError::new(
        "immobilenamespace",
        format!("The page \"{title}\" cannot be moved: its namespace does not allow it."),
    )
}

/// Whether a title may hold a `wikitext` page, so that a redirect may be left there
/// (10 §2.5): the model a new page there takes is `wikitext`, by the namespace's default
/// or by a title rule (a Module's, Table's, Query's or Scope's `/doc` page).
fn takes_redirect(namespaces: &Namespaces, ns: i32, title: &str) -> bool {
    namespaces
        .get(ns)
        .is_some_and(|n| n.default_model_for(title) == Some("wikitext"))
}

/// Whether a page of `model` may be moved: a directly edited text model, which excludes
/// entities, threads, boards and talk pages.
fn movable(namespaces: &Namespaces, ns: i32, model: &str) -> bool {
    let models = scatter_pages::ContentModels::embedded();
    models
        .get(model)
        .is_some_and(|m| m.direct_editing && m.implemented)
        && namespaces
            .get(ns)
            .is_some_and(|n| n.holds_pages(|_| true) && !n.is_entity_namespace())
}

/// One move to make: a page and where it goes.
struct Step {
    page: Page,
    ns: i32,
    title: String,
    /// The one-revision redirect at the destination to delete first, if any.
    displace: Option<u64>,
}

/// The occupant of a destination title, if any: `ts-restricted-title` when the caller may
/// not read it, else `articleexists`, unless it is a redirect
/// with one revision pointing at `page`, which the move may displace with
/// `delete-redirect` (10 §2.5).
async fn occupant(
    ctx: &Ctx,
    page: &Page,
    title: &pages::PageTitle,
    to: &str,
) -> Result<Option<u64>, ApiError> {
    use scatter_actors::acl::{ReadDecision, read_decision};
    let tenant = &ctx.tenant.slug;
    let Some(there) = pages::by_title(ctx.db(), tenant, &pages::Hidden::NONE, title).await? else {
        return Ok(None);
    };
    let exists = || {
        ApiError::new(
            "articleexists",
            format!(
                "A page of that name already exists, or the name you have chosen is not valid: \"{to}\"."
            ),
        )
    };
    // A page the caller may not read is not told apart from a reserved title (0051 A9;
    // 09 §4.8, §5.3): `articleexists` would say that a page is there.
    let chain = triplespace_projections::acl_read::page_chain(ctx.db(), tenant, there.page_id)
        .await
        .map_err(ApiError::internal)?;
    let at = scatter_actors::Timestamp(now_micros());
    if read_decision(&ctx.caller.effective, &chain, at) == ReadDecision::Absent {
        return Err(moderation::restricted_title(to));
    }
    if !there.is_redirect || there.revisions != 1 {
        return Err(exists());
    }
    let points_here =
        triplespace_projections::queries::pages::redirect(ctx.db(), tenant, there.page_id)
            .await?
            .is_some_and(|r| r.page_id == Some(page.page_id));
    if !points_here {
        return Err(exists());
    }
    if !ctx.caller.effective.holds("delete-redirect") {
        return Err(exists());
    }
    Ok(Some(there.page_id))
}

/// The subpages of a title, in a namespace with subpages: what `movesubpages` carries
/// along.
async fn subpages(ctx: &Ctx, ns: i32, title: &str) -> Result<Vec<Page>, ApiError> {
    let pattern = format!(
        "{}/%",
        title
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_")
    );
    let ids =
        triplespace_projections::queries::pages::ids_like(ctx.db(), &ctx.tenant.slug, ns, &pattern)
            .await?;
    let mut out = Vec::new();
    for id in ids {
        if let Some(p) = pages::by_id(ctx.db(), &ctx.tenant.slug, &pages::Hidden::NONE, id).await? {
            out.push(p);
        }
    }
    Ok(out)
}

/// Whether the caller may read a page: its chain's `read` admits them (09 §5.3).
async fn readable(ctx: &Ctx, page: &Page) -> Result<bool, ApiError> {
    use scatter_actors::acl::{ReadDecision, read_decision};
    let chain =
        triplespace_projections::acl_read::page_chain(ctx.db(), &ctx.tenant.slug, page.page_id)
            .await
            .map_err(ApiError::internal)?;
    let at = scatter_actors::Timestamp(now_micros());
    Ok(read_decision(&ctx.caller.effective, &chain, at) == ReadDecision::Readable)
}

/// Checks one move at both ends (module docs), and finds what it displaces.
#[allow(clippy::too_many_lines)]
async fn check(
    ctx: &Ctx,
    site: &Site,
    page: Page,
    ns: i32,
    title: String,
) -> Result<Step, ApiError> {
    use scatter_actors::acl::{ReadDecision, read_decision};
    let tenant = ctx.tenant.slug.clone();
    let who = &ctx.caller.effective;
    let at = scatter_actors::Timestamp(now_micros());
    // The source is missing when it is confidential to the caller (09 §5.3). This comes
    // before every other test: each of them answers differently for a page that exists,
    // and `immobilenamespace` names it.
    let source_chain =
        triplespace_projections::acl_read::page_chain(ctx.db(), &tenant, page.page_id)
            .await
            .map_err(ApiError::internal)?;
    if read_decision(who, &source_chain, at) == ReadDecision::Absent {
        return Err(moderation_missing(ctx));
    }
    let from = site.prefixed(page.ns, &page.title);
    let to = site.prefixed(ns, &title);
    if !movable(&site.namespaces, page.ns, &page.model) {
        return Err(immobile(&from));
    }
    let dest = site
        .namespaces
        .get(ns)
        .filter(|n| site.holds_pages(ns) && !n.is_entity_namespace())
        .ok_or_else(|| immobile(&to))?;
    if !dest.allows_model(&page.model) {
        return Err(ApiError::new(
            "ts-model-not-allowed",
            format!(
                "The {} namespace does not hold {} pages.",
                if dest.canonical.is_empty() {
                    "main"
                } else {
                    &dest.canonical
                },
                page.model
            ),
        ));
    }
    if page.ns == ns && page.title == title {
        return Err(ApiError::new("selfmove", "Cannot move a page to itself."));
    }

    // Then `move` and `edit` on the source.
    let source_scope = moderation::enclosing(ctx, &Target::Page(page.page_id), None).await?;
    let held = |permission: &str, scope: &[Target]| {
        if who.holds_on(permission, scope) {
            Ok(())
        } else {
            Err(ApiError::permission_denied(permission))
        }
    };
    held("move", &source_scope)?;
    held("edit", &source_scope)?;
    crate::external::no_registry_userpage(ctx, &[page.ns, ns]).await?;
    if page.ns == 6 || ns == 6 {
        held("movefile", &source_scope)?;
    }
    if page.ns == 2 && !page.title.contains('/') {
        held("move-rootuserpages", &source_scope)?;
    }
    if page.ns == 14 || ns == 14 {
        held("move-categorypages", &source_scope)?;
    }
    if page.ns == scatter_titles::INTERFACE || ns == scatter_titles::INTERFACE {
        held("editinterface", &source_scope)?;
    }
    moderation::enforce("move", who, &source_scope, &source_chain, at, &from)?;
    moderation::enforce("edit", who, &source_scope, &source_chain, at, &from)?;

    // The destination: taken, restricted, or open to a create.
    let dest = site
        .title(ns, &title)
        .ok_or_else(|| ApiError::new("invalidtitle", format!("Bad title \"{to}\".")))?;
    let displace = occupant(ctx, &page, &dest, &to).await?;
    let reserved = triplespace_projections::acl_read::reservation(ctx.db(), &tenant, ns, &title)
        .await
        .map_err(ApiError::internal)?;
    let dest_scope = if who.scoped.is_empty() {
        Vec::new()
    } else {
        triplespace_projections::acl_read::title_scope(ctx.db(), &tenant, ns, &title, None)
            .await
            .map_err(ApiError::internal)?
    };
    held("move", &dest_scope)?;
    held("createpage", &dest_scope)?;
    held("edit", &dest_scope)?;
    // A right the destination's namespace asks for is held where the destination is
    // (09 §3.4), as the source's is held where the source is.
    if ns == 6 {
        held("movefile", &dest_scope)?;
    }
    if ns == 14 {
        held("move-categorypages", &dest_scope)?;
    }
    if ns == scatter_titles::INTERFACE {
        held("editinterface", &dest_scope)?;
    }
    let dest_chain =
        triplespace_projections::acl_read::title_chain(ctx.db(), &tenant, ns, &title, reserved)
            .await
            .map_err(ApiError::internal)?;
    // A reservation the caller does not satisfy, or a confidential title, is restricted;
    // one the caller satisfies is still a title taken, since the reservation holds its
    // own page ID (09 §4.8).
    // `move` too: a namespace or an ancestor that keeps moves to a group keeps moves into
    // it to that group (09 §4.4).
    for permission in ["createpage", "edit", "move"] {
        moderation::enforce(permission, who, &dest_scope, &dest_chain, at, &to).map_err(|e| {
            if e.code == "permissiondenied" {
                e
            } else {
                moderation::restricted_title(&to)
            }
        })?;
    }
    if reserved.is_some() {
        return Err(moderation::restricted_title(&to));
    }
    let op = PageOp::Move {
        ns,
        title: title.clone(),
        redirect: None,
        displaced: None,
    };
    validate(&op, None).map_err(|e| ApiError::new("invalidtitle", e.to_string()))?;
    Ok(Step {
        page,
        ns,
        title,
        displace,
    })
}

/// The page ID of the redirect a move leaves, drawn under the lock its records are written
/// under (0035 §4, A20).
async fn redirect_id(
    store: &triplespace_api_ingest::PgIngest,
    cx: &mut triplespace_projections::PgCx,
    tenant: &str,
) -> Result<u64, IngestError> {
    if let Some(pages) = store.partition(cx, tenant, "pages").await? {
        store.lock_partition(cx, pages).await?;
    }
    store.next_id(cx, tenant, &Sequence::Page).await
}

/// The refusal for a source the caller may not know of.
fn moderation_missing(ctx: &Ctx) -> ApiError {
    match ctx.params.get("fromid") {
        Some(n) => ApiError::says("nosuchpageid", "apierror-nosuchpageid", &[&n]),
        None => ApiError::says("missingtitle", "apierror-missingtitle", &[]),
    }
}

/// `action=move`.
#[allow(clippy::too_many_lines)]
pub async fn run(ctx: &mut Ctx) -> Result<ApiResponse, ApiError> {
    ctx.caller.check_csrf(&ctx.app, &ctx.params)?;
    ctx.caller.require_somewhere("move")?;
    let site = Site::load(ctx).await?;
    let tenant = ctx.tenant.slug.clone();
    let v2 = ctx.formatversion == 2;
    let flag = || if v2 { json!(true) } else { json!("") };

    // The page, and where it goes.
    let page = if let Some(id) = ctx.params.get("fromid") {
        let n: u64 = id.parse().map_err(|_| ApiError::bad_value("fromid", id))?;
        pages::by_id(ctx.db(), &tenant, &pages::Hidden::NONE, n)
            .await?
            .ok_or_else(|| ApiError::says("nosuchpageid", "apierror-nosuchpageid", &[&n]))?
    } else {
        let name = ctx.params.required("from")?;
        if pages::names_entity(&site, name) {
            return Err(immobile(name));
        }
        let t = pages::resolve_title(&site, name)
            .ok_or_else(|| ApiError::new("invalidtitle", format!("Bad title \"{name}\".")))?;
        pages::by_title(ctx.db(), &tenant, &pages::Hidden::NONE, &t)
            .await?
            .ok_or_else(|| ApiError::says("missingtitle", "apierror-missingtitle", &[]))?
    };
    // A source the caller may not read is missing before anything else is said of the
    // request (09 §5.3): a missing or bad `to`, or a right the caller lacks, would
    // otherwise be answered for a page that exists and not for one that does not.
    {
        use scatter_actors::acl::{ReadDecision, read_decision};
        let chain = triplespace_projections::acl_read::page_chain(ctx.db(), &tenant, page.page_id)
            .await
            .map_err(ApiError::internal)?;
        let at = scatter_actors::Timestamp(now_micros());
        if read_decision(&ctx.caller.effective, &chain, at) == ReadDecision::Absent {
            return Err(moderation_missing(ctx));
        }
    }
    let to_name = ctx.params.required("to")?;
    if pages::names_entity(&site, to_name) {
        return Err(immobile(to_name));
    }
    let to = pages::resolve_title(&site, to_name)
        .ok_or_else(|| ApiError::new("invalidtitle", format!("Bad title \"{to_name}\".")))?;
    let noredirect = ctx.params.flag("noredirect");
    if noredirect && !ctx.caller.effective.holds("suppressredirect") {
        return Err(ApiError::permission_denied("suppressredirect"));
    }
    let from_prefixed = site.prefixed(page.ns, &page.title);
    let to_prefixed = site.prefixed(to.namespace(), to.text());
    let with_subpages = ctx.params.flag("movesubpages");
    if with_subpages && !ctx.caller.effective.holds("move-subpages") {
        return Err(ApiError::permission_denied("move-subpages"));
    }
    let reason = ctx.params.get("reason").unwrap_or_default().to_string();

    // Every move, checked before any is written.
    let (from_ns, from_title) = (page.ns, page.title.clone());
    let mut steps = vec![check(ctx, &site, page, to.namespace(), to.text().to_string()).await?];
    let mut skipped: Vec<Value> = Vec::new();
    if with_subpages && site.namespaces.get(from_ns).is_some_and(|n| n.subpages) {
        for sub in subpages(ctx, from_ns, &from_title).await? {
            // A subpage the mover may not read is absent for them (09 §5.3): it is
            // neither moved nor listed among the ones left behind, whose listing would
            // name its title.
            if !readable(ctx, &sub).await? {
                continue;
            }
            let rest = sub.title[from_title.len()..].to_string();
            let new_title = format!("{}{rest}", to.text());
            let old = site.prefixed(sub.ns, &sub.title);
            match check(ctx, &site, sub, to.namespace(), new_title).await {
                Ok(step) => steps.push(step),
                Err(e) => {
                    skipped.push(json!({"from": old, "error": {"code": e.code, "info": e.info}}));
                }
            }
        }
    }

    // The records, in one transaction: for each page the redirect's deletion where one is
    // displaced, the `move`, and the redirect's `create`.
    let actor = ctx
        .caller
        .identity
        .actor_key
        .clone()
        .ok_or_else(|| ApiError::permission_denied("move"))?;
    let (delete_group, suppress_group) = moderation::groups(ctx).await?;
    // What deleting a displaced redirect needs, read before the transaction: its scope,
    // and its ACL where it has one, which keeps its other restrictions (0023 §8).
    let mut displaced = Vec::new();
    for step in &steps {
        if let Some(id) = step.displace {
            let target = Target::Page(id);
            let existing = moderation::current(ctx, &target).await?;
            let read = moderation::over(existing.as_ref());
            let mut acl = existing.unwrap_or_else(|| {
                Acl::read(target.clone(), ReadKind::Moderation, &delete_group, None)
            });
            if acl.read_kind == Some(ReadKind::Confidential) {
                acl.confidential = acl.restrictions.remove(READ);
                acl.confidential_talk = acl.talk;
            }
            acl.restrictions
                .insert(READ.into(), Restriction::to_group(&delete_group, None));
            acl.read_kind = Some(ReadKind::Moderation);
            let enclosing = moderation::enclosing(ctx, &target, None).await?;
            displaced.push((id, acl, read, enclosing));
        }
    }
    // Refused before the unit of work opens (09 §7.6).
    let tags = crate::edit::tags(ctx)?;
    let store = ctx.app.store();
    let pipeline = ctx.app.pipeline();
    let mut cx = store.begin().await?;
    // Before anything is written, whichever page displaces a redirect, the locks of the
    // redirect's deletion: the tenant's `log` and then `pages`, the order of every write. An
    // erasure of a page's record takes the pages' before the tenant's epochs, which the
    // deletion moves, and a deletion of a page has the `log`'s when it comes to the page's
    // row (03 §9.10; 0126 A74, A80).
    let joined = match displaced.first() {
        Some((id, ..)) => moderation::lock_and_join(ctx, &mut cx, &Target::Page(*id)).await,
        None => crate::batch::join(ctx, &mut cx).await,
    };
    let batch = match joined {
        Ok(b) => b,
        Err(e) => {
            let _ = store.rollback(cx).await;
            return Err(e);
        }
    };
    let mut moved: Vec<Value> = Vec::new();
    let mut first_redirect: Option<u64> = None;
    let mut redirect_count = 0;
    for (i, step) in steps.iter().enumerate() {
        let now = now_micros();
        let old_prefixed = site.prefixed(step.page.ns, &step.page.title);
        let new_prefixed = site.prefixed(step.ns, &step.title);
        if let Some((id, acl, over, enclosing)) = step
            .displace
            .and_then(|id| displaced.iter().find(|(d, ..)| *d == id))
            .cloned()
        {
            let out = write_acl(
                store,
                pipeline,
                &mut cx,
                &tenant,
                &actor,
                // `occupant` has found it the page's own one-revision redirect and the
                // caller a holder of `delete-redirect`, which is the right this needs.
                &triplespace_api_ingest::acl::displacing(&ctx.caller.effective),
                AclWrite {
                    target: Target::Page(id),
                    acl: Some(acl),
                    over,
                    reason: format!("Moved over redirect: {old_prefixed} to {new_prefixed}"),
                    suppress_group: suppress_group.clone(),
                    reserve: None,
                    enclosing,
                    job: batch,
                },
                now,
            )
            .await;
            if let Err(e) = out {
                let _ = store.rollback(cx).await;
                let code = match e {
                    AclWriteError::Changed(_) => "editconflict",
                    _ => "failed-save",
                };
                return Err(ApiError::new(code, e.to_string()));
            }
        }
        let leaves_redirect =
            !noredirect && takes_redirect(&site.namespaces, step.page.ns, &step.page.title);
        let redirect_id = if leaves_redirect {
            match redirect_id(store, &mut cx, &tenant).await {
                Ok(id) => Some(id),
                Err(e) => {
                    let _ = store.rollback(cx).await;
                    return Err(ApiError::new("failed-save", e.to_string()));
                }
            }
        } else {
            None
        };
        let mut attestation = Attestation::by(&actor);
        attestation.tags.clone_from(&tags);
        attestation.job = batch;
        let mut request = Request::new(&tenant, attestation, now);
        request.comment = Some(reason.clone()).filter(|r| !r.is_empty());
        request.base_offset = step.page.latest_offset;
        // A move is also a log event (10 §2.5), so its record takes a log ID.
        request.logid = match store.next_id(&mut cx, &tenant, &Sequence::Log).await {
            Ok(id) => Some(id),
            Err(e) => {
                let _ = store.rollback(cx).await;
                return Err(ApiError::new("failed-save", e.to_string()));
            }
        };
        let op = PageOp::Move {
            ns: step.ns,
            title: step.title.clone(),
            redirect: redirect_id,
            displaced: step.displace,
        };
        let raw = RawRecord {
            graph: "pages".into(),
            payload_type: PAYLOAD_PAGE.into(),
            key: Some(step.page.page_id.to_string()),
            page_id: Some(step.page.page_id),
            content: Cbor::from_json(&op.to_json()),
            extra: Vec::new(),
        };
        if let Err(e) = write_raw(store, pipeline, &mut cx, &request, raw).await {
            let _ = store.rollback(cx).await;
            return Err(match e {
                IngestError::Conflict { .. } => ApiError::new("editconflict", "Edit conflict."),
                e if e.to_string().contains("page_title") => ApiError::new(
                    "articleexists",
                    format!("A page of that name already exists: \"{new_prefixed}\"."),
                ),
                e => ApiError::new("failed-save", e.to_string()),
            });
        }
        if let Some(rid) = redirect_id {
            let text = format!("#REDIRECT [[{new_prefixed}]]");
            let op = PageOp::Create {
                ns: step.page.ns,
                title: step.page.title.clone(),
                model: "wikitext".into(),
                minor: false,
                source: None,
            };
            let attestation = Attestation::by(&actor).with_job(batch);
            let mut request = Request::new(&tenant, attestation, now);
            request.comment = Some(format!("{old_prefixed} moved to {new_prefixed}"));
            let raw = RawRecord {
                graph: "pages".into(),
                payload_type: PAYLOAD_PAGE.into(),
                key: None,
                page_id: Some(rid),
                content: Cbor::from_json(&op.to_json()),
                extra: vec![Cbor::text(&text)],
            };
            if let Err(e) = write_raw(store, pipeline, &mut cx, &request, raw).await {
                let _ = store.rollback(cx).await;
                return Err(ApiError::new("failed-save", e.to_string()));
            }
            redirect_count += 1;
            if i == 0 {
                first_redirect = Some(rid);
            }
        }
        ctx.subjects
            .push(crate::http_cache::Subject::Page(step.page.page_id));
        if i > 0 {
            moved.push(json!({"from": old_prefixed, "to": new_prefixed}));
        }
    }
    store.commit(cx).await?;

    let mut out = serde_json::Map::new();
    out.insert("from".into(), json!(from_prefixed));
    out.insert("to".into(), json!(to_prefixed));
    out.insert("reason".into(), json!(reason));
    if first_redirect.is_some() {
        out.insert("redirectcreated".into(), flag());
    }
    if steps[0].displace.is_some() {
        out.insert("moveoverredirect".into(), flag());
    }
    if ctx.params.flag("movetalk") {
        // Talk pages follow their subject by identifier (10 §2.5): nothing moved.
        out.insert("talkmove-error-code".into(), json!("ts-talk-follows"));
        out.insert(
            "talkmove-error-info".into(),
            json!("A talk page follows its subject; it was not moved separately."),
        );
    }
    if with_subpages {
        moved.extend(skipped);
        out.insert("subpages".into(), Value::Array(moved));
    }
    out.insert("ts-redirects".into(), json!(redirect_count));
    Ok(ApiResponse::ok(json!({"move": Value::Object(out)})))
}
