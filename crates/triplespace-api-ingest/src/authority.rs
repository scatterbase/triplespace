//! On whose authority a queued job acts (09 §9.5; 0118 §6): its submitter's, and no wider
//! than the request that queued it.
//!
//! An account may hold more than a request of its own does: a key's grants keep part of its
//! rights, and a block on the request's address takes some. The queue's row therefore keeps,
//! beside the actor, what the request had less ([`Authority`]), and the job evaluates the
//! account anew under it ([`submitter`]): a right the account has lost since is lost to the
//! job, one it has gained is the job's only where the credential covers it, and what is
//! hidden is read as the request would have read it. Every kind of job that acts or reads for
//! its submitter asks here; an adoption, a sync, a follow and a dump act for the instance,
//! and an operator's own submission from the command line is narrowed by nothing.
//!
//! Each write of a job then needs the right the same act needs when it is asked for by
//! itself. A deletion and a hiding are tested where they are written ([`crate::acl::write`]);
//! an edit, a rollback and a move are written as records, so their rights are asked here
//! ([`lacks_to_edit`], [`lacks_to_move`]), as `action=edit`, `action=rollback` and
//! `action=move` ask them (0104 A23, A25).
//!
//! implements 0118 §6 (A36)

use scatter_actors::acl::{Acl, Denied, ReadDecision, Target, check_on, read_decision};
use scatter_actors::evaluate::{Effective, Narrowing};
use scatter_actors::time::Timestamp;
use scatter_ingest::IngestError;
use tokio_postgres::GenericClient;
use triplespace_projections::common::Partitions;
use triplespace_projections::{acl_read, queries};

use crate::rollback::Subject;

/// What a queued job keeps of the request that submitted it, beside its actor
/// (`ops.job_queue.authority`; 07 §4.6). It names neither the key nor the address.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Authority {
    /// What the request had less than its account.
    #[serde(default)]
    pub narrowing: Narrowing,
    /// The right it was submitted under, asked for again when the job starts; `None` where
    /// an operator submitted it from the command line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub right: Option<String>,
}

impl Authority {
    /// A request's, submitted under `right`.
    #[must_use]
    pub fn of(narrowing: &Narrowing, right: &str) -> Self {
        Self {
            narrowing: narrowing.clone(),
            right: Some(right.to_string()),
        }
    }

    /// An operator's, from the command line: the account's own rights, whichever they are.
    #[must_use]
    pub fn operators() -> Self {
        Self::default()
    }
}

fn store_err(e: impl std::fmt::Display) -> IngestError {
    IngestError::Store(e.to_string())
}

/// What a job's submitter may do now, under what its request had: asked once, when the job
/// starts.
///
/// # Errors
///
/// The database's; an actor with no account on the tenant, or one that no longer holds the
/// right the job was submitted under.
pub async fn submitter<C: GenericClient>(
    client: &C,
    tenant: &str,
    actor: &str,
    authority: &Authority,
) -> Result<Effective, IngestError> {
    let who = triplespace_accounts::identity::effective_under(
        client,
        tenant,
        actor,
        &authority.narrowing,
    )
    .await
    .map_err(store_err)?
    .ok_or_else(|| store_err(format!("`{actor}` has no account on `{tenant}`")))?;
    if let Some(right) = authority.right.as_deref().filter(|r| !who.holds(r)) {
        return Err(store_err(format!(
            "`{actor}` no longer holds the \"{right}\" right, under which this job was submitted"
        )));
    }
    Ok(who)
}

/// Why an act is refused, to follow what the act is ("taking it back needs …").
fn refusal(denied: &Denied) -> String {
    match denied {
        Denied::Permission(right) => format!("needs the \"{right}\" right"),
        Denied::Nobody { permission, .. } | Denied::Restricted { permission, .. } => {
            format!("is refused by a restriction of \"{permission}\"")
        }
        Denied::EditProtected(_) => "needs the grant \"editprotected\"".to_string(),
        _ => "is refused".to_string(),
    }
}

/// The first of `rights` that `who` lacks on a target of this scope and chain.
fn lacks(
    who: &Effective,
    rights: &[&str],
    scope: &[Target],
    chain: &[Acl],
    now: u64,
) -> Option<String> {
    rights
        .iter()
        .find_map(|right| check_on(right, who, scope, chain, Timestamp(now)).err())
        .map(|d| refusal(&d))
}

/// Why `who` may not edit a page or a local entity, or `None` where they may: each of
/// `also` on its chain, which are the act's own rights and are named first where they are
/// missing, `edit`, and `editinterface` for a page of the interface (09 §4.4). One who cannot read the target, or what is deleted of it, edits nothing there.
///
/// # Errors
///
/// The database's.
pub async fn lacks_to_edit<C: GenericClient + Partitions>(
    client: &C,
    tenant: &str,
    who: &Effective,
    subject: &Subject,
    also: &[&str],
    now: u64,
) -> Result<Option<String>, IngestError> {
    let mut rights = also.to_vec();
    rights.push("edit");
    let scoped = !who.scoped.is_empty();
    let (chain, scope) = match subject {
        Subject::Entity(id) => (
            acl_read::held_entity_chain(client, tenant, id).await,
            if scoped {
                acl_read::entity_scope(client, tenant, id).await
            } else {
                Ok(Vec::new())
            },
        ),
        Subject::Page(id) => {
            let named =
                queries::pages::name_of(client, tenant, i64::try_from(*id).map_err(store_err)?)
                    .await
                    .map_err(store_err)?;
            if named.is_some_and(|(ns, _)| ns == scatter_titles::INTERFACE) {
                rights.push("editinterface");
            }
            (
                acl_read::page_chain(client, tenant, *id).await,
                if scoped {
                    acl_read::page_scope(client, tenant, *id).await
                } else {
                    Ok(Vec::new())
                },
            )
        }
    };
    let (chain, scope) = (chain.map_err(store_err)?, scope.map_err(store_err)?);
    if read_decision(who, &chain, Timestamp(now)) != ReadDecision::Readable {
        return Ok(Some("is for those who can read it".to_string()));
    }
    Ok(lacks(who, &rights, &scope, &chain, now))
}

/// Why `who` may not do to a page, a thread or an entity what `right` allows, or `None`
/// where they may: the right on the target's chain, as the same act asks when it is made by
/// itself (09 §4.4), so that a restriction of `delete` or `undelete` holds against a job as
/// against a request (0104 A24). One who cannot know of the target does nothing there. What
/// is deleted already is not refused for that: the act says so itself.
///
/// # Errors
///
/// The database's.
pub async fn lacks_on<C: GenericClient + Partitions>(
    client: &C,
    tenant: &str,
    who: &Effective,
    target: &Target,
    right: &str,
    now: u64,
) -> Result<Option<String>, IngestError> {
    let scoped = !who.scoped.is_empty();
    let (chain, scope) = match target {
        Target::Page(id) => (
            acl_read::page_chain(client, tenant, *id).await,
            if scoped {
                acl_read::page_scope(client, tenant, *id).await
            } else {
                Ok(Vec::new())
            },
        ),
        Target::Entity(id) => (
            acl_read::held_entity_chain(client, tenant, id).await,
            if scoped {
                acl_read::entity_scope(client, tenant, id).await
            } else {
                Ok(Vec::new())
            },
        ),
        _ => (Ok(Vec::new()), Ok(Vec::new())),
    };
    let (chain, scope) = (chain.map_err(store_err)?, scope.map_err(store_err)?);
    if read_decision(who, &chain, Timestamp(now)) == ReadDecision::Absent {
        return Ok(Some("is for those who can read it".to_string()));
    }
    Ok(lacks(who, &[right], &scope, &chain, now))
}

/// Whether a deletion of a page or an entity takes its talk page with it, as `deletetalk` of
/// `action=delete` does: the talk page is a target of the deletion too, so `delete` is
/// asked on its chain. One that `who` may not know of is left as it is, `false`; `Err` with
/// why where its restriction keeps `delete` from them.
///
/// # Errors
///
/// The database's.
pub async fn takes_talk<C: GenericClient + Partitions>(
    client: &C,
    tenant: &str,
    who: &Effective,
    target: &Target,
    now: u64,
) -> Result<Result<bool, String>, IngestError> {
    // A talk page is kept under its subject's page ID, which an entity has too.
    let page = match target {
        Target::Page(page) => Some(*page),
        Target::Entity(id) => acl_read::entity_page(client, tenant, id)
            .await
            .map_err(store_err)?,
        _ => None,
    };
    let Some(page) = page else {
        return Ok(Ok(false));
    };
    let listed = scatter_threads::Target::Page(page);
    let chain = acl_read::listing_chain(client, tenant, &listed)
        .await
        .map_err(store_err)?;
    if read_decision(who, &chain, Timestamp(now)) == ReadDecision::Absent {
        return Ok(Ok(false));
    }
    let scope = if who.scoped.is_empty() {
        Vec::new()
    } else {
        acl_read::listing_scope(client, tenant, &listed)
            .await
            .map_err(store_err)?
    };
    Ok(lacks(who, &["delete"], &scope, &chain, now).map_or(Ok(true), Err))
}

/// The rights a move asks at one of its ends beside `move` and `edit`, for a page in `ns`
/// (10 §2.5; 0051 §8).
fn rights_of_namespace(ns: i32) -> Option<&'static str> {
    match ns {
        6 => Some("movefile"),
        14 => Some("move-categorypages"),
        scatter_titles::INTERFACE => Some("editinterface"),
        _ => None,
    }
}

/// Why `who` may not move a page to a title that no page holds, or `None` where they may:
/// `move` and `edit` where it is, `createpage`, `edit` and `move` where it goes, and what
/// either namespace asks beside them.
///
/// # Errors
///
/// The database's.
pub async fn lacks_to_move<C: GenericClient + Partitions>(
    client: &C,
    tenant: &str,
    who: &Effective,
    page: u64,
    (ns, title): (i32, &str),
    now: u64,
) -> Result<Option<String>, IngestError> {
    let named = queries::pages::name_of(client, tenant, i64::try_from(page).map_err(store_err)?)
        .await
        .map_err(store_err)?;
    let mut also = vec!["move"];
    let mut there = vec!["createpage", "edit", "move"];
    there.extend(rights_of_namespace(ns));
    also.extend(rights_of_namespace(ns));
    if let Some((from, was)) = &named {
        also.extend(rights_of_namespace(*from));
        if *from == 2 && !was.contains('/') {
            also.push("move-rootuserpages");
        }
    }
    let subject = Subject::Page(page);
    if let Some(why) = lacks_to_edit(client, tenant, who, &subject, &also, now).await? {
        return Ok(Some(why));
    }
    let chain = acl_read::title_chain(client, tenant, ns, title, None)
        .await
        .map_err(store_err)?;
    let scope = if who.scoped.is_empty() {
        Vec::new()
    } else {
        acl_read::title_scope(client, tenant, ns, title, None)
            .await
            .map_err(store_err)?
    };
    if read_decision(who, &chain, Timestamp(now)) != ReadDecision::Readable {
        return Ok(Some("is refused where the page was".to_string()));
    }
    Ok(lacks(who, &there, &scope, &chain, now))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 09 §9.5: what is kept with a job, as the queue holds it.
    #[test]
    fn an_authority_is_kept() {
        let a = Authority::of(
            &Narrowing {
                grants: Some(["ts-jobs".to_string()].into()),
                ..Narrowing::default()
            },
            "ts-revertjob",
        );
        let kept = serde_json::to_value(&a).unwrap();
        assert_eq!(
            kept,
            serde_json::json!({"narrowing": {"grants": ["ts-jobs"]}, "right": "ts-revertjob"})
        );
        assert_eq!(serde_json::from_value::<Authority>(kept).unwrap(), a);
        assert!(serde_json::from_str::<Authority>(r#"{"until": 1}"#).is_err());
    }
}
