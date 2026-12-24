//! The actor-side projections of step 1 (0013 §5.4, §7; 0016 §9): `view.actor` and
//! `view.account_link` from `actor` and `link-account` records, `view.group` from the
//! registry's `group:` entries, `view.membership` and `actor.groups` from `membership`
//! records, `view.block` from `block` records, `view.acl` from `acl` records, and
//! `view.signing_key` from `key` records (07 §5.4).

use crate::common::Partitions as _;
use scatter_actors::acl::Acl;
use scatter_actors::actor::ActorRecord;
use scatter_actors::iri::{IriContext, actor_iri};
use scatter_actors::issuer::IssuerRegistry;
use scatter_actors::key::ActorKey;
use scatter_actors::membership::{Block, BlockScope, Membership, MembershipAction};
use scatter_log::cbor::{self, Value};
use scatter_log::header::Header;
use scatter_log::record::Record;
use scatter_log::registry::PAYLOAD_CONFIG;
use scatter_projection::{Applied, Backend, BoxFuture, Projection, Step};

use crate::backend::PgCx;
use crate::common::{content, layer_of, offset_db, quote, split_key, tenant_of, to_jsonb};
use scatter_log_postgres::PgClient;

/// Payload types.
pub mod payload {
    /// An actor record.
    pub const ACTOR: &str = "scatter:v0/actor";
    /// A public account link.
    pub const LINK: &str = "scatter:v0/link-account";
    /// A membership change.
    pub const MEMBERSHIP: &str = "scatter:v0/membership";
    /// A block or unblock.
    pub const BLOCK: &str = "scatter:v0/block";
    /// An ACL.
    pub const ACL: &str = "scatter:v0/acl";
    /// A signing key: its registration, a change of its validity, or its revocation.
    pub const KEY: &str = "scatter:v0/key";
}

/// The farm the instance is: what instance and farm IRIs are minted under (0046 §6–7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Farm {
    /// The farm slug, the instance's readable name, in no key (0046 §6).
    pub slug: String,
    /// The farm code, derived from the instance's founding record: the operator is
    /// `instance:{code}` and farm accounts are `{code}:{id}` (0079 §4).
    pub code: String,
    /// The farm base, `https://scatter.example`.
    pub base: String,
}

impl Farm {
    /// The operator actor's key, `instance:{farm code}` (0040 §2; 0079 §4).
    #[must_use]
    pub fn operator(&self) -> ActorKey {
        ActorKey::instance(&self.code)
    }
}

fn sql(e: &tokio_postgres::Error) -> String {
    crate::common::describe(e)
}

/// Rewrites a set's rows of `view.set_member` from its ACL record (03 §4.14), bumps the
/// generation of each member added or removed and queues its tag for the purge consumers
/// (03 §9.4, §9.6), and queues the entities among them for the update stream (09 §9.7).
async fn set_members(cx: &PgCx, tenant: &str, set: u64, record: &Record) -> Result<(), String> {
    let set = i64::try_from(set).map_err(|e| e.to_string())?;
    let before: std::collections::BTreeSet<(String, String)> = cx
        .query(
            "DELETE FROM view.set_member WHERE tenant = $1 AND set_id = $2
                 RETURNING kind, id",
            &[&tenant, &set],
        )
        .await
        .map_err(|e| sql(&e))?
        .into_iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    let mut after = std::collections::BTreeSet::new();
    if let Some(v) = content(record)? {
        let acl: Acl = cbor::from_value(v).map_err(|e| e.to_string())?;
        for m in &acl.members {
            let (kind, id) = match m {
                scatter_actors::acl::SetMember::Page(p) => ("page", p.to_string()),
                scatter_actors::acl::SetMember::Entity(e) => ("entity", e.clone()),
            };
            cx.execute(
                "INSERT INTO view.set_member (tenant, set_id, kind, id)
                     VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING",
                &[&tenant, &set, &kind, &id],
            )
            .await
            .map_err(|e| sql(&e))?;
            after.insert((kind.to_string(), id));
        }
    }
    // A member added or removed is shown or hidden by the set's ACL: its
    // generation goes up, and no other member's does (03 §9.4, §9.6).
    let touched: Vec<triplespace_cache_control::Subject> = before
        .symmetric_difference(&after)
        .filter_map(|(kind, id)| crate::moderation::member_subject(kind, id.clone()))
        .collect();
    let entities: Vec<String> = touched
        .iter()
        .filter_map(|s| match s {
            triplespace_cache_control::Subject::Entity(id) => Some(id.clone()),
            _ => None,
        })
        .collect();
    crate::purges::bump(cx, tenant, &touched).await?;
    // Their answers, and theirs alone, are tagged for the proxy: a page joining a set of
    // 10,000 queues one tag, not 10,000 (03 §9.6: a set's purges are exact).
    let tags = triplespace_cache_control::tags_of(&touched);
    crate::moderation::queue_acl_purges(cx, tenant, &tags, record).await?;
    // And the update stream removes or restores it, as it does for an entity's own
    // restriction (09 §9.7; 0118 §8): the stream holds the public form.
    let ids: Vec<&str> = entities.iter().map(String::as_str).collect();
    crate::rdf_work::queue(cx, tenant, &ids).await?;
    Ok(())
}

/// A tenant's registry entry: its base and issuer code.
async fn tenant_entry(cx: &PgCx, slug: &str) -> Result<crate::tenants::TenantEntry, String> {
    crate::tenants::tenant(cx.conn(), slug)
        .await
        .map_err(|e| sql(&e))?
        .ok_or_else(|| format!("tenant `{slug}` has no registry entry with a base and issuer"))
}

// --- actors and account links --------------------------------------------------------

/// Drops the row of the link whose record has just lost its content, as the projection
/// does when it replays the erased record (0007 §7): the erasure's handler for
/// `view.account_link` (03 §9.10; 0126 §2), so that no caller deletes the row itself.
///
/// # Errors
///
/// The database's, as text.
pub(crate) async fn unlink(cx: &PgCx, tenant: &str, record: &Record) -> Result<(), String> {
    cx.execute(
        "DELETE FROM view.account_link WHERE tenant = $1 AND \"offset\" = $2",
        &[&tenant, &offset_db(record)?],
    )
    .await
    .map_err(|e| sql(&e))?;
    Ok(())
}

/// `view.actor` and `view.account_link`.
#[derive(Debug)]
pub struct ActorProjection {
    issuers: IssuerRegistry,
    farm: Farm,
}

/// Whether an `acl` record restricts `read`: such an ACL also withdraws, in the
/// transaction that applies it, what its targets project (0116 A6).
fn restricts_read(record: &Record) -> Result<bool, String> {
    Ok(content(record)?.map(|v| to_jsonb(&v)).is_some_and(|j| {
        j.get("restrictions")
            .is_some_and(|r| r.get("read").is_some())
    }))
}

impl ActorProjection {
    /// With the issuer registry IRIs are minted from and the farm.
    #[must_use]
    pub fn new(issuers: IssuerRegistry, farm: Farm) -> Self {
        Self { issuers, farm }
    }

    async fn iri(&self, cx: &PgCx, key: &ActorKey, tenant: &str) -> Result<String, String> {
        let (tenant_code, tenant_base) = if tenant.is_empty() {
            (self.farm.code.clone(), self.farm.base.clone())
        } else {
            let t = tenant_entry(cx, tenant).await?;
            (t.issuer, t.base)
        };
        let ctx = IriContext {
            tenant_code: &tenant_code,
            tenant_base: &tenant_base,
            farm_code: &self.farm.code,
            farm_base: &self.farm.base,
        };
        actor_iri(key, &self.issuers, ctx)
            .map(oxrdf::NamedNode::into_string)
            .map_err(|e| e.to_string())
    }

    async fn apply_actor(
        &self,
        cx: &mut PgCx,
        record: &Record,
        tenant: &str,
        key: &ActorKey,
    ) -> Result<u64, String> {
        let Some(value) = content(record)? else {
            // An erased actor record: the name and raw value go (0013 §5.4), and the
            // account reads as vanished (0010 A6). On a replay the record may be the
            // first for its key, so the row is made if it is missing; its kind is then
            // the default, since the erased content held it.
            let iri = self.iri(cx, key, tenant).await?;
            return cx.execute(
                    "INSERT INTO view.actor (tenant, actor_key, issuer, subject, kind, name, status, raw, iri, \"offset\")
                     VALUES ($1, $2, $3, $4, 'registered', NULL, 'vanished', NULL, $5, $6)
                     ON CONFLICT (tenant, actor_key) DO UPDATE
                     SET name = NULL, raw = NULL, status = 'vanished', \"offset\" = EXCLUDED.\"offset\"",
                    &[&tenant, &key.to_string(), &key.issuer(), &key.subject(), &iri, &offset_db(record)?],
                )
                .await
                .map_err(|e| sql(&e));
        };
        let actor: ActorRecord = cbor::from_value(value).map_err(|e| e.to_string())?;
        let iri = self.iri(cx, key, tenant).await?;
        cx.execute(
                "INSERT INTO view.actor (tenant, actor_key, issuer, subject, kind, name, status, raw, operator, iri, \"offset\")
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
                 ON CONFLICT (tenant, actor_key) DO UPDATE
                 SET kind = EXCLUDED.kind, name = EXCLUDED.name, status = EXCLUDED.status, raw = EXCLUDED.raw,
                     operator = EXCLUDED.operator, iri = EXCLUDED.iri, \"offset\" = EXCLUDED.\"offset\"",
                &[
                    &tenant,
                    &key.to_string(),
                    &key.issuer(),
                    &key.subject(),
                    &actor.kind.name(),
                    &actor.name,
                    &actor.status.name(),
                    &actor.raw,
                    &actor.operator.as_ref().map(ToString::to_string),
                    &iri,
                    &offset_db(record)?,
                ],
            )
            .await
            .map_err(|e| sql(&e))?;
        // Memberships may have been projected before the actor row existed (the two
        // projections replay independently), so the denormalized groups are refreshed here
        // as well as on every membership record.
        refresh_groups(cx, tenant, &key.to_string()).await?;
        Ok(1)
    }

    async fn apply_link(
        cx: &mut PgCx,
        record: &Record,
        tenant: &str,
        key: &ActorKey,
    ) -> Result<u64, String> {
        let Some(value) = content(record)? else {
            // An erased link is an unlink (0007 §7).
            return cx.execute(
                    "DELETE FROM view.account_link WHERE tenant = $1 AND local_actor = $2 AND \"offset\" = $3",
                    &[&tenant, &key.to_string(), &offset_db(record)?],
                )
                .await
                .map_err(|e| sql(&e));
        };
        // A link names its account by key, or by issuer and username (0122 §4); a later
        // record naming the same account replaces the row.
        let text = |k: &str| value.get(k).and_then(Value::as_text);
        let (username, name) = (text("username"), text("name"));
        let offset = offset_db(record)?;
        let local = key.to_string();
        match (text("foreign"), text("issuer")) {
            (Some(foreign), None) => {
                let issuer = foreign.split_once(':').map_or(foreign, |(i, _)| i);
                cx.execute(
                    "INSERT INTO view.account_link
                       (tenant, local_actor, foreign_actor, issuer, username, name, \"offset\")
                     VALUES ($1, $2, $3, $4, $5, $6, $7)
                     ON CONFLICT (tenant, foreign_actor) WHERE foreign_actor IS NOT NULL
                     DO UPDATE SET local_actor = EXCLUDED.local_actor, username = EXCLUDED.username,
                       name = EXCLUDED.name, \"offset\" = EXCLUDED.\"offset\"",
                    &[
                        &tenant, &local, &foreign, &issuer, &username, &name, &offset,
                    ],
                )
                .await
                .map_err(|e| sql(&e))
            }
            (None, Some(issuer)) => {
                let username = username.ok_or("a link-account record by name has `username`")?;
                cx.execute(
                    "INSERT INTO view.account_link
                       (tenant, local_actor, issuer, username, name, \"offset\")
                     VALUES ($1, $2, $3, $4, $5, $6)
                     ON CONFLICT (tenant, issuer, username) WHERE foreign_actor IS NULL
                     DO UPDATE SET local_actor = EXCLUDED.local_actor, name = EXCLUDED.name,
                       \"offset\" = EXCLUDED.\"offset\"",
                    &[&tenant, &local, &issuer, &username, &name, &offset],
                )
                .await
                .map_err(|e| sql(&e))
            }
            _ => Err("a link-account record has `foreign`, or `issuer` with `username`".into()),
        }
    }
}

fn actor_key_of(header: &Header) -> Result<ActorKey, String> {
    let key = header
        .key
        .as_deref()
        .ok_or("an actor-side record has a key")?;
    ActorKey::parse(key).map_err(|e| e.to_string())
}

impl<B: Backend<Cx = PgCx>> Projection<B> for ActorProjection {
    fn name(&self) -> &'static str {
        "actor"
    }

    fn step(&self) -> Step {
        Step::Registry
    }

    fn accepts(&self, header: &Header) -> bool {
        header.payload_type == payload::ACTOR || header.payload_type == payload::LINK
    }

    fn apply<'a>(
        &'a self,
        cx: &'a mut PgCx,
        record: &'a Record,
    ) -> BoxFuture<'a, Result<Applied, String>> {
        Box::pin(async move {
            let h = record.header();
            let tenant = tenant_of(cx, h.partition).await?;
            let key = actor_key_of(h)?;
            let rows = if h.payload_type == payload::ACTOR {
                self.apply_actor(cx, record, &tenant, &key).await?
            } else {
                Self::apply_link(cx, record, &tenant, &key).await?
            };
            Ok(Applied::rows(usize::try_from(rows).unwrap_or(0)))
        })
    }

    fn reset<'a>(&'a self, cx: &'a mut PgCx, partition: u64) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let tenant = tenant_of(cx, partition).await?;
            cx.batch_execute(&format!(
                    "DELETE FROM view.account_link WHERE tenant = {t}; DELETE FROM view.actor WHERE tenant = {t};",
                    t = quote(&tenant)
                ))
                .await
                .map_err(|e| sql(&e))
        })
    }
}

// --- groups --------------------------------------------------------------------------

/// `view.group` from the registry's `group:` entries.
#[derive(Debug, Default, Clone, Copy)]
pub struct GroupProjection;

impl<B: Backend<Cx = PgCx>> Projection<B> for GroupProjection {
    fn name(&self) -> &'static str {
        "group"
    }

    fn step(&self) -> Step {
        Step::Registry
    }

    fn accepts(&self, header: &Header) -> bool {
        header.payload_type == PAYLOAD_CONFIG
            && header
                .key
                .as_deref()
                .is_some_and(|k| k.starts_with("group:"))
    }

    fn apply<'a>(
        &'a self,
        cx: &'a mut PgCx,
        record: &'a Record,
    ) -> BoxFuture<'a, Result<Applied, String>> {
        Box::pin(async move {
            let h = record.header();
            let tenant = tenant_of(cx, h.partition).await?;
            let (_, name) = split_key(h.key.as_deref().unwrap_or_default()).ok_or("group:name")?;
            let rows = match content(record)? {
                None => cx
                    .execute(
                        "DELETE FROM view.\"group\" WHERE tenant = $1 AND name = $2",
                        &[&tenant, &name],
                    )
                    .await
                    .map_err(|e| sql(&e))?,
                Some(v) => {
                    let j = to_jsonb(&v);
                    let permissions: Vec<String> = j
                        .get("permissions")
                        .and_then(serde_json::Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(|p| p.as_str().map(str::to_owned))
                                .collect()
                        })
                        .unwrap_or_default();
                    let scope = j.get("scope").and_then(serde_json::Value::as_str);
                    cx.execute(
                            "INSERT INTO view.\"group\" (tenant, name, permissions, scope, \"offset\")
                             VALUES ($1, $2, $3, $4, $5)
                             ON CONFLICT (tenant, name) DO UPDATE
                             SET permissions = EXCLUDED.permissions, scope = EXCLUDED.scope, \"offset\" = EXCLUDED.\"offset\"",
                            &[&tenant, &name, &permissions, &scope, &offset_db(record)?],
                        )
                        .await
                        .map_err(|e| sql(&e))?
                }
            };
            Ok(Applied::rows(usize::try_from(rows).unwrap_or(0)))
        })
    }

    fn reset<'a>(&'a self, cx: &'a mut PgCx, partition: u64) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let tenant = tenant_of(cx, partition).await?;
            cx.execute("DELETE FROM view.\"group\" WHERE tenant = $1", &[&tenant])
                .await
                .map_err(|e| sql(&e))?;
            Ok(())
        })
    }
}

// --- memberships ----------------------------------------------------------------------

/// `view.membership`, and `view.actor.groups` denormalized from it (0016 §9).
#[derive(Debug, Default, Clone, Copy)]
pub struct MembershipProjection;

async fn refresh_groups(cx: &PgCx, tenant: &str, actor_key: &str) -> Result<(), String> {
    // Current memberships of the actor across layers, unexpired at the record's time
    // are kept as rows; `groups` lists them all, expiry being evaluated on read.
    cx.execute(
        "UPDATE view.actor SET groups = COALESCE(
                 (SELECT array_agg(DISTINCT \"group\" ORDER BY \"group\") FROM view.membership
                  WHERE tenant = $1 AND actor_key = $2), '{}')
             WHERE tenant = $1 AND actor_key = $2",
        &[&tenant, &actor_key],
    )
    .await
    .map_err(|e| sql(&e))?;
    Ok(())
}

impl<B: Backend<Cx = PgCx>> Projection<B> for MembershipProjection {
    fn name(&self) -> &'static str {
        "membership"
    }

    fn step(&self) -> Step {
        Step::Registry
    }

    fn accepts(&self, header: &Header) -> bool {
        header.payload_type == payload::MEMBERSHIP
    }

    fn apply<'a>(
        &'a self,
        cx: &'a mut PgCx,
        record: &'a Record,
    ) -> BoxFuture<'a, Result<Applied, String>> {
        Box::pin(async move {
            let h = record.header();
            let tenant = tenant_of(cx, h.partition).await?;
            let key = actor_key_of(h)?.to_string();
            let Some(value) = content(record)? else {
                return Ok(Applied::rows(0));
            };
            let m: Membership = cbor::from_value(value).map_err(|e| e.to_string())?;
            let layer = layer_of(&tenant);
            let rows = match m.action {
                MembershipAction::Add => cx.execute(
                        "INSERT INTO view.membership (tenant, actor_key, \"group\", layer, expires, \"offset\")
                         VALUES ($1, $2, $3, $4, $5, $6)
                         ON CONFLICT (tenant, actor_key, \"group\", layer) DO UPDATE
                         SET expires = EXCLUDED.expires, \"offset\" = EXCLUDED.\"offset\"",
                        &[
                            &tenant,
                            &key,
                            &m.group,
                            &layer,
                            &m.expires.map(|t| i64::try_from(t.0).unwrap_or(i64::MAX)),
                            &offset_db(record)?,
                        ],
                    )
                    .await
                    .map_err(|e| sql(&e))?,
                MembershipAction::Remove => cx.execute(
                        "DELETE FROM view.membership WHERE tenant = $1 AND actor_key = $2 AND \"group\" = $3 AND layer = $4",
                        &[&tenant, &key, &m.group, &layer],
                    )
                    .await
                    .map_err(|e| sql(&e))?,
            };
            // The actor row lives with its tenant; an instance-layer membership of a
            // tenant actor is keyed by the actor's own tenant, which the actor key names.
            let actor_tenant = actor_key_of(h)?;
            let own = actor_tenant.is_local()
                || (!tenant.is_empty()
                    && crate::tenants::issuer_of(cx.conn(), &tenant)
                        .await
                        .map_err(|e| sql(&e))?
                        .is_some_and(|code| code == actor_tenant.issuer()));
            let actor_tenant = if own { tenant.clone() } else { String::new() };
            refresh_groups(cx, &actor_tenant, &key).await?;
            Ok(Applied::rows(usize::try_from(rows).unwrap_or(0)))
        })
    }

    fn reset<'a>(&'a self, cx: &'a mut PgCx, partition: u64) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let tenant = tenant_of(cx, partition).await?;
            cx.execute(
                "DELETE FROM view.membership WHERE tenant = $1 AND layer = $2",
                &[&tenant, &layer_of(&tenant)],
            )
            .await
            .map_err(|e| sql(&e))?;
            cx.execute(
                "UPDATE view.actor SET groups = '{}' WHERE tenant = $1",
                &[&tenant],
            )
            .await
            .map_err(|e| sql(&e))?;
            Ok(())
        })
    }
}

// --- blocks ------------------------------------------------------------------------------

/// `view.block`: the latest block or unblock per actor and layer.
#[derive(Debug, Default, Clone, Copy)]
pub struct BlockProjection;

impl<B: Backend<Cx = PgCx>> Projection<B> for BlockProjection {
    fn name(&self) -> &'static str {
        "block"
    }

    fn step(&self) -> Step {
        Step::Registry
    }

    fn accepts(&self, header: &Header) -> bool {
        header.payload_type == payload::BLOCK
    }

    fn apply<'a>(
        &'a self,
        cx: &'a mut PgCx,
        record: &'a Record,
    ) -> BoxFuture<'a, Result<Applied, String>> {
        Box::pin(async move {
            let h = record.header();
            let tenant = tenant_of(cx, h.partition).await?;
            let key = actor_key_of(h)?.to_string();
            let layer = layer_of(&tenant);
            let Some(value) = content(record)? else {
                return Ok(Applied::rows(0));
            };
            let block: Block = cbor::from_value(value).map_err(|e| e.to_string())?;
            let rows = match block {
                Block::Block {
                    removes,
                    expires,
                    autoblock,
                } => {
                    let removes: Option<Vec<String>> = match removes {
                        BlockScope::AllButRead => None,
                        BlockScope::Permissions(p) => Some(p.into_iter().collect()),
                    };
                    cx.execute(
                            "INSERT INTO view.block (tenant, actor_key, layer, removes, expires, \"offset\", autoblock)
                             VALUES ($1, $2, $3, $4, $5, $6, $7)
                             ON CONFLICT (tenant, actor_key, layer) DO UPDATE
                             SET removes = EXCLUDED.removes, expires = EXCLUDED.expires,
                                 \"offset\" = EXCLUDED.\"offset\", autoblock = EXCLUDED.autoblock",
                            &[
                                &tenant,
                                &key,
                                &layer,
                                &removes,
                                &expires.map(|t| i64::try_from(t.0).unwrap_or(i64::MAX)),
                                &offset_db(record)?,
                                &autoblock,
                            ],
                        )
                        .await
                        .map_err(|e| sql(&e))?
                }
                Block::Unblock => cx.execute(
                        "DELETE FROM view.block WHERE tenant = $1 AND actor_key = $2 AND layer = $3",
                        &[&tenant, &key, &layer],
                    )
                    .await
                    .map_err(|e| sql(&e))?,
            };
            Ok(Applied::rows(usize::try_from(rows).unwrap_or(0)))
        })
    }

    fn reset<'a>(&'a self, cx: &'a mut PgCx, partition: u64) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let tenant = tenant_of(cx, partition).await?;
            cx.execute(
                "DELETE FROM view.block WHERE tenant = $1 AND layer = $2",
                &[&tenant, &layer_of(&tenant)],
            )
            .await
            .map_err(|e| sql(&e))?;
            Ok(())
        })
    }
}

// --- signing keys -------------------------------------------------------------------

/// `view.signing_key` from the `key` records of an `actors` partition (07 §5.4;
/// 0015 §1; 0024 §4): one row per actor and key ID, the latest record's validity, and the
/// time of the record that revoked it. A revoked key keeps its row, so a key ID resolves
/// to its public key and the window it was valid in for as long as the record stands.
#[derive(Debug, Default, Clone, Copy)]
pub struct SigningKeyProjection;

impl<B: Backend<Cx = PgCx>> Projection<B> for SigningKeyProjection {
    fn name(&self) -> &'static str {
        "signing_key"
    }

    fn step(&self) -> Step {
        Step::Registry
    }

    fn accepts(&self, header: &Header) -> bool {
        header.payload_type == payload::KEY
    }

    fn apply<'a>(
        &'a self,
        cx: &'a mut PgCx,
        record: &'a Record,
    ) -> BoxFuture<'a, Result<Applied, String>> {
        Box::pin(async move {
            let h = record.header();
            let tenant = tenant_of(cx, h.partition).await?;
            let actor = actor_key_of(h)?.to_string();
            // An erased registration leaves the row as it was: the key's later records
            // still say whether it is revoked.
            let Some(value) = content(record)? else {
                return Ok(Applied::rows(0));
            };
            let key: scatter_actors::signing::KeyRecord =
                cbor::from_value(value).map_err(|e| e.to_string())?;
            key.validate().map_err(|e| e.to_string())?;
            let micros = |t: u64| i64::try_from(t).unwrap_or(i64::MAX);
            let revoked_at = key.revoked.then(|| micros(h.appended_at));
            let offset = offset_db(record)?;
            let rows = cx
                .execute(
                    "INSERT INTO view.signing_key (tenant, actor_key, key_id, alg, public_key,
                                                   valid_from, valid_until, revoked_at,
                                                   registered, \"offset\")
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $9)
                     ON CONFLICT (tenant, actor_key, key_id) DO UPDATE
                     SET valid_from = EXCLUDED.valid_from, valid_until = EXCLUDED.valid_until,
                         revoked_at = EXCLUDED.revoked_at, \"offset\" = EXCLUDED.\"offset\"",
                    &[
                        &tenant,
                        &actor,
                        &key.key_id,
                        &key.alg,
                        &key.public_key.0.as_slice(),
                        &micros(key.valid_from.0),
                        &key.valid_until.map(|t| micros(t.0)),
                        &revoked_at,
                        &offset,
                    ],
                )
                .await
                .map_err(|e| sql(&e))?;
            Ok(Applied::rows(usize::try_from(rows).unwrap_or(0)))
        })
    }

    fn reset<'a>(&'a self, cx: &'a mut PgCx, partition: u64) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let tenant = tenant_of(cx, partition).await?;
            cx.execute("DELETE FROM view.signing_key WHERE tenant = $1", &[&tenant])
                .await
                .map_err(|e| sql(&e))?;
            Ok(())
        })
    }
}

// --- ACLs ---------------------------------------------------------------------------

/// The report work an ACL record makes (0047 §4.5): a read restriction changes what
/// reports may list. A page's reaches that page and what it links to; a namespace's, a
/// set's, the tenant's or the `pages` graph's, the whole tenant.
fn report_key_of(target: &str) -> Option<String> {
    use scatter_actors::acl::Target;
    match Target::parse(target) {
        Ok(Target::Page(p)) => Some(format!("page:{p}")),
        Ok(Target::Namespace(_) | Target::Set(_) | Target::Tenant(_)) => Some("tenant".into()),
        Ok(Target::Graph(g)) if g == "pages" => Some("tenant".into()),
        _ => None,
    }
}

/// `view.acl`: the current ACL per target; a `null` content retires it.
#[derive(Debug, Default, Clone, Copy)]
pub struct AclProjection;

impl<B: Backend<Cx = PgCx>> Projection<B> for AclProjection {
    fn name(&self) -> &'static str {
        "acl"
    }

    fn step(&self) -> Step {
        Step::Registry
    }

    fn accepts(&self, header: &Header) -> bool {
        header.payload_type == payload::ACL
    }

    fn apply<'a>(
        &'a self,
        cx: &'a mut PgCx,
        record: &'a Record,
    ) -> BoxFuture<'a, Result<Applied, String>> {
        Box::pin(async move {
            let h = record.header();
            let tenant = tenant_of(cx, h.partition).await?;
            let target = h
                .key
                .as_deref()
                .ok_or("an acl record is keyed by its target")?;
            let rows = match content(record)? {
                None => cx
                    .execute(
                        "DELETE FROM view.acl WHERE tenant = $1 AND target = $2",
                        &[&tenant, &target],
                    )
                    .await
                    .map_err(|e| sql(&e))?,
                Some(v) => {
                    let acl: Acl = cbor::from_value(v.clone()).map_err(|e| e.to_string())?;
                    if acl.target.key() != target {
                        return Err(format!(
                            "acl target `{}` under key `{target}`",
                            acl.target.key()
                        ));
                    }
                    let j = to_jsonb(&v);
                    let restrictions = j
                        .get("restrictions")
                        .cloned()
                        .unwrap_or(serde_json::Value::Object(serde_json::Map::default()));
                    let read_kind = j
                        .get("read_kind")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned);
                    let mut extra = serde_json::Map::new();
                    for k in [
                        "parts",
                        "reserved",
                        "talk",
                        "confidential_talk",
                        "name",
                        "members",
                        "confidential",
                    ] {
                        if let Some(x) = j.get(k) {
                            extra.insert(k.into(), x.clone());
                        }
                    }
                    let extra = (!extra.is_empty()).then_some(serde_json::Value::Object(extra));
                    cx.execute(
                            "INSERT INTO view.acl (tenant, target, restrictions, read_kind, extra, \"offset\")
                             VALUES ($1, $2, $3, $4, $5, $6)
                             ON CONFLICT (tenant, target) DO UPDATE
                             SET restrictions = EXCLUDED.restrictions, read_kind = EXCLUDED.read_kind,
                                 extra = EXCLUDED.extra, \"offset\" = EXCLUDED.\"offset\"",
                            &[&tenant, &target, &restrictions, &read_kind, &extra, &offset_db(record)?],
                        )
                        .await
                        .map_err(|e| sql(&e))?
                }
            };
            // What the ACL hides or shows again is projected accordingly (06 §7.2): a
            // set's members as they were, here, and every target as it now is, below.
            let parsed = scatter_actors::acl::Target::parse(target).ok();
            if let Some(t @ scatter_actors::acl::Target::Set(_)) = &parsed {
                crate::inverse::acl_changed(cx, &tenant, t, false).await?;
            }
            // A set's members, one row each, for the sets-of-a-target lookup (03 §4.14).
            if let Some(scatter_actors::acl::Target::Set(set)) = parsed.clone() {
                set_members(cx, &tenant, set, record).await?;
            }
            if let Some(t) = &parsed {
                crate::inverse::acl_changed(cx, &tenant, t, restricts_read(record)?).await?;
            }
            // Every process's L0 stops serving this tenant's ACLs and sets as of the old
            // epoch when this commits (03 §12.2; 0014 A39).
            crate::common::bump_l0_epoch(&*cx, &tenant).await?;
            let report_key = report_key_of(target);
            if let Some(k) = report_key {
                let h = record.header();
                crate::reports::queue(cx, &tenant, h.partition, h.offset, &[k].into()).await?;
            }
            Ok(Applied::rows(usize::try_from(rows).unwrap_or(0)))
        })
    }

    fn reset<'a>(&'a self, cx: &'a mut PgCx, partition: u64) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            // A tenant's ACLs come from two partitions (its `log` and its `config`; 03 §4.5),
            // and the instance's from the instance `log`: drop only the rows this partition
            // wrote, or resetting one would wipe the other's (a private tenant's restriction
            // with its pages' ACLs, say).
            let info = cx.partition_info(partition).await?;
            let mine = |t: &scatter_actors::acl::Target| {
                use scatter_actors::AclPartition as P;
                match t.partition() {
                    P::TenantLog => !info.tenant.is_empty() && info.name == "log",
                    P::TenantConfig => info.name == "config",
                    P::InstanceLog => info.tenant.is_empty() && info.name == "log",
                }
            };
            let rows = cx
                .query(
                    "SELECT target FROM view.acl WHERE tenant = $1",
                    &[&info.tenant],
                )
                .await
                .map_err(|e| sql(&e))?;
            let mut targets = Vec::new();
            let mut sets = Vec::new();
            for r in rows {
                let key: String = r.get(0);
                let Ok(t) = scatter_actors::acl::Target::parse(&key) else {
                    continue;
                };
                if mine(&t) {
                    if let scatter_actors::acl::Target::Set(s) = t {
                        sets.push(i64::try_from(s).map_err(|e| e.to_string())?);
                    }
                    targets.push(key);
                }
            }
            cx.execute(
                "DELETE FROM view.acl WHERE tenant = $1 AND target = ANY($2)",
                &[&info.tenant, &targets],
            )
            .await
            .map_err(|e| sql(&e))?;
            cx.execute(
                "DELETE FROM view.set_member WHERE tenant = $1 AND set_id = ANY($2)",
                &[&info.tenant, &sets],
            )
            .await
            .map_err(|e| sql(&e))?;
            crate::common::bump_l0_epoch(&*cx, &info.tenant).await?;
            Ok(())
        })
    }
}
