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
//!   **cancelling** a deletion before then. The primary tenant is neither frozen nor deleted
//!   (`ts-primary-tenant`, 08 §7.6).
//! - **Erasing** a deleted tenant whose grace period is over, on the provisioner's pass: a
//!   `tenant/erase` log event, the tenant's rows in `view`, `ops` and `private` deleted, its
//!   record tables, log bookkeeping and sequences dropped (`log.drop_tenant_storage`), its
//!   files queued for the blob worker, and the status `erased`. Its slug and host stay used:
//!   another tenant takes them only by a request that declares a new use (08 §1.1; A6).
//! - **Accepting the primary role** offered to a tenant: the acceptance, filed by a member of
//!   `owner` on the offered tenant, is checked against an open offer, and the new `primary`
//!   record is appended, attested by the instance with the acceptance as its authority.
//!
//! Each act's outcome is a record in the instance `config` naming the request's offset in
//! `request`: the tenant's next `tenant:` record, with its new `status`, or the `primary`
//! record; a request is done once one names it. This implements 0111 §10 (A7).

use anyhow::{Context, Result};
use scatter_actors::key::ActorKey;
use scatter_integrity::attest::Authority;
use scatter_log::header::CONFIG_PARTITION;
use scatter_log::registry::PAYLOAD_CONFIG;
use scatter_log_postgres::{log, sequences};
use tokio_postgres::Client;
use triplespace_api_ingest::instance_act::hold_key;
use triplespace_api_ingest::tenant_requests::{self, act};
use triplespace_projections::Farm;
use triplespace_projections::common::PAYLOAD_LOGEVENT;
use triplespace_projections::tenants::{self, TenantEntry};

use crate::common::{connect, connect_to_log, draft_attested, now};
use crate::provision::{Outcome, Provisioner, Refusal, Request};
use crate::tenant::{project, provision, transaction};

/// `tenants.delete_grace_days` when the instance sets none (0028 A26).
pub const DEFAULT_GRACE_DAYS: u64 = 90;

const MICROS_PER_DAY: u64 = 86_400 * 1_000_000;

/// The tenant's partitions.
async fn partitions_of(client: &Client, slug: &str) -> Result<Vec<i64>> {
    Ok(scatter_log_postgres::registry::of_tenant(client, slug)
        .await?
        .iter()
        .map(|r| scatter_log_postgres::ids::partition_to_db(r.partition))
        .collect())
}

/// The tenant's `tenant:` record content, as the log has it: the next one is made from it,
/// and a tenant is erased by it, both for good.
async fn tenant_config(client: &Client, slug: &str) -> Result<Option<serde_json::Value>> {
    tenants::recorded(client, slug)
        .await
        .map_err(anyhow::Error::msg)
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
        let projector = connect_to_log(&self.accounts_database).await?;
        project(
            &self.accounts_database,
            farm,
            projector,
            &[CONFIG_PARTITION],
        )
        .await?;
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
            .and_then(|config| TenantEntry::from_config(ask.slug.clone(), &config))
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
            act::UNDELETE => status == "deleted" && tenant.erase_after.is_some_and(|e| e > now()),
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
        let mut config = tenant_config(client, slug)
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

    /// Erases every deleted tenant whose grace period is over (08 §6.6), returning their
    /// slugs. One whose tables a transaction has open is left for the next look.
    pub(crate) async fn erase_due(&self, client: &Client, farm: &Farm) -> Result<Vec<String>> {
        let due: Vec<(String, u64)> =
            triplespace_projections::queries::registry::tenants_due_for_erasure(
                client,
                i64::try_from(now()).unwrap_or(i64::MAX),
            )
            .await?
            .into_iter()
            .map(|(code, request)| (code, u64::try_from(request).unwrap_or(0)))
            .collect();
        let mut erased = Vec::new();
        for (slug, request) in due {
            // The registry finds them, and the log says whether this one is still deleted by
            // that request: one undeleted or erased since may not be projected yet.
            let config = tenant_config(client, &slug).await?.unwrap_or_default();
            if config["status"] != "deleted" || config["request"] != request {
                continue;
            }
            match self.erase(client, farm, &slug, request).await {
                Err(e) if in_use(&e) => say_in_use("the erasure", &slug),
                done => {
                    done?;
                    erased.push(slug);
                }
            }
        }
        Ok(erased)
    }

    /// Erases one deleted tenant: the `tenant/erase` record, its rows, its storage, and the
    /// status `erased`.
    async fn erase(&self, client: &Client, farm: &Farm, slug: &str, request: u64) -> Result<()> {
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
        // The tenant's private rows, on the accounts service's connection.
        let accounts = connect(&self.accounts_database).await?;
        delete_rows(&accounts, &["private"], slug, &partitions).await?;
        transaction(client, async {
            hold_key(client, &self.key).await?;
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
                .await
        })
        .await?;
        let projector = connect_to_log(&self.accounts_database).await?;
        project(
            &self.accounts_database,
            farm,
            projector,
            &[CONFIG_PARTITION],
        )
        .await?;
        Ok(())
    }
}

/// Deletes the tenant's rows from every table in `schemas` with a `tenant` or a `partition`
/// column: by tenant, and by the tenant's partitions. Found from the catalogue, so a table
/// added later is covered.
pub(crate) async fn delete_rows(
    client: &Client,
    schemas: &[&str],
    slug: &str,
    partitions: &[i64],
) -> Result<()> {
    let schemas: Vec<String> = schemas.iter().map(|s| (*s).to_string()).collect();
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
    for row in &tables {
        let schema: String = row.get(0);
        let table: String = row.get(1);
        let by_tenant: bool = row.get(2);
        let by_partition: bool = row.get(3);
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
