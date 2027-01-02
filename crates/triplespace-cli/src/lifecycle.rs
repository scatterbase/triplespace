//! The other tenant acts, filed and carried out as tenant requests are (0111 §10, A3;
//! 08 §1.4, §6.3, §6.6, §7.5):
//!
//! - **Freezing** a tenant read-only, as for a move, and **unfreezing** it. Every one of the
//!   tenant's record tables gets, or loses, a row-level trigger that refuses inserts
//!   (`log.set_frozen`), so nothing written by any path reaches a frozen tenant's log but the
//!   `key:` record of a rotation, which every tenant's `config` takes (A4); the server answers
//!   its write modules with `readonly` before that.
//! - **Deleting** a tenant: frozen, with the status `deleted` and the time it is erased, the
//!   instance setting `tenants.delete_grace_days` on (90 days by default; 0028 A26), and
//!   **cancelling** a deletion for as long as the tenant is not erased, also once that time
//!   has come (A9). The primary tenant is neither frozen nor deleted (`ts-primary-tenant`,
//!   08 §7.6).
//! - **Erasing** a deleted tenant whose grace period is over, on the provisioner's pass,
//!   unless a request to cancel its deletion waits: a `tenant/erase` log event, the tenant's
//!   rows in `view` and `ops` deleted, its record tables, log bookkeeping and sequences
//!   dropped (`log.drop_tenant_storage`), its files queued for the blob worker, and the status
//!   `erased`. What it and its accounts have in `private` goes after that (`forget`; A8, A10).
//!   Its slug and host stay used: another tenant takes them only by a request that declares a
//!   new use (08 §1.1; A6).
//! - **Accepting the primary role** offered to a tenant: the acceptance, filed by a member of
//!   `owner` on the offered tenant, is checked against an open offer, and the new `primary`
//!   record is appended, attested by the instance with the acceptance as its authority.
//!
//! Each act's outcome is a record in the instance `config` naming the request's offset in
//! `request`: the tenant's next `tenant:` record, with its new `status`, or the `primary`
//! record; a request is done once one names it. This implements 0111 §10 (A11).

use std::time::Duration;

use anyhow::{Context, Result};
use scatter_actors::key::ActorKey;
use scatter_integrity::attest::Authority;
use scatter_log::header::CONFIG_PARTITION;
use scatter_log::registry::PAYLOAD_CONFIG;
use scatter_log_postgres::{log, sequences};
use tokio_postgres::Client;
use triplespace_api_ingest::address::{self, Use};
use triplespace_api_ingest::instance_act::hold_key;
use triplespace_api_ingest::tenant_requests::{self, act};
use triplespace_projections::Farm;
use triplespace_projections::common::PAYLOAD_LOGEVENT;
use triplespace_projections::tenants::{self, TenantEntry};

use crate::common::{draft_attested, now};
use crate::provision::{Outcome, Provisioner, Refusal, Request};
use crate::tenant::{provision, transaction};

/// `tenants.delete_grace_days` when the instance sets none (0028 A26).
pub const DEFAULT_GRACE_DAYS: u64 = 90;

const MICROS_PER_DAY: u64 = 86_400 * 1_000_000;

/// How long the requests that an erasure overtook are given to end, before what they wrote in
/// `private` is deleted: the server reads the registry once for a request, as it begins, so
/// that none begins for the tenant once its record is projected.
pub(crate) const UNDER_WAY: Duration = Duration::from_secs(3);

/// For how long after an erasure every pass deletes what was written in `private` since, in
/// microseconds: a request has no time it must end by. Each pass reads the tables whole for
/// it, so it is not for ever; what comes later still goes when the provisioner next begins.
pub(crate) const STILL_WRITING: u64 = 3_600 * 1_000_000;

/// The tenant's partitions.
async fn partitions_of(client: &Client, slug: &str) -> Result<Vec<i64>> {
    Ok(scatter_log_postgres::registry::of_tenant(client, slug)
        .await?
        .iter()
        .map(|r| scatter_log_postgres::ids::partition_to_db(r.partition))
        .collect())
}

/// The tenant's `tenant:` record content, as the log has it, with its offset: the next one is
/// made from it, and a tenant is erased by it, both for good.
async fn tenant_config(client: &Client, slug: &str) -> Result<Option<(u64, serde_json::Value)>> {
    tenants::recorded_at(client, slug)
        .await
        .map_err(anyhow::Error::msg)
}

/// Says that nothing registers the wiki whose partitions the log has under `slug`, where that
/// is so (01 §8.3; 0111 A11): the log has no `tenant:` record of it, and the newest it has of
/// the slug, if any, is of a wiki that had it before and is erased. Such a record decides
/// nothing of this one.
pub(crate) async fn unregistered(client: &Client, slug: &str) -> Result<Option<String>> {
    if partitions_of(client, slug).await?.is_empty() {
        return Ok(None);
    }
    let occupant = address::occupant(client, slug)
        .await
        .map_err(anyhow::Error::msg)?;
    let registered = tenant_config(client, slug)
        .await?
        .and_then(|(_, config)| TenantEntry::from_config(slug.to_owned(), &config))
        .is_some_and(|t| t.status != "erased" && occupant.is_none_or(|o| o == t.issuer));
    Ok((!registered).then(|| {
        format!(
            "the log has lost the record that registers the wiki `{slug}`. What the wiki holds \
             is still there and is kept, and no server serves it without that record, which a \
             backup from before the loss may still have"
        )
    }))
}

/// The instance's grace period for a deleted tenant, in days.
async fn grace_days(client: &Client) -> Result<u64> {
    let (settings, _) = triplespace_accounts::settings::load(client, None)
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(settings
        .value("tenants.delete_grace_days")
        .and_then(|v| v.as_u64())
        .unwrap_or(DEFAULT_GRACE_DAYS))
}

/// Whether `actor` is a member of `owner` on `slug`, and one of its own accounts.
async fn owner_of_tenant(client: &Client, slug: &str, actor: &str) -> Result<bool> {
    let Some(t) = tenants::tenant(client, slug).await? else {
        return Ok(false);
    };
    if ActorKey::parse(actor).ok().map(|k| k.issuer().to_string()) != Some(t.issuer) {
        return Ok(false);
    }
    Ok(triplespace_projections::queries::actors::is_owner(client, slug, actor).await?)
}

/// How long a change to the record tables waits for those that have them open. Whoever asks
/// for the log meanwhile waits behind it.
const AT_MOST: &str = "2s";

/// Has the rest of the transaction wait for a lock no longer than [`AT_MOST`]. Dropping a
/// tenant's record tables waits until no transaction has the log open, a backup's included,
/// and every reader and writer of the log queues behind it; taking the refusing trigger off
/// waits for those that have the tenant's own tables open (08 §6.6; 0111 A5). What gives
/// up has done nothing, and is asked for again ([`in_use`]).
async fn at_most(client: &Client) -> Result<()> {
    client
        .batch_execute(&format!("SET LOCAL lock_timeout = '{AT_MOST}'"))
        .await?;
    Ok(())
}

/// Whether `e` is that of a unit of work that gave up waiting ([`at_most`]), nothing of
/// which was done.
pub(crate) fn in_use(e: &anyhow::Error) -> bool {
    e.chain()
        .filter_map(|e| e.downcast_ref::<tokio_postgres::Error>())
        .any(|e| e.code() == Some(&tokio_postgres::error::SqlState::LOCK_NOT_AVAILABLE))
}

/// Says that what was to be done to `slug` waits for the next look.
pub(crate) fn say_in_use(what: &str, slug: &str) {
    eprintln!(
        "provisioner: {what} of `{slug}` waits: a transaction has the log open, as a backup \
         does. It is tried again."
    );
}

/// Attaches or drops the refusing trigger on every record table of the tenant.
async fn set_frozen(client: &Client, slug: &str, frozen: bool) -> Result<()> {
    for p in partitions_of(client, slug).await? {
        client
            .execute(
                &format!("SELECT {}($1, $2)", triplespace_db::grants::SET_FROZEN),
                &[&p, &frozen],
            )
            .await?;
    }
    Ok(())
}

/// Freezes the record tables of every tenant its `tenant:` record says is frozen or
/// deleted, and returns their slugs. The trigger is the database's and no record of the log,
/// so a restored database has none until this is run on it (01 §8.2; 0103 A19).
pub(crate) async fn freeze_as_recorded(client: &Client) -> Result<Vec<String>> {
    let frozen: Vec<String> = tenants::tenants(client)
        .await?
        .into_iter()
        .filter(|t| t.status != "active")
        .map(|t| t.slug)
        .collect();
    for slug in &frozen {
        set_frozen(client, slug, true).await?;
    }
    Ok(frozen)
}

impl Provisioner {
    /// Checks a request for an act other than creation and carries it out, or refuses it.
    pub(crate) async fn carry_out_act(
        &self,
        client: &Client,
        farm: &Farm,
        request: &Request,
    ) -> Result<Outcome> {
        if let Err(refusal) = self.check_act(client, request).await? {
            return self.refuse(client, farm, request, refusal).await;
        }
        let ask = &request.ask;
        let t = now();
        transaction(client, async {
            hold_key(client, &self.key).await?;
            match ask.act() {
                act::FREEZE => {
                    set_frozen(client, &ask.slug, true).await?;
                    self.set_status(client, farm, request, "frozen", None, t)
                        .await
                }
                act::UNFREEZE | act::UNDELETE => {
                    at_most(client).await?;
                    set_frozen(client, &ask.slug, false).await?;
                    self.set_status(client, farm, request, "active", None, t)
                        .await
                }
                act::DELETE => {
                    // Freezing waits for the tenant's own writers and shuts nobody else out,
                    // for as long as it takes. Freezing again shuts readers out.
                    let frozen = tenants::tenant(client, &ask.slug).await?;
                    if frozen.is_some_and(|t| t.status != "active") {
                        at_most(client).await?;
                    }
                    set_frozen(client, &ask.slug, true).await?;
                    let erase_after = t + grace_days(client).await? * MICROS_PER_DAY;
                    self.set_status(client, farm, request, "deleted", Some(erase_after), t)
                        .await
                }
                act::ACCEPT_PRIMARY => self.accept_primary(client, farm, request, t).await,
                other => anyhow::bail!("`{other}` is no act"),
            }
        })
        .await?;
        self.project(farm, &[CONFIG_PARTITION]).await?;
        Ok(Outcome::Carried(ask.act().to_string()))
    }

    /// The checks of an act (0111 §10; 08 §6.3, §6.6, §7.5, §7.6).
    async fn check_act(
        &self,
        client: &Client,
        request: &Request,
    ) -> Result<std::result::Result<(), Refusal>> {
        let ask = &request.ask;
        let actor = request.actor.as_deref();
        let primary = tenants::primary(client).await?;
        let Some(tenant) = tenant_config(client, &ask.slug)
            .await?
            .and_then(|(_, config)| TenantEntry::from_config(ask.slug.clone(), &config))
        else {
            return Ok(Err(Refusal(
                "ts-tenant-invalid",
                format!("no tenant `{}`", ask.slug),
            )));
        };
        if ask.act() == act::ACCEPT_PRIMARY {
            if !matches!(actor, Some(a) if owner_of_tenant(client, &ask.slug, a).await?) {
                return Ok(Err(Refusal(
                    "ts-not-entitled",
                    format!(
                        "only a member of `owner` on `{}` accepts its offer",
                        ask.slug
                    ),
                )));
            }
            let open = tenant_requests::open_offers(client, now())
                .await
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            if !open
                .iter()
                .any(|o| Some(o.offset) == ask.offer && o.tenant == ask.slug)
            {
                return Ok(Err(Refusal(
                    "ts-no-offer",
                    format!("no open offer of the primary role names `{}`", ask.slug),
                )));
            }
            if primary.as_deref() == Some(ask.slug.as_str()) {
                return Ok(Err(Refusal(
                    "ts-tenant-state",
                    format!("`{}` is the primary tenant already", ask.slug),
                )));
            }
            return Ok(Ok(()));
        }
        if !self.entitled(client, actor).await? {
            return Ok(Err(Refusal(
                "ts-not-entitled",
                format!(
                    "{} does not hold `{}` on the primary tenant",
                    actor.unwrap_or("the filer"),
                    tenant_requests::RIGHT
                ),
            )));
        }
        if let Some(why) = unregistered(client, &ask.slug).await? {
            return Ok(Err(Refusal("ts-tenant-state", why)));
        }
        if matches!(ask.act(), act::FREEZE | act::DELETE)
            && primary.as_deref() == Some(ask.slug.as_str())
        {
            return Ok(Err(Refusal(
                "ts-primary-tenant",
                format!(
                    "`{}` is the primary tenant; transfer the role first",
                    ask.slug
                ),
            )));
        }
        let status = tenant.status.as_str();
        let allowed = match ask.act() {
            act::FREEZE => status == "active",
            act::UNFREEZE => status == "frozen",
            act::DELETE => matches!(status, "active" | "frozen"),
            // However late: what is not erased yet can still be kept (A9).
            act::UNDELETE => status == "deleted",
            _ => false,
        };
        if !allowed {
            return Ok(Err(Refusal(
                "ts-tenant-state",
                format!(
                    "`{}` is {status}; it cannot be asked to {}",
                    ask.slug,
                    ask.act()
                ),
            )));
        }
        Ok(Ok(()))
    }

    /// Appends the tenant's next `tenant:` record: what it held, with `status`, the request
    /// it carries out, and for a deleted tenant when it is erased.
    async fn set_status(
        &self,
        client: &Client,
        farm: &Farm,
        request: &Request,
        status: &str,
        erase_after: Option<u64>,
        t: u64,
    ) -> Result<()> {
        let slug = &request.ask.slug;
        let (_, mut config) = tenant_config(client, slug)
            .await?
            .with_context(|| format!("no `tenant:` record for `{slug}`"))?;
        config["status"] = serde_json::json!(status);
        config["request"] = serde_json::json!(request.authority.offset);
        match erase_after {
            Some(e) => config["erase_after"] = serde_json::json!(e),
            None => {
                if let Some(o) = config.as_object_mut() {
                    o.remove("erase_after");
                }
            }
        }
        let d = draft_attested(
            PAYLOAD_CONFIG,
            &tenant_requests::key(slug),
            &config,
            Some(&format!("tenant {}", request.ask.act())),
            t,
            provision(&self.key, farm, &request.authority),
        )?;
        log::append(client, CONFIG_PARTITION, d, &*crate::common::rules()).await?;
        Ok(())
    }

    /// Appends the new `primary` record, naming the offer and the acceptance (08 §7.5).
    async fn accept_primary(
        &self,
        client: &Client,
        farm: &Farm,
        request: &Request,
        t: u64,
    ) -> Result<()> {
        let record = serde_json::json!({
            "kind": "primary", "slug": request.ask.slug,
            "offer": request.ask.offer, "request": request.authority.offset,
        });
        let d = draft_attested(
            PAYLOAD_CONFIG,
            "primary",
            &record,
            Some("primary transfer"),
            t,
            provision(&self.key, farm, &request.authority),
        )?;
        log::append(client, CONFIG_PARTITION, d, &*crate::common::rules()).await?;
        Ok(())
    }

    /// Erases every deleted tenant whose grace period is over (08 §6.6), and returns which it
    /// erased and which wait, and why. One whose tables a transaction has open is left for the
    /// next look, as is one whose deletion a request that waits would cancel, one that the
    /// records left in the log may misstate ([`doubted`]), and all where the provisioner
    /// may not write `private`: none would be whole.
    pub(crate) async fn erase_due(
        &self,
        client: &Client,
        farm: &Farm,
    ) -> Result<Vec<(String, Outcome)>> {
        let due: Vec<(String, u64)> =
            triplespace_projections::queries::registry::tenants_due_for_erasure(
                client,
                i64::try_from(now()).unwrap_or(i64::MAX),
            )
            .await?
            .into_iter()
            .map(|(code, request)| (code, u64::try_from(request).unwrap_or(0)))
            .collect();
        let mut out = Vec::new();
        let waits = |slug: &str, why: String| (slug.to_owned(), Outcome::Waits(why));
        for (slug, request) in due {
            // The registry finds them, and the log says whether this one is still deleted by
            // that request: one undeleted or erased since may not be projected yet.
            let (at, config) = tenant_config(client, &slug).await?.unwrap_or_default();
            if config["status"] != "deleted" || config["request"] != request {
                continue;
            }
            let Some(tenant) = TenantEntry::from_config(slug.clone(), &config) else {
                continue;
            };
            if let Some(why) = doubted(client, &slug, at, request).await? {
                out.push(waits(&slug, format!("its erasure, which is due: {why}")));
                continue;
            }
            if !self.writes_private().await? {
                out.push(waits(
                    &slug,
                    format!("its erasure, which is due: {NO_PRIVATE}"),
                ));
                continue;
            }
            match self.erase(client, farm, &tenant, request).await {
                Err(e) if in_use(&e) => say_in_use("the erasure", &slug),
                Err(e) => return Err(e),
                Ok(true) => out.push((slug, Outcome::Erased)),
                Ok(false) => out.push(waits(
                    &slug,
                    "its erasure, which is due: a request to cancel its deletion waits".into(),
                )),
            }
        }
        Ok(out)
    }

    /// Erases one deleted tenant: the `tenant/erase` record, its rows, its storage, and the
    /// status `erased`. Returns whether it did: not where a request to cancel the deletion
    /// waits (0111 A9).
    ///
    /// All of it is one unit of work, so that a tenant whose erasure is put off is whole, and
    /// its deletion can still be cancelled. What it has in `private` is deleted on another
    /// connection, and so only once this is done: [`Provisioner::pass`] does it (A10).
    async fn erase(
        &self,
        client: &Client,
        farm: &Farm,
        tenant: &TenantEntry,
        request: u64,
    ) -> Result<bool> {
        let slug = tenant.slug.as_str();
        let instance_log = crate::provision::instance_log(client).await?;
        let leaf = scatter_log_postgres::reads::leaf_at(client, instance_log, request)
            .await?
            .context("the request's record has no row")?;
        let authority = Authority {
            partition: instance_log,
            offset: request,
            leaf,
        };
        let partitions = partitions_of(client, slug).await?;
        let t = now();
        // Its tables are frozen already. Freezing them again takes each alone for a moment,
        // which a backup that has them open stops, before their rows' deletion is for nothing.
        transaction(client, async {
            at_most(client).await?;
            set_frozen(client, slug, true).await
        })
        .await?;
        let erased = transaction(client, async {
            hold_key(client, &self.key).await?;
            // A request is filed in this log, so that one filed before this lock is seen here,
            // and one filed after it finds the tenant erased.
            log::lock_partition(client, instance_log).await?;
            if tenant_requests::cancellation_waits(client, slug, request)
                .await
                .map_err(anyhow::Error::msg)?
            {
                return Ok(false);
            }
            let event = serde_json::json!({
                "type": "tenant", "action": "erase", "time": t,
                "target": {"kind": "record", "partition": instance_log, "offset": request},
                "params": {"slug": slug, "partitions": partitions.len()},
            });
            let mut d = draft_attested(
                PAYLOAD_LOGEVENT,
                &tenant_requests::key(slug),
                &event,
                Some("the grace period of a deleted tenant is over"),
                t,
                provision(&self.key, farm, &authority),
            )?;
            d.logid = Some(
                sequences::next(client, sequences::INSTANCE, &sequences::Sequence::Log).await?,
            );
            log::append(client, instance_log, d, &*crate::common::rules()).await?;
            let stored = triplespace_projections::files::may_have_stored(client, slug)
                .await
                .map_err(anyhow::Error::msg)?;
            delete_rows(client, &["view", "ops"], slug, &partitions).await?;
            // The rows keyed by blob scope, which have no tenant column; the blob worker
            // deletes the scope's bytes once nothing names it (0039 A26), and until it has,
            // a row says so, for which a new use of the slug waits (0111 A6). A tenant that
            // had no files leaves none, so that nothing waits where no worker runs.
            triplespace_projections::files::forget_scope(client, slug)
                .await
                .map_err(anyhow::Error::msg)?;
            if stored {
                triplespace_projections::files::queue_scope(client, slug)
                    .await
                    .map_err(anyhow::Error::msg)?;
            }
            at_most(client).await?;
            client
                .execute(
                    &format!("SELECT {}($1)", triplespace_db::grants::DROP_TENANT_STORAGE),
                    &[&slug],
                )
                .await?;
            let request = Request {
                authority,
                actor: None,
                ask: tenant_requests::Ask::on(act::DELETE, slug),
            };
            self.set_status(client, farm, &request, "erased", None, t)
                .await?;
            Ok(true)
        })
        .await?;
        if erased {
            self.project(farm, &[CONFIG_PARTITION]).await?;
        }
        Ok(erased)
    }
}

/// Why a tenant that its newest `tenant:` record, at offset `at` of the instance `config`,
/// says was deleted by the request at `request` is not to be erased by it, where the log
/// has lost records (01 §8.3; 0111 A11): a later record may have cancelled the deletion,
/// or registered the wiki that has the slug by now, and an erasure takes whatever stands
/// under the slug. Where nothing stands there, the tenant was erased, and doing it again
/// takes nothing and puts the record of it back.
async fn doubted(client: &Client, slug: &str, at: u64, request: u64) -> Result<Option<String>> {
    let log = crate::provision::instance_log(client).await?;
    if scatter_log_postgres::reads::leaf_at(client, log, request)
        .await?
        .is_none()
    {
        return Ok(Some(format!(
            "the log has lost the request that deleted it, on whose authority it would be \
             erased. {ANEW}"
        )));
    }
    if partitions_of(client, slug).await?.is_empty() {
        return Ok(None);
    }
    if let Some(why) = unregistered(client, slug).await? {
        return Ok(Some(why));
    }
    let lost = scatter_log_postgres::reads::lost_since(client, CONFIG_PARTITION, at + 1).await?;
    Ok(lost.then(|| {
        format!(
            "the log has lost records that were written after the one that deleted it, and \
             one of them may have cancelled that. {ANEW}"
        )
    }))
}

/// How an operator has a tenant erased whose deletion the log leaves in doubt.
const ANEW: &str = "To have it erased, cancel its deletion and then delete it again";

/// Why what a provisioner cannot do without writing `private` waits.
pub(crate) const NO_PRIVATE: &str = "the login given may not write the accounts' private tables; \
     give the provisioner the accounts service's login (--accounts-database)";

/// Whether the login of `accounts` may write every table of `private`.
pub(crate) async fn writes_private(accounts: &Client) -> Result<bool> {
    Ok(accounts
        .query_one(
            "SELECT has_schema_privilege('private', 'USAGE')
                    AND coalesce(bool_and(has_table_privilege(c.oid, 'SELECT')
                                          AND has_table_privilege(c.oid, 'INSERT')
                                          AND has_table_privilege(c.oid, 'UPDATE')
                                          AND has_table_privilege(c.oid, 'DELETE')), true)
             FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE n.nspname = 'private' AND c.relkind IN ('r', 'p')",
            &[],
        )
        .await?
        .get(0))
}

/// Says that rows of erased wikis stay in `private`, and why.
pub(crate) fn left(e: &anyhow::Error) -> String {
    format!("private rows of erased wikis may be left: {e:#}")
}

/// Deletes from `private` what belongs to an account and says no tenant: the rows whose
/// account key has one of `issuers` for its issuer code, in the tables that
/// `private-tables.toml` says hold one (`erase_tenant`). Returns how many went. A tenant's
/// accounts are those of its issuer code, which no other tenant ever has (08 §1.2); a farm
/// account's is the farm's, and a login's rows are under the login's ID, so both stay.
///
/// It fails for a login that may not delete them, where [`delete_rows`] finds no table and
/// does nothing.
pub(crate) async fn delete_accounts(accounts: &Client, issuers: &[String]) -> Result<u64> {
    let mut gone = 0;
    for (table, column) in triplespace_db::stores::actor_key_columns()? {
        gone += accounts
            .execute(
                &format!(
                    "DELETE FROM \"private\".\"{table}\" WHERE split_part(\"{column}\", ':', 1) = ANY($1)"
                ),
                &[&issuers],
            )
            .await
            .context(
                "delete the private rows of an erased wiki's accounts, as the login of the \
                 accounts service (--accounts-database)",
            )?;
    }
    Ok(gone)
}

/// Deletes what is left in `private` of every tenant that the log says is erased, however
/// long ago (`forget`), and returns how many rows went.
///
/// # Errors
///
/// The database's, or an undecodable record.
pub async fn forget_erased(client: &Client) -> Result<u64> {
    let erased = address::erased(client, 0)
        .await
        .map_err(anyhow::Error::msg)?;
    forget(client, erased).await
}

/// Deletes what is left in `private` of `erased` tenants: a tenant erased before its accounts'
/// rows went with it, a backup of one, and a request that was being answered as the tenant was
/// erased all leave some (08 §6.6; 0111 A8). Returns how many went.
///
/// An account's rows are found by its issuer code, which no later tenant has. What says the
/// slug alone goes only while no tenant has the slug, or it may be the later one's. What
/// another tenant's account or the farm's has of a record that went with a tenant and says no
/// tenant, a notification, is found by the record's partition, which is gone (A10). Each statement asks
/// the log for itself, so this needs no lock, and a rebuild that is replaying the registry
/// misleads it in nothing.
///
/// # Errors
///
/// The database's, or that the login may not write `private`.
pub(crate) async fn forget(accounts: &Client, erased: Vec<Use>) -> Result<u64> {
    if erased.is_empty() {
        return Ok(0);
    }
    if !writes_private(accounts).await? {
        anyhow::bail!(NO_PRIVATE);
    }
    let (slugs, issuers): (Vec<String>, Vec<String>) =
        erased.into_iter().map(|u| (u.slug, u.issuer)).unzip();
    let mut gone = delete_accounts(accounts, &issuers).await?;
    let of_accounts = triplespace_db::stores::actor_key_columns()?;
    for (schema, table, by_tenant, by_partition) in scoped(accounts, &["private"]).await? {
        if by_tenant {
            gone += accounts
                .execute(
                    &format!(
                        "DELETE FROM \"{schema}\".\"{table}\" x
                          WHERE x.tenant = ANY($1) AND NOT {}",
                        scatter_log_postgres::registry::in_use("x.tenant")
                    ),
                    &[&slugs],
                )
                .await?;
        }
        // Never a login, which has a record too and is the instance's; nor what says its
        // tenant, which went by that: of a wiki that stands, the log may have lost the
        // partition (A11).
        if by_partition && !by_tenant && of_accounts.iter().any(|(t, _)| *t == table) {
            gone += accounts
                .execute(
                    &format!(
                        "DELETE FROM \"{schema}\".\"{table}\" x WHERE NOT {}",
                        scatter_log_postgres::registry::exists("x.\"partition\"")
                    ),
                    &[],
                )
                .await?;
        }
    }
    Ok(gone)
}

/// What [`forget_erased`] did, as a command says it.
pub(crate) fn forgotten(gone: u64) -> String {
    format!("deleted {gone} private rows that erased wikis had left")
}

/// The tables of `schemas` with a `tenant` or a `partition` column: the schema, the table,
/// and whether it has each. Found from the catalogue, so a table added later is covered.
async fn scoped(client: &Client, schemas: &[&str]) -> Result<Vec<(String, String, bool, bool)>> {
    let tables = client
        .query(
            "SELECT c.table_schema, c.table_name,
                    bool_or(c.column_name = 'tenant'), bool_or(c.column_name = 'partition')
             FROM information_schema.columns c
             JOIN information_schema.tables t
               ON t.table_schema = c.table_schema AND t.table_name = c.table_name
             WHERE c.table_schema = ANY($1) AND t.table_type = 'BASE TABLE'
               AND c.column_name IN ('tenant', 'partition')
             GROUP BY 1, 2",
            &[&schemas],
        )
        .await?;
    Ok(tables
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
        .collect())
}

/// Deletes the tenant's rows from every table in `schemas` with a `tenant` or a `partition`
/// column ([`scoped`]): by tenant, and by the tenant's partitions.
pub(crate) async fn delete_rows(
    client: &Client,
    schemas: &[&str],
    slug: &str,
    partitions: &[i64],
) -> Result<()> {
    for (schema, table, by_tenant, by_partition) in scoped(client, schemas).await? {
        if by_tenant {
            client
                .execute(
                    &format!("DELETE FROM \"{schema}\".\"{table}\" WHERE tenant = $1"),
                    &[&slug],
                )
                .await?;
        }
        if by_partition && !partitions.is_empty() {
            client
                .execute(
                    &format!("DELETE FROM \"{schema}\".\"{table}\" WHERE \"partition\" = ANY($1)"),
                    &[&partitions],
                )
                .await?;
        }
    }
    Ok(())
}
