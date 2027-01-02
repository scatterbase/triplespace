//! Tenant requests and the provisioner (0111 §2–§6; 08 §1.4).
//!
//! **A request** is a `tenant/request` log event in the instance `log`, attested by the
//! operator who filed it, an actor of the primary tenant holding `ts-createtenant`. It is
//! keyed `tenant:{slug}`. Its `params` hold only the slug and the base, which the activity
//! projection serves with the instance `log`'s other public events; the wiki's name, the
//! owner and the owner login source are under `request`, which nothing projects (0111 A1).
//!
//! **The provisioner** finds the requests that are neither carried out nor refused, checks
//! each (0111 §4), and carries it out: the tenant is created as `tenant create` always
//! created one, except that its `tenant:` record is attested by the instance with the
//! request as authority and names the request's offset, which is how a request already
//! carried out is recognised. A refused request gets a `tenant/refuse` log event under the
//! same key, attested by the instance with the request as authority, whose target is the
//! request and whose `params.reason` is the refusal's code. When the request names an
//! owner login source, the new owner account is bound to that account's login (0111 §5),
//! through the accounts service's connection, which may write `private`.
//!
//! `triplespace provision` runs it: a pass over the pending requests whenever a
//! `NOTIFY ts_tenant_request` arrives, and at least once a minute, under an advisory lock so
//! that two provisioners never work at once (0111 §3); `--once` makes one pass and exits.
//! `tenant create` files a request and carries it out at once in the same process (0111 §6),
//! both under that lock ([`alone`]), so that the service does not take up the request the
//! command is carrying out.
//!
//! This implements 0111 §1; it implements 0111 §2 (A6); with the role and the two functions
//! of `triplespace-db`'s `0041_provision` it implements 0111 §3 (A7). Of 0111 §5 it builds
//! the binding to a named login; the invitation is `triplespace-api-rest`'s.

use std::collections::BTreeSet;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::Args;
use ed25519_dalek::SigningKey;
use scatter_actors::evaluate::instance_rights;
use scatter_actors::key::ActorKey;
use scatter_integrity::attest::Authority;
use scatter_log::header::CONFIG_PARTITION;
use scatter_log_postgres::{log, sequences};
use scatter_projection::Backend as _;
use tokio_postgres::Client;
use triplespace_api_ingest::address::{self, Earlier, Use};
use triplespace_api_ingest::instance_act::{check_key, hold_key};
use triplespace_api_ingest::tenant_requests;
use triplespace_projections::Farm;
use triplespace_projections::common::PAYLOAD_LOGEVENT;
use triplespace_projections::tenants;

use crate::common::{
    connect, connect_to_log, draft_attested, farm_of, listen, now, past_rebuilds, store,
    store_unaddressed, views_whole,
};
use crate::tenant::{
    Attester, Created, Spec, check_base, check_free, create, current_key, host_of, project_over,
    provision, transaction,
};

pub use triplespace_api_ingest::tenant_requests::{Ask, CHANNEL, RIGHT};

/// The advisory lock a provisioner holds while it works (0111 §3): the first eight bytes of
/// `ts_tenant_request` as a number.
pub const LOCK: i64 = 0x7473_5f74_656e_616e;

/// Runs `work` as the one provisioner at work: another, in this process or not, waits until
/// it is done. What `work` waits for must not be another provisioner's to do.
///
/// A rebuild may have begun during the wait, or begin while `work` runs, and what `work`
/// then makes of views that are empty is not its own fault: the refusal is the rebuild's,
/// which [`past_rebuilds`] waits for (0013 A134).
///
/// # Errors
///
/// `work`'s, a rebuild's, or the database's.
pub async fn alone<T>(client: &Client, work: impl Future<Output = Result<T>>) -> Result<T> {
    // On the heap, as in [`transaction`].
    let work = Box::pin(async {
        views_whole(client).await?;
        match work.await {
            Err(e) => match triplespace_db::rebuild::standing(client).await {
                Ok(Some(mark)) => Err(e.context(mark.why())),
                _ => Err(e),
            },
            done => done,
        }
    });
    client
        .execute("SELECT pg_advisory_lock($1)", &[&LOCK])
        .await?;
    let done = work.await;
    let released = client
        .execute("SELECT pg_advisory_unlock($1)", &[&LOCK])
        .await;
    let done = done?;
    released?;
    Ok(done)
}

/// How long the provisioner waits for a notification before it looks anyway.
const IDLE: Duration = Duration::from_mins(1);

/// A request in the instance `log`.
#[derive(Debug, Clone)]
pub struct Request {
    /// Where it is: the instance `log`, its offset and leaf.
    pub authority: Authority,
    /// The operator who filed it, absent if erased.
    pub actor: Option<String>,
    /// What it asks for.
    pub ask: Ask,
}

/// What became of a request.
#[derive(Debug)]
pub enum Outcome {
    /// The tenant was created now.
    Created(Box<Created>),
    /// The request was refused now: the code, and why.
    Refused(String, String),
    /// The request stays pending, and why: nothing was done (0111 A6).
    Waits(String),
    /// It had been carried out or refused already.
    Done,
    /// Another act was carried out now: freeze, unfreeze, delete, undelete or
    /// accept-primary (0111 §10).
    Carried(String),
    /// A deleted tenant whose grace period was over was erased.
    Erased,
}

/// What carrying out a request needs.
#[derive(Debug, Clone)]
pub struct Provisioner {
    /// The URL of the provisioner's own login (`ts_provision`).
    pub database: String,
    /// The URL of the accounts service's login, for the owner's binding and for deleting what
    /// an erased tenant has in `private`.
    pub accounts_database: String,
    /// The instance key, held as the current one by every unit of work that signs with it
    /// (`instance_act::hold_key`; 01 §4.3).
    pub key: SigningKey,
    /// The auth base, `server.auth_base`.
    pub auth_base: Option<String>,
}

/// The instance `log` partition.
pub async fn instance_log(client: &Client) -> Result<u64> {
    Ok(scatter_log_postgres::registry::find(client, None, "log")
        .await?
        .context("the instance has no `log` partition")?
        .partition)
}

/// Files a request as `operator`, announces it, and returns where it is. The caller has
/// checked nothing: the provisioner checks everything (0111 §4).
pub async fn file(
    database: &str,
    operator: &str,
    ask: &Ask,
    reason: Option<&str>,
) -> Result<Authority> {
    let client = connect(database).await?;
    let farm = farm_of(&client).await?;
    let (store, pipeline) = store(database, &farm)?;
    let mut cx = store.begin().await?;
    let filed =
        tenant_requests::file(&store, &pipeline, &mut cx, ask, operator, reason, now()).await?;
    store.commit(cx).await?;
    client.batch_execute(&format!("NOTIFY {CHANNEL}")).await?;
    Ok(Authority {
        partition: filed.partition,
        offset: filed.offset,
        leaf: filed.leaf,
    })
}

/// The requests that are neither carried out nor refused, oldest first.
pub async fn pending(client: &Client) -> Result<Vec<Request>> {
    Ok(tenant_requests::list(client)
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?
        .into_iter()
        .filter(|e| e.state == tenant_requests::State::Pending)
        .map(|e| Request {
            authority: Authority {
                partition: e.filed.partition,
                offset: e.filed.offset,
                leaf: e.filed.leaf,
            },
            actor: e.actor,
            ask: e.ask,
        })
        .collect())
}

async fn done_for(client: &Client, request: &Request) -> Result<bool> {
    tenant_requests::done_for(client, &request.ask, request.authority.offset)
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))
}

/// Why nothing is done for a request that is pending, where the log has lost what it would be
/// judged by (01 §8.3; 0111 A11). It may have been carried out or refused already, and what
/// it asked for undone since: nothing is carried out twice on the word of the records that
/// are left, and nothing refused, which is for good.
async fn held(client: &Client, request: &Request) -> Result<Option<String>> {
    let Authority {
        partition, offset, ..
    } = request.authority;
    let act = request.ask.act();
    if tenant_requests::outcome_lost(client, partition, offset)
        .await
        .map_err(anyhow::Error::msg)?
    {
        if act == tenant_requests::act::CREATE
            && let Some(why) = crate::lifecycle::unregistered(client, &request.ask.slug).await?
        {
            return Ok(Some(why));
        }
        return Ok(Some(format!(
            "request {offset} ({act}): the log has lost records that were written after it, and \
             one of them may say that it was carried out or refused, so nothing is done for it \
             any more. File it again if it is still wanted"
        )));
    }
    let registered = match tenants::primary(client).await? {
        Some(primary) => tenants::issuer_of(client, &primary).await?.is_some(),
        None => false,
    };
    Ok((!registered).then(|| {
        format!(
            "request {offset} ({act}): the log has lost the record that says which wiki is the \
             primary one, or the one that registers it, and without them nobody holds the right \
             to ask for this"
        )
    }))
}

/// A refusal: its code and why.
pub(crate) struct Refusal(pub(crate) &'static str, pub(crate) String);

impl Provisioner {
    /// Carries out every pending request, [`alone`]; returns each request's slug with what
    /// became of it.
    pub async fn pass(&self) -> Result<Vec<(String, Outcome)>> {
        let client = connect(&self.database).await?;
        alone(&client, async {
            let mut out = Vec::new();
            // A provisioner that outlived a rotation of the key stops before it does
            // anything, its requests still pending (0006 A70); each unit of work below
            // checks again under the lock.
            check_key(&client, &self.key).await?;
            self.forget_lately(&client).await;
            for request in pending(&client).await? {
                if let Some(why) = held(&client, &request).await? {
                    out.push((request.ask.slug, Outcome::Waits(why)));
                    continue;
                }
                match self.carry_out(&client, &request).await {
                    // Nothing was done: the request is pending still.
                    Err(e) if crate::lifecycle::in_use(&e) => {
                        crate::lifecycle::say_in_use(request.ask.act(), &request.ask.slug);
                    }
                    outcome => out.push((request.ask.slug.clone(), outcome?)),
                }
            }
            let farm = farm_of(&client).await?;
            let due = self.erase_due(&client, &farm).await?;
            if due.iter().any(|(_, o)| matches!(o, Outcome::Erased)) {
                // What they have in `private`, once the requests that the server was
                // answering for them until now have ended (0111 A8, A10).
                tokio::time::sleep(crate::lifecycle::UNDER_WAY).await;
                self.forget_lately(&client).await;
            }
            out.extend(due);
            Ok(out)
        })
        .await
    }

    /// What a provisioner does once, as it begins: deletes what is left in `private` of every
    /// erased tenant, however long ago it was erased, and says so where there was any.
    ///
    /// # Errors
    ///
    /// The database's.
    pub async fn begin(&self) -> Result<()> {
        let client = connect_to_log(&self.database).await?;
        let erased = address::erased(&client, 0)
            .await
            .map_err(anyhow::Error::msg)?;
        self.forget(erased).await
    }

    /// What every pass does for the tenants that were erased lately, for which a request may
    /// still be under way. A failure is said, and stops nothing: the next pass does it.
    async fn forget_lately(&self, client: &Client) {
        let since = now().saturating_sub(crate::lifecycle::STILL_WRITING);
        let done = async {
            let erased = address::erased(client, since)
                .await
                .map_err(anyhow::Error::msg)?;
            // A login that may not was said as the provisioner began.
            if !erased.is_empty() && self.writes_private().await? {
                self.forget(erased).await?;
            }
            Ok::<_, anyhow::Error>(())
        };
        if let Err(e) = done.await {
            eprintln!("provisioner: {}", crate::lifecycle::left(&e));
        }
    }

    /// [`crate::lifecycle::forget`] on the accounts service's connection, with what it did
    /// said.
    async fn forget(&self, erased: Vec<Use>) -> Result<()> {
        if erased.is_empty() {
            return Ok(());
        }
        let accounts = connect_to_log(&self.accounts_database).await?;
        let gone = crate::lifecycle::forget(&accounts, erased).await?;
        if gone > 0 {
            eprintln!("provisioner: {}", crate::lifecycle::forgotten(gone));
        }
        Ok(())
    }

    /// Whether the login given for the accounts service may write `private`. Without it an
    /// erasure, and a request that needs `private`, wait, and the rest goes on.
    pub(crate) async fn writes_private(&self) -> Result<bool> {
        let accounts = connect_to_log(&self.accounts_database).await?;
        crate::lifecycle::writes_private(&accounts).await
    }

    /// Projects what the provisioner wrote, the partitions of `first` first, on the accounts
    /// service's connection: the pipeline ends in addressing, which writes `private.inbox`,
    /// as the server's does on a login that may (0013 §4). A login that may not addresses
    /// nothing, and the server does, as it does behind every write.
    pub(crate) async fn project(&self, farm: &Farm, first: &[u64]) -> Result<()> {
        let projector = connect_to_log(&self.accounts_database).await?;
        let stores = if crate::lifecycle::writes_private(&projector).await? {
            store(&self.accounts_database, farm)?
        } else {
            store_unaddressed(&self.accounts_database, farm)?
        };
        // On the heap, as in [`transaction`].
        Box::pin(project_over(stores, projector, first)).await
    }

    /// Checks a request and carries it out, or refuses it (0111 §4). The caller is
    /// [`alone`].
    pub async fn carry_out(&self, client: &Client, request: &Request) -> Result<Outcome> {
        if done_for(client, request).await? {
            return Ok(Outcome::Done);
        }
        let farm = farm_of(client).await?;
        if request.ask.act() != tenant_requests::act::CREATE {
            return self.carry_out_act(client, &farm, request).await;
        }
        match self.check(client, &farm, request).await? {
            Err(refusal) => self.refuse(client, &farm, request, refusal).await,
            Ok((spec, earlier)) => {
                if triplespace_projections::files::scope_waits(client, &spec.slug)
                    .await
                    .map_err(anyhow::Error::msg)?
                {
                    return Ok(Outcome::Waits(format!(
                        "the files of the erased wiki that had the slug `{}` are still being \
                         deleted, which a running server does within minutes",
                        spec.slug
                    )));
                }
                if (earlier.slug.is_some() || request.ask.owner_login_source.is_some())
                    && !self.writes_private().await?
                {
                    return Ok(Outcome::Waits(crate::lifecycle::NO_PRIVATE.to_owned()));
                }
                // Where the one before it was still being answered as it was erased.
                self.forget(earlier.slug.iter().cloned().collect()).await?;
                let t = now();
                let created = transaction(client, async {
                    hold_key(client, &self.key).await?;
                    // As [`Self::refuse`] asks it again.
                    if done_for(client, request).await? {
                        return Ok(None);
                    }
                    let by = Attester::Request(request.authority);
                    create(client, &self.key, &farm, &spec, &by, &earlier, t)
                        .await
                        .map(Some)
                })
                .await?;
                let Some(created) = created else {
                    return Ok(Outcome::Done);
                };
                // The request is carried out, and is not looked at again: where a rebuild
                // has begun since, what is left of it waits for its end (0013 A134).
                past_rebuilds("provisioner", &self.database, async || {
                    self.project(&farm, &[CONFIG_PARTITION, created.config])
                        .await?;
                    if let Some(source) = &request.ask.owner_login_source
                        && let Err(e) = self.bind_owner(client, &farm, &created, source, t).await
                    {
                        // It finds the login by the views, which a rebuild that has begun
                        // since has emptied.
                        views_whole(client).await?;
                        return Err(e);
                    }
                    Ok(())
                })
                .await?;
                Ok(Outcome::Created(Box::new(created)))
            }
        }
    }

    /// The checks of 0111 §4, in order; on success the spec to create, and who had its
    /// address before.
    async fn check(
        &self,
        client: &Client,
        farm: &Farm,
        request: &Request,
    ) -> Result<std::result::Result<(Spec, Earlier), Refusal>> {
        // 1. The operator holds `ts-createtenant` on the primary tenant.
        if !self.entitled(client, request.actor.as_deref()).await? {
            return Ok(Err(Refusal(
                "ts-not-entitled",
                format!(
                    "{} does not hold `{RIGHT}` on the primary tenant",
                    request.actor.as_deref().unwrap_or("the filer")
                ),
            )));
        }
        // 2. The slug and the base, and the auth base a second tenant needs.
        let ask = &request.ask;
        if let Some(name) = &ask.name
            && let Err(e) = triplespace_accounts::settings::plan::check_site_name(name)
        {
            return Ok(Err(Refusal("ts-tenant-invalid", format!("the name: {e}"))));
        }
        let spec = Spec {
            slug: ask.slug.clone(),
            base: ask.base.clone(),
            name: ask.name.clone(),
            adopt: ask.adopt.clone(),
            owner: ask.owner_id,
            owner_name: ask.owner_name.clone(),
        };
        let auth_base = self.auth_base.as_deref().filter(|a| !a.is_empty());
        if let Err(e) = check_auth_base(client, farm, auth_base).await? {
            return Ok(Err(Refusal("ts-auth-base-required", e)));
        }
        if let Err(e) = check_free(client, &spec, farm, auth_base).await {
            return Ok(Err(Refusal("ts-tenant-invalid", format!("{e:#}"))));
        }
        // An address is used once, unless the request declares a new use of it after
        // exactly the erasures that ended the last (08 §1.1). implements 0111 §4 (A11)
        let earlier = Earlier::read(client, &spec.slug, &spec.base)
            .await
            .map_err(anyhow::Error::msg)?;
        if let Err((code, why)) = earlier.check(ask.new_use.as_deref()) {
            return Ok(Err(Refusal(code, why)));
        }
        // 3. The owner login source is an account with a login, which only a login that may
        // read `private` can tell: the request waits for one.
        if let Some(source) = &ask.owner_login_source
            && self.writes_private().await?
            && self.login_of_source(client, source).await?.is_none()
        {
            return Ok(Err(Refusal(
                "ts-owner-no-login",
                format!("{source} is no account on this instance with a login"),
            )));
        }
        Ok(Ok((spec, earlier)))
    }

    /// Whether `actor` holds the right on the tenant that is primary now. A request is
    /// carried out as soon as it is seen, so now is its offset (0111 A1).
    pub(crate) async fn entitled(&self, client: &Client, actor: Option<&str>) -> Result<bool> {
        let Some(actor) = actor else {
            return Ok(false);
        };
        let Some(primary) = tenants::primary(client).await? else {
            return Ok(false);
        };
        let issuer = crate::common::issuer_of(client, &primary).await?;
        if ActorKey::parse(actor).ok().map(|k| k.issuer().to_string()) != Some(issuer) {
            return Ok(false);
        }
        let effective = triplespace_accounts::identity::effective_of(client, &primary, actor)
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        Ok(instance_rights(effective.as_ref(), None).contains(RIGHT))
    }

    /// The login of the account `source` names, if it is an account on this instance and
    /// has one.
    async fn login_of_source(&self, client: &Client, source: &str) -> Result<Option<i64>> {
        let Ok(key) = ActorKey::parse(source) else {
            return Ok(None);
        };
        let Some(tenant) = tenants::by_issuer(client, key.issuer()).await? else {
            return Ok(None);
        };
        let accounts = connect(&self.accounts_database).await?;
        triplespace_accounts::logins::login_of(&accounts, &tenant.slug, source)
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))
    }

    /// Binds the new owner account to the login of `source` (0111 §5).
    async fn bind_owner(
        &self,
        client: &Client,
        farm: &Farm,
        created: &Created,
        source: &str,
        t: u64,
    ) -> Result<()> {
        let login = self
            .login_of_source(client, source)
            .await?
            .with_context(|| format!("{source} has no login"))?;
        let (store, pipeline) = store(&self.accounts_database, farm)?;
        let mut cx = store.begin().await?;
        triplespace_api_ingest::accounts::bind_account(
            &store,
            &pipeline,
            &mut cx,
            &created.entry.slug,
            &created.owner.to_string(),
            login,
            // The owner's own binding, which the account attests (01 §1.4; 0046 A15).
            &created.owner.to_string(),
            t,
        )
        .await?;
        store.commit(cx).await?;
        Ok(())
    }

    /// Appends the refusal of `request`, attested by the instance with the request as
    /// authority, unless the request turns out to be carried out.
    pub(crate) async fn refuse(
        &self,
        client: &Client,
        farm: &Farm,
        request: &Request,
        Refusal(code, why): Refusal,
    ) -> Result<Outcome> {
        let t = now();
        let event = tenant_requests::refusal_event(
            &tenant_requests::Filed {
                partition: request.authority.partition,
                offset: request.authority.offset,
                leaf: request.authority.leaf,
            },
            code,
            t,
        );
        transaction(client, async {
            hold_key(client, &self.key).await?;
            // A refusal is for good, so it is asked again here, where nobody can be carrying
            // the request out: that appends to the instance `config`, which this holds. What
            // was found against it may be the tenant it made, for one carried out by a
            // release whose `tenant create` was not alone.
            if done_for(client, request).await? {
                return Ok(Outcome::Done);
            }
            let mut d = draft_attested(
                PAYLOAD_LOGEVENT,
                &tenant_requests::key(&request.ask.slug),
                &event,
                Some(&why),
                t,
                provision(&self.key, farm, &request.authority),
            )?;
            d.logid = Some(
                sequences::next(client, sequences::INSTANCE, &sequences::Sequence::Log).await?,
            );
            log::append(
                client,
                request.authority.partition,
                d,
                &*crate::common::rules(),
            )
            .await?;
            Ok(Outcome::Refused(code.into(), why))
        })
        .await
    }
}

/// Checks that a second tenant has an auth base, and that it is neither the farm base nor
/// a tenant's (0089 §1): `Err` with why not.
pub async fn check_auth_base(
    client: &Client,
    farm: &Farm,
    auth_base: Option<&str>,
) -> Result<std::result::Result<(), String>> {
    let existing = tenants::tenants(client).await?;
    if !existing.is_empty() && auth_base.is_none() {
        return Ok(Err(
            "ts-auth-base-required: an instance with more than one tenant needs an auth host; \
             set server.auth_base (--auth-base or TRIPLESPACE_AUTH_BASE) first (0089 §1)"
                .into(),
        ));
    }
    if let Some(a) = auth_base {
        let host = match check_base(a) {
            Ok(h) => h,
            Err(e) => return Ok(Err(format!("the auth base: {e:#}"))),
        };
        if host_of(&farm.base).as_deref() == Some(host.as_str())
            || existing
                .iter()
                .any(|t| host_of(&t.base).as_deref() == Some(host.as_str()))
        {
            return Ok(Err(format!(
                "the auth base `{a}` is the farm base or a tenant's base (0089 §1)"
            )));
        }
    }
    Ok(Ok(()))
}

/// `triplespace provision`.
#[derive(Debug, Args)]
pub struct Provision {
    /// The provisioner's Postgres URL: a login granted `ts_provision` (0111 §3).
    #[arg(long, env = "TRIPLESPACE_DATABASE_URL")]
    pub database: String,
    /// The accounts service's Postgres URL, for binding a new owner to a login and deleting
    /// what an erased tenant has in `private`; the one above by default.
    #[arg(long, env = "TRIPLESPACE_ACCOUNTS_DATABASE_URL")]
    pub accounts_database: Option<String>,
    /// The instance signing key, which must be the instance's current key.
    #[arg(long, env = "TRIPLESPACE_KEY_FILE", default_value = "triplespace.key")]
    pub key_file: std::path::PathBuf,
    /// The auth host, `server.auth_base` (0089 §1): required for a second tenant.
    #[arg(long, env = "TRIPLESPACE_AUTH_BASE")]
    pub auth_base: Option<String>,
    /// Carry out what is pending, then exit.
    #[arg(long)]
    pub once: bool,
}

/// Prints what became of a request.
pub fn print_outcome(slug: &str, outcome: &Outcome) {
    match outcome {
        Outcome::Created(c) => println!(
            "created   {slug}  {}  issuer {}",
            c.entry.base, c.entry.issuer
        ),
        Outcome::Refused(code, why) => println!("refused   {slug}  {code}: {why}"),
        Outcome::Waits(why) => println!("waits     {slug}  {why}"),
        Outcome::Done => println!("done      {slug}"),
        Outcome::Carried(act) => println!("{act:<9} {slug}"),
        Outcome::Erased => println!("erased    {slug}"),
    }
}

/// What a look found that is to be said: what waited at the look before for the same reason,
/// which is in `waited`, was said then, and may wait for as long as the provisioner runs.
fn news(
    waited: &mut BTreeSet<(String, String)>,
    found: Vec<(String, Outcome)>,
) -> Vec<(String, Outcome)> {
    let before = std::mem::take(waited);
    found
        .into_iter()
        .filter(|(slug, outcome)| match outcome {
            Outcome::Waits(why) => {
                let said = (slug.clone(), why.clone());
                waited.insert(said.clone()) && !before.contains(&said)
            }
            _ => true,
        })
        .collect()
}

/// Runs `triplespace provision`.
pub async fn run(args: Provision) -> Result<()> {
    let provisioner = async || {
        let client = connect(&args.database).await?;
        let provisioner = Provisioner {
            accounts_database: args
                .accounts_database
                .clone()
                .unwrap_or_else(|| args.database.clone()),
            key: current_key(&client, &args.key_file).await?,
            auth_base: args.auth_base.clone(),
            database: args.database.clone(),
        };
        // What it is asked to do does not wait for this, which the next start does as well.
        if let Err(e) = provisioner.begin().await {
            eprintln!("provisioner: {}", crate::lifecycle::left(&e));
        }
        Ok::<_, anyhow::Error>(provisioner)
    };
    if args.once {
        for (slug, outcome) in provisioner().await?.pass().await? {
            print_outcome(&slug, &outcome);
        }
        return Ok(());
    }
    // From here it runs until it is stopped, and waits where a rebuild has the views: what
    // was asked for meanwhile is still pending after it.
    let provisioner = past_rebuilds("provisioner", &args.database, provisioner).await?;
    // A notification says that a request was filed; what it says is read from the database.
    let (_listening, mut heard) = listen(&args.database, CHANNEL).await?;
    eprintln!("provisioner: listening on {CHANNEL}");
    let mut waited = BTreeSet::new();
    loop {
        let pass = past_rebuilds("provisioner", &args.database, async || {
            provisioner.pass().await
        });
        for (slug, outcome) in news(&mut waited, pass.await?) {
            print_outcome(&slug, &outcome);
        }
        if let Ok(None) = tokio::time::timeout(IDLE, heard.recv()).await {
            bail!("the LISTEN connection closed");
        }
        // Those filed meanwhile are one pass's.
        while heard.try_recv().is_ok() {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 08 §1.4 (0111 §4, A11): what waits is said once, and again where it waits for another
    /// reason or had stopped waiting.
    #[test]
    fn what_waits_is_said_once() {
        let waits = |slug: &str, why: &str| (slug.to_owned(), Outcome::Waits(why.to_owned()));
        let mut waited = BTreeSet::new();
        let mut said = |found: Vec<(String, Outcome)>| -> Vec<String> {
            news(&mut waited, found)
                .into_iter()
                .map(|(slug, _)| slug)
                .collect()
        };
        assert_eq!(said(vec![waits("a", "x"), waits("a", "x")]), ["a"]);
        assert_eq!(
            said(vec![waits("a", "x"), ("a".into(), Outcome::Done)]),
            ["a"],
            "what is done is"
        );
        assert_eq!(said(vec![waits("a", "x"), waits("b", "x")]), ["b"]);
        assert_eq!(said(vec![waits("a", "y")]), ["a"]);
        assert_eq!(said(vec![waits("a", "x"), waits("a", "y")]), ["a"]);
        assert!(said(vec![waits("a", "y"), waits("a", "x")]).is_empty());
    }
}
