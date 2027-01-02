//! From a Wikibase edit to log records (0002 §8.1: the Action API submits a batch of one;
//! 0006 §8; 0013 §7). A write module computes the entity as the editor wants it, and this
//! module turns the difference from the current state into operations:
//!
//! - a new entity is one `create`;
//! - additions of terms, statements, sitelinks are one `add`;
//! - retractions are one `remove` (statements by GUID, terms by language, aliases by
//!   value, sitelinks by site) — of what the local graph asserts;
//! - a changed statement is a `remove` of its GUID and an `add` of the new statement under
//!   the same GUID, in that order, in one unit of work;
//! - a mirrored statement the editor removes or changes is not the tenant's to retract, so
//!   it is suppressed with an `override` (0004 §8), and a changed one re-added under a
//!   fresh local GUID.
//!
//! All the records of one edit go in one transaction with the base-offset check carried
//! from record to record, so a client sees either the whole edit or an `editconflict`.
//! The revision the module reports is the last record's.

use scatter_ingest::IngestError;
use scatter_ingest::store::IngestStore as _;
use scatter_ingest::write::{Attestation, Request, hold_numbers, write_operation};
use scatter_projection::Backend as _;
use scatter_wikibase_changeset::{Operation, Touches};
use scatter_wikibase_model::entity::Entity;
use scatter_wikibase_model::hash::Hasher;
use scatter_wikibase_model::id::{EntityId, StatementId, Subject};
use serde_json::json;
pub use triplespace_api_ingest::diff::{diff, foreign_changes, operations_from};
use triplespace_projections::inverse::{self, Derived};
use triplespace_projections::read::{self, Current};

use crate::api::Ctx;
use crate::response::ApiError;

/// Microseconds since the epoch, now.
#[must_use]
pub fn now_micros() -> u64 {
    u64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_micros()),
    )
    .unwrap_or(u64::MAX)
}

/// What every write module carries beside its own parameters (compat §4.1).
#[derive(Debug, Clone, Default)]
pub struct EditMeta {
    /// `summary`.
    pub summary: Option<String>,
    /// `bot`.
    pub bot: bool,
    /// `baserevid`.
    pub baserevid: Option<u64>,
    /// `tags`.
    pub tags: Vec<String>,
}

impl EditMeta {
    /// From the request.
    pub fn from_params(ctx: &Ctx) -> Result<Self, ApiError> {
        let baserevid = match ctx.params.get("baserevid") {
            Some(v) => Some(
                v.parse::<u64>()
                    .map_err(|_| ApiError::bad_integer("baserevid", v))?,
            ),
            None => None,
        };
        Ok(Self {
            summary: ctx.params.get("summary").map(str::to_string),
            bot: ctx.params.flag("bot"),
            baserevid,
            tags: tags(ctx)?,
        })
    }
}

/// The prefixes of the tags a path of the server writes, which no request may apply by
/// hand (09 §7.6).
const RESERVED_TAG_PREFIXES: [&str; 4] = ["job:", "oauth:", "filter:", "mw-"];

/// The change tags a request applies by hand, its `tags` parameter (09 §7.6). A tag that
/// a path of the server writes is refused, as MediaWiki refuses a software-defined tag:
/// the reserved prefixes, and `bot`, which the feeds read as the bot flag and which the
/// `bot` and `markbot` parameters write for a caller holding the right (0030 A14). Every
/// write module takes its tags through this.
///
/// # Errors
///
/// `tags-apply-not-allowed-one`, naming the tag.
pub fn tags(ctx: &Ctx) -> Result<Vec<String>, ApiError> {
    // 0030 §5, A14
    let tags = ctx.params.list("tags");
    if let Some(t) = tags
        .iter()
        .find(|t| *t == "bot" || RESERVED_TAG_PREFIXES.iter().any(|p| t.starts_with(p)))
    {
        return Err(ApiError::says(
            "tags-apply-not-allowed-one",
            "tags-apply-not-allowed-one",
            &[&t],
        ));
    }
    Ok(tags)
}

/// Reads the entity's current state as a write diffs against it, asking Postgres for all of
/// it: with the tenant's own links to a host its lists refuse, which no reader is shown
/// (06 §4.4), so that an edit can take one away and does not do so by leaving it alone.
pub async fn for_edit(ctx: &Ctx, id: &EntityId) -> Result<Option<Current>, ApiError> {
    read::for_edit(&ctx.client, ctx.app.order(), &ctx.tenant.slug, id)
        .await
        .map_err(ApiError::internal)
}

/// Reads the entity's current state, asking Postgres for all of it: what a write answers.
pub async fn current(ctx: &Ctx, id: &EntityId) -> Result<Option<Current>, ApiError> {
    read::current(&ctx.client, ctx.app.order(), &ctx.tenant.slug, id)
        .await
        .map_err(ApiError::internal)
}

/// Reads the entity's current state for a read, with what L0 holds from it
/// ([`Ctx::reader`]).
pub async fn current_read(ctx: &Ctx, id: &EntityId) -> Result<Option<Current>, ApiError> {
    read::current(&ctx.reader(), ctx.app.order(), &ctx.tenant.slug, id)
        .await
        .map_err(ApiError::internal)
}

/// The operations that take `before` to `after`: a `create` for a new entity, else the
/// difference against the resolved state.
#[must_use]
pub fn operations(before: Option<&Current>, after: &Entity) -> Vec<Operation> {
    let Some(before) = before else {
        return vec![Operation::Create {
            id: Some(after.id.clone()),
            temporary_ref: None,
            entity: after.clone(),
            match_key: None,
            via: None,
        }];
    };
    diff(
        &before.resolved.entity,
        &|g| before.is_local_statement(g),
        after,
    )
}

/// A value change on a statement a mirror owns is refused (18 §2.5; implements 0084 §3 (A2)):
/// `after`, the entity as the edit wants it, may change such a statement's rank, which
/// becomes an `override`, or leave it out, which suppresses it, but not rewrite it.
/// The refusal names the statement, the graphs that assert it, and what to do instead.
///
/// # Errors
///
/// `ts-foreign-statement`, for the first such statement.
pub fn guard_foreign(before: &Current, after: &Entity) -> Result<(), ApiError> {
    let changed = foreign_changes(
        &before.resolved.entity,
        &|g| before.is_local_statement(g),
        after,
    );
    let Some(statement) = changed.first() else {
        return Ok(());
    };
    let graphs: Vec<&str> = before
        .resolved
        .statements
        .iter()
        .find(|s| s.members.contains(statement))
        .map(|s| s.graphs.iter().map(String::as_str).collect())
        .unwrap_or_default();
    Err(ApiError::says(
        "ts-foreign-statement",
        "ts-apierror-foreign-statement",
        &[
            &statement,
            &if graphs.is_empty() {
                "a mirror".to_string()
            } else {
                graphs.join(", ")
            },
        ],
    )
    .with(
        "foreign",
        json!({
            "statement": statement.as_str(),
            "graphs": graphs,
            "statements": changed.iter().map(StatementId::as_str).collect::<Vec<_>>(),
        }),
    ))
}

/// The refusal of a write to a projected statement (06 §7.6): the code names the
/// statement it is projected from, where the change belongs.
fn derived_refusal(statement: &StatementId, from: &Derived, what: &str) -> ApiError {
    ApiError::says(
        "ts-derived-statement",
        "ts-apierror-derived-statement",
        &[
            &statement,
            &from.source_statement_id,
            &from.source_id,
            &what,
        ],
    )
    .with(
        "derived",
        json!({
            "kind": from.kind,
            "entity": from.source_id,
            "statement": from.source_statement_id,
            "property": from.source_property,
        }),
    )
}

/// Writes to the statements projected onto an entity go to their sources (06 §7.6;
/// implements 0116 §7 rule 3 (A3)). Checks `after`, the entity as the edit wants it,
/// against the statements projected onto `id`: one whose value, qualifiers or references
/// the edit changes, or which it removes, is refused with `ts-derived-statement`; one
/// whose rank alone it changes is left in `after` as it was, and the change returned as
/// an `override`, a correction, to write with the edit. A projected statement fused with
/// one the local graph asserts is the local graph's, and is not looked at.
///
/// For an entity no graph holds (`before` is `None`), the projected statements an edit
/// echoes are taken out of `after`, so that they are not written as local ones; a
/// change of rank is refused there, since the entity has no record a correction could
/// stand in.
pub async fn guard_derived(
    ctx: &Ctx,
    id: &EntityId,
    before: Option<&Current>,
    after: &mut Entity,
) -> Result<Vec<Operation>, ApiError> {
    let derived = inverse::derived_onto(&ctx.client, &ctx.tenant.slug, id)
        .await
        .map_err(ApiError::internal)?;
    if derived.is_empty() {
        return Ok(Vec::new());
    }
    let absent = match before {
        Some(_) => None,
        None => inverse::onto_absent_keyed(&ctx.client, &ctx.tenant.slug, id)
            .await
            .map_err(ApiError::internal)?,
    };
    let Some(was) = before.map(|c| &c.resolved.entity).or(absent.as_ref()) else {
        return Ok(Vec::new());
    };
    let h = Hasher::local();
    let mut ops = Vec::new();
    let mut echoed: Vec<StatementId> = Vec::new();
    for d in &derived {
        let Ok(sid) = StatementId::parse(&d.statement_id) else {
            continue;
        };
        if before.is_some_and(|c| c.is_local_statement(&sid)) {
            continue;
        }
        // Suppressed, or fused under another ID: not a statement the edit could name.
        let Some(old) = was.all_statements().find(|s| s.id.as_ref() == Some(&sid)) else {
            continue;
        };
        let new = after
            .statements
            .values_mut()
            .flatten()
            .find(|s| s.id.as_ref() == Some(&sid));
        let Some(new) = new else {
            if before.is_some() {
                return Err(derived_refusal(&sid, d, "cannot be removed here"));
            }
            continue;
        };
        // The statement's hash covers its rank, which is compared on its own.
        let mut ranked_as_old = new.clone();
        ranked_as_old.rank = old.rank;
        let same = h.statement(old) == h.statement(&ranked_as_old)
            && old.references.len() == new.references.len()
            && old
                .references
                .iter()
                .zip(&new.references)
                .all(|(a, b)| h.reference(a) == h.reference(b));
        if !same {
            return Err(derived_refusal(&sid, d, "cannot be changed here"));
        }
        if new.rank != old.rank {
            if before.is_none() {
                return Err(derived_refusal(
                    &sid,
                    d,
                    "its rank cannot be overridden on an entity nothing else is said about",
                ));
            }
            ops.push(Operation::Override {
                id: Some(id.clone()),
                statement: sid.clone(),
                rank: Some(new.rank),
                suppress: None,
            });
            new.rank = old.rank;
        }
        if before.is_none() {
            echoed.push(sid);
        }
    }
    if !echoed.is_empty() {
        for group in after.statements.values_mut() {
            group.retain(|s| s.id.as_ref().is_none_or(|g| !echoed.contains(g)));
        }
        after.statements.retain(|_, group| !group.is_empty());
    }
    Ok(ops)
}

/// What a committed edit reports.
#[derive(Debug, Clone)]
pub struct Saved {
    /// The last record's revision ID.
    pub lastrevid: Option<u64>,
    /// How many records were written.
    pub records: usize,
}

/// The local offset a `baserevid` names (0006 §8): the record with that revision ID in
/// the tenant's `local` partition.
async fn base_offset(ctx: &Ctx, revid: u64) -> Result<Option<u64>, ApiError> {
    triplespace_projections::revisions::offset_of_revid(&ctx.client, &ctx.tenant.slug, revid)
        .await
        .map_err(ApiError::internal)
}

/// `editconflict`, naming the base the client gave and the current local revision.
fn edit_conflict(baserevid: u64, current: Option<u64>) -> ApiError {
    ApiError::says("editconflict", "wikibase-api-editconflict", &[&baserevid])
        .with("currentrevid", json!(current))
}

/// The base offset to write with, for a base in the local partition (01 §7;
/// 0006 §8, A41). A current base is kept. A stale one is patched: when nothing the
/// local records after it touched is touched by `ops`, the write goes ahead on the
/// latest local record, the one `ops` were computed against, and the response carries
/// `wikibase-conflict-patched`; otherwise, or where what those records touched cannot
/// be told, the write is an `editconflict`. A record appended between this check and the
/// write still fails the append's own base check, as a conflict.
async fn patch_base(
    ctx: &Ctx,
    before: &Current,
    ops: &[Operation],
    revid: u64,
    base: u64,
) -> Result<u64, ApiError> {
    let Some(latest) = before.local_offset.filter(|latest| *latest > base) else {
        return Ok(base);
    };
    let conflict = || edit_conflict(revid, before.local_revid);
    let id = &before.resolved.entity.id;
    let Some(theirs) = triplespace_projections::revisions::local_changes_after(
        &ctx.client,
        &ctx.tenant.slug,
        id,
        base,
    )
    .await
    .map_err(ApiError::internal)?
    else {
        return Err(conflict());
    };
    if Touches::of(ops).overlaps(&Touches::of(&theirs)) {
        return Err(conflict());
    }
    ctx.conflict_patched
        .store(true, std::sync::atomic::Ordering::Relaxed);
    Ok(latest)
}

/// The refusal of an edit whose result would not be a valid entity, or of an ID in it that is
/// no entity's.
pub(crate) fn not_valid(problems: &[scatter_wikibase_changeset::Problem]) -> ApiError {
    let named = problems
        .iter()
        .find_map(crate::modules::entities::not_an_entity);
    named.unwrap_or_else(|| {
        let problems: Vec<String> = problems.iter().map(ToString::to_string).collect();
        ApiError::says(
            "modification-failed",
            "ts-apierror-modification-failed",
            &[&problems.join("; ")],
        )
    })
}

/// The refusal of a create under an ID the caller holds no reservation of (07 §5.4).
pub(crate) fn not_reserved(id: &EntityId) -> ApiError {
    ApiError::says("ts-id-not-reserved", "ts-apierror-id-not-reserved", &[&id])
        .with("id", json!(id.as_str()))
}

/// The reserved ID a create is made under (07 §5.4; 0024 A34): `id` beside `new`, where
/// the edit's first record creates that entity.
fn reserved_create(ctx: &Ctx, ops: &[Operation]) -> Option<EntityId> {
    ctx.params.get("new")?;
    let stated = ctx.params.get("id")?;
    match ops.first() {
        Some(Operation::Create { id: Some(id), .. }) if id.as_str() == stated => Some(id.clone()),
        _ => None,
    }
}

/// What a write does in its unit of work before it appends: joins the batch the edit
/// names (0104 §1), and for a create under a reserved ID gives the reservation up, so
/// that a create that fails keeps it and no two creates use one (0024 A34). The ID has
/// no record yet, which the write then checks too.
async fn join(
    ctx: &Ctx,
    cx: &mut triplespace_projections::PgCx,
    request: &mut Request,
    ops: &[Operation],
) -> Result<(), ApiError> {
    // The edit's first record dates all of it, the one that opens a batch included, so the
    // number a keyed entity is yet to be given is held back before it (03 §9.10).
    let named: Vec<EntityId> = ops
        .iter()
        .filter_map(|op| match op.subject() {
            Some(Subject::Entity(id)) => Some(id),
            _ => None,
        })
        .collect();
    let named: Vec<&EntityId> = named.iter().collect();
    hold_numbers(ctx.app.store(), cx, &named, ctx.registry().await?)
        .await
        .map_err(ApiError::internal)?;
    crate::batch::attach(ctx, cx, &mut request.attestation).await?;
    let Some(id) = reserved_create(ctx, ops) else {
        return Ok(());
    };
    let taken = triplespace_api_ingest::reservations::take(
        ctx.app.store(),
        cx,
        &ctx.tenant.slug,
        request.attestation.actor.as_str(),
        &id,
    )
    .await
    .map_err(ApiError::internal)?;
    // 0024 A36: in a credential registry a pending request to award holds its award's
    // ID for the registry's issuers, in place of a reservation of the caller's own.
    if !taken && !crate::modules::credential_requests::reserves(ctx, id.as_str()).await? {
        return Err(not_reserved(&id));
    }
    request.base_absent = true;
    Ok(())
}

/// The request every record of an edit is written by: who makes it, under which tags.
fn request_of(ctx: &Ctx, meta: &EditMeta) -> Result<Request, ApiError> {
    let actor = ctx
        .caller
        .identity
        .actor_key
        .clone()
        .ok_or_else(|| ApiError::permission_denied("edit"))?;
    let mut attestation = Attestation::by(&actor);
    attestation.tags.clone_from(&meta.tags);
    if meta.bot && ctx.caller.effective.holds("bot") {
        attestation.tags.push("bot".into());
    }
    Ok(Request::new(&ctx.tenant.slug, attestation, now_micros()))
}

/// What an edit of several entities writes to one of them.
#[derive(Debug, Clone)]
pub struct Part {
    /// The operations, all of them the entity's.
    pub ops: Vec<Operation>,
    /// The comment of each of their records.
    pub comment: Option<String>,
}

/// Whether each entity of `seen` is as it was read, asked under the lock on the tenant's
/// local partition, which is then held until the unit of work is over: an entity written
/// since is an `editconflict`.
async fn still_as_seen(
    ctx: &Ctx,
    cx: &mut triplespace_projections::PgCx,
    seen: &[&Current],
) -> Result<(), ApiError> {
    let store = ctx.app.store();
    let partition = store
        .partition(cx, &ctx.tenant.slug, "local")
        .await
        .map_err(ApiError::internal)?;
    // A tenant that has written nothing of its own has nothing newer either.
    let Some(partition) = partition else {
        return Ok(());
    };
    store
        .lock_partition(cx, partition)
        .await
        .map_err(ApiError::internal)?;
    for current in seen {
        let id = &current.resolved.entity.id;
        let latest = store
            .latest_for_key(cx, partition, id.as_str())
            .await
            .map_err(ApiError::internal)?
            .map(|(offset, _)| offset);
        if latest > current.local_offset {
            return Err(
                edit_conflict(current.lastrevid.unwrap_or(0), current.local_revid)
                    .with("id", json!(id.as_str()))
                    .with("latestoffset", json!(latest)),
            );
        }
    }
    Ok(())
}

/// Writes an edit of several entities, a merge, in one unit of work: each part's records in
/// order, under the part's own comment. Every entity of `seen` must be as the edit read it,
/// whether or not the edit writes to it. Answers the revision ID of each part's last record,
/// `None` where it has none.
pub async fn commit_parts(
    ctx: &Ctx,
    parts: &[Part],
    meta: &EditMeta,
    seen: &[&Current],
) -> Result<Vec<Option<u64>>, ApiError> {
    // 0084 §2 (A4)
    let ops: Vec<Operation> = parts.iter().flat_map(|p| p.ops.clone()).collect();
    let mut request = request_of(ctx, meta)?;
    let signatures = crate::signing::for_records(ctx, ops.len()).await?;
    let store = ctx.app.store();
    let registry = ctx.registry().await?;
    let mut cx = store.begin().await?;
    let mut written_keys = Vec::new();
    let mut revids = Vec::new();
    let done = async {
        join(ctx, &mut cx, &mut request, &ops).await?;
        still_as_seen(ctx, &mut cx, seen).await?;
        let mut signatures = signatures.into_iter();
        for part in parts {
            request.comment.clone_from(&part.comment);
            let mut revid = None;
            for op in &part.ops {
                request.signature = signatures.next();
                let pipeline = ctx.app.pipeline();
                let written = write_operation(store, pipeline, &mut cx, &request, op, registry)
                    .await
                    .map_err(|e| match e {
                        IngestError::Invalid(problems) => not_valid(&problems),
                        e => {
                            crate::signing::refusal(&e).unwrap_or_else(|| ApiError::failed_save(&e))
                        }
                    })?;
                written_keys.extend(written.record.header().key.clone());
                revid = written.record.header().revid;
            }
            revids.push(revid);
        }
        Ok::<_, ApiError>(())
    };
    if let Err(e) = Box::pin(done).await {
        let _ = store.rollback(cx).await;
        return Err(e);
    }
    store.commit(cx).await?;
    ctx.app
        .l0()
        .forget_versions(&ctx.tenant.slug, &written_keys)
        .await;
    Ok(revids)
}

/// Writes the operations of one edit in one unit of work.
pub async fn commit(
    ctx: &Ctx,
    ops: &[Operation],
    meta: &EditMeta,
    before: Option<&Current>,
) -> Result<Saved, ApiError> {
    if ops.is_empty() {
        // The entity is already as the edit asks (18 §1.5).
        ctx.unchanged("The entity is already as this edit would leave it.");
        return Ok(Saved {
            lastrevid: before.and_then(|c| c.lastrevid),
            records: 0,
        });
    }
    let mut request = request_of(ctx, meta)?;
    // One signature for each record, or none (07 §5.4).
    let signatures = crate::signing::for_records(ctx, ops.len()).await?;
    request.comment.clone_from(&meta.summary);
    request.base_offset = match (meta.baserevid, before) {
        // A base in a mirror's range (18 §1.3) is what an entity with no local history
        // gives as its `lastrevid`. It asserts only that the entity still has no local
        // record, which the write checks again in its unit of work; the mirror advancing
        // is never a conflict (18 §1.5; 0006 §8, A45).
        (Some(revid), Some(c)) if revid >> 40 != 0 => match c.local_revid {
            None => {
                request.base_absent = true;
                None
            }
            Some(current) => return Err(edit_conflict(revid, Some(current))),
        },
        (Some(revid), Some(c)) => {
            let base = base_offset(ctx, revid)
                .await?
                .ok_or_else(|| ApiError::says("nosuchrevid", "apierror-nosuchrevid", &[&revid]))?;
            Some(patch_base(ctx, c, ops, revid, base).await?)
        }
        _ => None,
    };
    let store = ctx.app.store();
    let pipeline = ctx.app.pipeline();
    // The tenant's table of names (0078 §3), which knows its sources: a source's entity
    // is keyed by its own ID and takes no keyed surrogate (0078 §2).
    let registry = ctx.registry().await?;
    let mut cx = store.begin().await?;
    // The batch the edit names is joined, and a create under a reserved ID gives its
    // reservation up, in the same unit of work (0104 §1; 0024 A34).
    if let Err(e) = join(ctx, &mut cx, &mut request, ops).await {
        let _ = store.rollback(cx).await;
        return Err(e);
    }
    let mut lastrevid = None;
    let mut records = 0;
    let mut written_keys = Vec::new();
    // Where the edit's records are: the partition and the entity's key in it.
    let mut at = None;
    for (n, op) in ops.iter().enumerate() {
        request.signature = signatures.get(n).cloned();
        match write_operation(store, pipeline, &mut cx, &request, op, registry).await {
            Ok(written) => {
                let header = written.record.header();
                lastrevid = header.revid;
                at = header.key.clone().map(|key| (header.partition, key));
                written_keys.extend(header.key.clone());
                request.base_offset = Some(written.offset());
                request.base_absent = false;
                records += 1;
            }
            Err(IngestError::Conflict { latest, .. }) => {
                let _ = store.rollback(cx).await;
                ctx.conflict_patched
                    .store(false, std::sync::atomic::Ordering::Relaxed);
                return Err(edit_conflict(
                    meta.baserevid.unwrap_or(0),
                    before.and_then(|c| c.local_revid),
                )
                .with("latestoffset", json!(latest)));
            }
            Err(IngestError::Invalid(problems)) => {
                let _ = store.rollback(cx).await;
                return Err(not_valid(&problems));
            }
            Err(e) => {
                let _ = store.rollback(cx).await;
                return Err(
                    crate::signing::refusal(&e).unwrap_or_else(|| ApiError::failed_save(&e))
                );
            }
        }
    }
    // A merge that was committed since the entity was read has made its ID stand for
    // another: what this edit says would be said where nobody reads it. The appends above
    // hold the log's lock, so no merge comes between this and the commit. 0084 §2 (A4)
    if let (Some(before), Some((partition, key))) = (before, &at) {
        let since = before.local_offset.map_or(0, |offset| offset + 1);
        let merged =
            triplespace_projections::identity::redirected_since(&cx, *partition, key, since).await;
        let refusal = match merged {
            Ok(false) => None,
            Ok(true) => Some(edit_conflict(
                meta.baserevid.unwrap_or(0),
                before.local_revid,
            )),
            Err(e) => Some(ApiError::internal(e)),
        };
        if let Some(refusal) = refusal {
            let _ = store.rollback(cx).await;
            return Err(refusal);
        }
    }
    store.commit(cx).await?;
    // This process's L0 does not wait out the versions it holds of what it just wrote
    // (03 §9.3; 0014 A40).
    ctx.app
        .l0()
        .forget_versions(&ctx.tenant.slug, &written_keys)
        .await;
    Ok(Saved { lastrevid, records })
}
