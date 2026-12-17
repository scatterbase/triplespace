//! Public account links (0007 §7; 0122 §4): writing a `scatter:v0/link-account` record
//! for the holder who has just proved control of the foreign account, keeping it to what
//! the provider's profile last said, and erasing it on unlink.
//!
//! One live record stands for a link. A link whose username or display name changed is
//! erased and written again, never amended by a second record, so that unlinking erases
//! all there is and the history never holds a name the holder has since dropped (0122 A5).

use scatter_actors::issuer::IssuerRegistry;
use scatter_actors::key::ActorKey;
use scatter_actors::{AccountLink, LinkError, LinkRequest, LinkTarget, check_link};
use scatter_ingest::store::IngestStore as _;
use scatter_ingest::write::append_projected;
use scatter_projection::{Budget, Pipeline};
use triplespace_projections::PgCx;
use triplespace_projections::actors::payload;
use triplespace_projections::queries::actors::{self as rows, Link};

use crate::PgIngest;
use crate::accounts::{CreateError, draft};

/// Why a link was not written.
#[derive(Debug, thiserror::Error)]
pub enum LinkFailure {
    /// The link's own rules refuse it.
    #[error(transparent)]
    Refused(#[from] LinkError),
    /// The store failed.
    #[error("{0}")]
    Store(String),
}

impl From<CreateError> for LinkFailure {
    fn from(e: CreateError) -> Self {
        Self::Store(e.to_string())
    }
}

fn failed(e: impl std::fmt::Display) -> LinkFailure {
    LinkFailure::Store(e.to_string())
}

/// What [`link`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Linked {
    /// A record was written: a new link, or one whose names changed.
    Written,
    /// The account holds the link already, as the profile gives it.
    Unchanged,
}

/// The row of the link to `target` on the tenant, whoever holds it.
///
/// # Errors
///
/// If the store fails.
pub async fn find(
    cx: &mut PgCx,
    tenant: &str,
    target: &LinkTarget,
) -> Result<Option<Link>, LinkFailure> {
    match target {
        LinkTarget::Key(k) => rows::link_by_key(cx.conn(), tenant, &k.to_string()).await,
        LinkTarget::Name { issuer, username } => {
            rows::link_by_name(cx.conn(), tenant, issuer, username).await
        }
    }
    .map_err(failed)
}

fn target_of(row: &Link) -> Option<LinkTarget> {
    match (&row.foreign, &row.username) {
        (Some(k), _) => ActorKey::parse(k).ok().map(LinkTarget::Key),
        (None, Some(u)) => Some(LinkTarget::Name {
            issuer: row.issuer.clone(),
            username: u.clone(),
        }),
        (None, None) => None,
    }
}

async fn actors_partition(
    store: &PgIngest,
    cx: &mut PgCx,
    tenant: &str,
) -> Result<u64, LinkFailure> {
    store
        .partition(cx, tenant, "actors")
        .await
        .map_err(failed)?
        .ok_or_else(|| failed(format!("`{tenant}` has no actors partition")))
}

/// Erases a link's record with reason class `privacy` and drops its row.
async fn erase(
    store: &PgIngest,
    pipeline: &Pipeline<PgIngest>,
    cx: &mut PgCx,
    tenant: &str,
    row: &Link,
    actor: &str,
    now: u64,
) -> Result<(), LinkFailure> {
    let partition = actors_partition(store, cx, tenant).await?;
    let offset = u64::try_from(row.offset).map_err(failed)?;
    let erase = triplespace_projections::erasure::Erase {
        targets: triplespace_projections::erasure::Targets::Offsets(vec![offset]),
        parts: None,
        reason: "privacy".into(),
        authority: "account/links".into(),
    };
    crate::erasure::append_erase(
        store,
        pipeline,
        cx,
        crate::erasure::Append {
            partition,
            erase: &erase,
            targets: &[(
                offset,
                vec![
                    scatter_log::body::CONTENT,
                    scatter_log::body::COMMENT,
                    scatter_log::body::ATTESTATION,
                ],
            )],
            page_id: None,
            comment: None,
            actor,
            now,
        },
    )
    .await
    .map_err(failed)?;
    rows::forget_link(cx.conn(), tenant, row.offset)
        .await
        .map_err(failed)
}

async fn write(
    store: &PgIngest,
    pipeline: &Pipeline<PgIngest>,
    cx: &mut PgCx,
    tenant: &str,
    actor_key: &str,
    link: &AccountLink,
    now: u64,
) -> Result<(), LinkFailure> {
    let partition = actors_partition(store, cx, tenant).await?;
    let d = draft(
        payload::LINK,
        actor_key,
        &serde_json::to_value(link).map_err(failed)?,
        "",
        actor_key,
        now,
    )?;
    append_projected(store, pipeline, cx, partition, d, Budget::NONE)
        .await
        .map_err(failed)?;
    Ok(())
}

/// Links `actor_key` to the account `link` names, at the holder's request, in the
/// caller's unit of work: the caller has had the holder authenticate with the provider
/// just now, and has found the identity bound to the holder's own login (07 §3.1). A
/// link the account holds already is left alone, or written again where its username or
/// display name changed. With `GET /auth/{issuer}/callback` concluding the flow
/// `POST /account/links` began, and [`unlink`], this builds the links of 0122 §4 but for
/// their RDF.
///
/// # Errors
///
/// [`LinkFailure::Refused`] where the link's rules refuse it, among them a foreign
/// account another local account has linked; the caller rolls back.
pub async fn link(
    store: &PgIngest,
    pipeline: &Pipeline<PgIngest>,
    cx: &mut PgCx,
    tenant: &str,
    actor_key: &str,
    link: &AccountLink,
    now: u64,
) -> Result<Linked, LinkFailure> {
    let target = link.target()?;
    let local = ActorKey::parse(actor_key).map_err(failed)?;
    let existing = find(cx, tenant, &target).await?;
    let holder = match &existing {
        Some(row) => Some(ActorKey::parse(&row.local).map_err(failed)?),
        None => None,
    };
    check_link(
        &local,
        &target,
        LinkRequest::Holder,
        IssuerRegistry::default_registry(),
        None,
        holder.as_ref(),
    )?;
    if let Some(row) = &existing {
        if row.username == link.username && row.name == link.name {
            return Ok(Linked::Unchanged);
        }
        erase(store, pipeline, cx, tenant, row, actor_key, now).await?;
    }
    write(store, pipeline, cx, tenant, actor_key, link, now).await?;
    Ok(Linked::Written)
}

/// Brings the link an account holds to `was` in line with what the provider's profile
/// now gives, `link`: nothing where the account holds no such link or it reads the same;
/// else the record is erased and written again. `was` and `link` differ in their targets
/// where an account linked by name was renamed (0122 §4).
///
/// # Errors
///
/// If the store fails; the caller rolls back.
#[allow(clippy::too_many_arguments)]
pub async fn refresh(
    store: &PgIngest,
    pipeline: &Pipeline<PgIngest>,
    cx: &mut PgCx,
    tenant: &str,
    actor_key: &str,
    was: &LinkTarget,
    link: &AccountLink,
    now: u64,
) -> Result<Linked, LinkFailure> {
    let Some(row) = find(cx, tenant, was).await? else {
        return Ok(Linked::Unchanged);
    };
    let target = link.target()?;
    if row.local != actor_key
        || (*was == target && row.username == link.username && row.name == link.name)
    {
        return Ok(Linked::Unchanged);
    }
    // The name the account moved to may be linked by someone else: then the old link
    // stays as it is, and the holder links again.
    if *was != target && find(cx, tenant, &target).await?.is_some() {
        return Ok(Linked::Unchanged);
    }
    erase(store, pipeline, cx, tenant, &row, actor_key, now).await?;
    write(store, pipeline, cx, tenant, actor_key, link, now).await?;
    Ok(Linked::Written)
}

/// Removes the link `actor_key` holds to `target` by erasing its record, reason class
/// `privacy` (0007 §7): a strike would leave the link in history. `false` where the
/// account holds no such link. The sign-in method behind the link is not touched.
///
/// # Errors
///
/// If the store fails; the caller rolls back.
pub async fn unlink(
    store: &PgIngest,
    pipeline: &Pipeline<PgIngest>,
    cx: &mut PgCx,
    tenant: &str,
    actor_key: &str,
    target: &LinkTarget,
    now: u64,
) -> Result<bool, LinkFailure> {
    let Some(row) = find(cx, tenant, target).await? else {
        return Ok(false);
    };
    if row.local != actor_key {
        return Ok(false);
    }
    erase(store, pipeline, cx, tenant, &row, actor_key, now).await?;
    Ok(true)
}

/// An account's links, each with its target.
///
/// # Errors
///
/// If the store fails.
pub async fn of<C: scatter_log_postgres::PgClient>(
    client: &C,
    tenant: &str,
    actor_key: &str,
) -> Result<Vec<(LinkTarget, Link)>, LinkFailure> {
    Ok(rows::links(client, tenant, actor_key)
        .await
        .map_err(failed)?
        .into_iter()
        .filter_map(|row| target_of(&row).map(|t| (t, row)))
        .collect())
}
