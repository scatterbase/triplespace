//! Accounts, memberships, blocks and groups: `view.actor`, `view.membership`, `view.block`
//! and `view."group"`.
//!
//! A name read here is the row's. Whether the viewer may see it is
//! [`crate::acl_read::hidden_actors`]' to say (09 §6.3), and a function that takes names
//! for display says in its own words when it leaves that to the caller.

use scatter_log_postgres::PgClient;
use tokio_postgres::Error;

/// An account's row on a tenant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    /// Its key.
    pub key: String,
    /// Its name, where it has one.
    pub name: Option<String>,
    /// `registered`, `bot`, `surrogate`, ….
    pub kind: String,
    /// `active`, `retired`, `pending`, ….
    pub status: String,
    /// The account that operates a subsidiary.
    pub operator: Option<String>,
}

/// The tenant's own row for an actor key.
///
/// # Errors
///
/// The database's.
pub async fn account<C: PgClient>(
    client: &C,
    tenant: &str,
    key: &str,
) -> Result<Option<Account>, Error> {
    let row = client
        .query_opt(
            "SELECT actor_key, name, kind, status, operator FROM view.actor
             WHERE tenant = $1 AND actor_key = $2",
            &[&tenant, &key],
        )
        .await?;
    Ok(row.map(|r| Account {
        key: r.get(0),
        name: r.get(1),
        kind: r.get(2),
        status: r.get(3),
        operator: r.get(4),
    }))
}

/// The name on the tenant's own row for an actor key; `None` when there is no row or the
/// row has no name.
///
/// # Errors
///
/// The database's.
pub async fn name<C: PgClient>(
    client: &C,
    tenant: &str,
    key: &str,
) -> Result<Option<String>, Error> {
    Ok(account(client, tenant, key).await?.and_then(|a| a.name))
}

/// The name of an actor key on the tenant, else on the instance.
///
/// # Errors
///
/// The database's.
pub async fn name_here_or_shared<C: PgClient>(
    client: &C,
    tenant: &str,
    key: &str,
) -> Result<Option<String>, Error> {
    let row = client
        .query_opt(
            "SELECT name FROM view.actor WHERE tenant IN ($1, '') AND actor_key = $2
             ORDER BY (tenant = $1) DESC LIMIT 1",
            &[&tenant, &key],
        )
        .await?;
    Ok(row.and_then(|r| r.get(0)))
}

/// The names of the tenant's own rows for some actor keys: each key that has a row, with
/// its name where the row has one.
///
/// # Errors
///
/// The database's.
pub async fn names<C: PgClient>(
    client: &C,
    tenant: &str,
    keys: &[String],
) -> Result<Vec<(String, Option<String>)>, Error> {
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    Ok(client
        .query(
            "SELECT actor_key, name FROM view.actor WHERE tenant = $1 AND actor_key = ANY($2)",
            &[&tenant, &keys],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect())
}

/// The names of some actor keys, on the tenant before the instance: each key that has a row,
/// with the name of the first row where it has one and what its source called it (0007 §4).
/// A reader with no principal: a request
/// reaches these names through [`crate::acl_read::Viewer::actors`] (09 §9.9).
///
/// # Errors
///
/// The database's.
pub async fn names_here_or_shared<C: PgClient>(
    client: &C,
    tenant: &str,
    keys: &[String],
) -> Result<Vec<(String, Option<String>, Option<String>)>, Error> {
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    Ok(client
        .query(
            "SELECT DISTINCT ON (actor_key) actor_key, name, raw
             FROM view.actor WHERE actor_key = ANY($1) AND tenant IN ($2, '')
             ORDER BY actor_key, (tenant = $2) DESC",
            &[&keys, &tenant],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect())
}

/// What to show for each of some actor keys, on the tenant before the instance: the name,
/// else what the source called the actor, else the key. A key no row names is left out.
///
/// # Errors
///
/// The database's.
pub async fn display_names<C: PgClient>(
    client: &C,
    tenant: &str,
    keys: &[String],
) -> Result<Vec<(String, String)>, Error> {
    Ok(client
        .query(
            "SELECT DISTINCT ON (actor_key) actor_key, coalesce(name, raw, actor_key)
             FROM view.actor WHERE actor_key = ANY($1) AND tenant IN ($2, '')
             ORDER BY actor_key, (tenant = $2) DESC",
            &[&keys, &tenant],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect())
}

/// The actor key a user name or a key names, on the tenant before the instance, and
/// whether it was found as a key.
///
/// # Errors
///
/// The database's.
pub async fn key_of<C: PgClient>(
    client: &C,
    tenant: &str,
    name_or_key: &str,
) -> Result<Option<(String, bool)>, Error> {
    let row = client
        .query_opt(
            "SELECT actor_key, actor_key = $2 FROM view.actor
             WHERE tenant IN ($1, '') AND (lower(name) = lower($2) OR actor_key = $2)
             ORDER BY (tenant = $1) DESC LIMIT 1",
            &[&tenant, &name_or_key],
        )
        .await?;
    Ok(row.map(|r| (r.get(0), r.get(1))))
}

/// The key of the account or bot with exactly this name on the tenant.
///
/// # Errors
///
/// The database's.
pub async fn key_of_account<C: PgClient>(
    client: &C,
    tenant: &str,
    name: &str,
) -> Result<Option<String>, Error> {
    let row = client
        .query_opt(
            "SELECT actor_key FROM view.actor WHERE tenant = $1 AND name = $2
               AND kind IN ('registered', 'bot')",
            &[&tenant, &name],
        )
        .await?;
    Ok(row.map(|r| r.get(0)))
}

/// The actor key whose number is `user_id`, on the tenant before the instance: MediaWiki's
/// numeric user ID is the number after the issuer in the key.
///
/// # Errors
///
/// The database's.
pub async fn key_of_user_id<C: PgClient>(
    client: &C,
    tenant: &str,
    user_id: u64,
) -> Result<Option<String>, Error> {
    let row = client
        .query_opt(
            "SELECT actor_key FROM view.actor
             WHERE tenant IN ($1, '') AND actor_key LIKE '%:' || $2
             ORDER BY (tenant = $1) DESC LIMIT 1",
            &[&tenant, &user_id.to_string()],
        )
        .await?;
    Ok(row.map(|r| r.get(0)))
}

/// The named account of the tenant whose number is `user_id`: its key and name. With
/// `registered`, a registered account only.
///
/// # Errors
///
/// The database's.
pub async fn named_by_user_id<C: PgClient>(
    client: &C,
    tenant: &str,
    user_id: u64,
    registered: bool,
) -> Result<Option<(String, String)>, Error> {
    let row = client
        .query_opt(
            "SELECT actor_key, name FROM view.actor
             WHERE tenant = $1 AND name IS NOT NULL AND (NOT $3::bool OR kind = 'registered')
               AND split_part(actor_key, ':', 2) = $2
             ORDER BY actor_key LIMIT 1",
            &[&tenant, &user_id.to_string(), &registered],
        )
        .await?;
    Ok(row.map(|r| (r.get(0), r.get(1))))
}

/// The registered account of the tenant with this name, compared without case: its key
/// and name.
///
/// # Errors
///
/// The database's.
pub async fn registered_by_name<C: PgClient>(
    client: &C,
    tenant: &str,
    name: &str,
) -> Result<Option<(String, String)>, Error> {
    let row = client
        .query_opt(
            "SELECT actor_key, name FROM view.actor
             WHERE tenant = $1 AND kind = 'registered' AND lower(name) = lower($2)",
            &[&tenant, &name],
        )
        .await?;
    Ok(row.map(|r| (r.get(0), r.get(1))))
}

/// Whether an issuer has an active account or bot with this name, compared without case.
///
/// # Errors
///
/// The database's.
pub async fn active_account_named<C: PgClient>(
    client: &C,
    issuer: &str,
    name: &str,
) -> Result<bool, Error> {
    Ok(client
        .query_opt(
            "SELECT 1 FROM view.actor WHERE issuer = $1 AND lower(name) = lower($2)
               AND kind IN ('registered', 'bot') AND status = 'active'",
            &[&issuer, &name],
        )
        .await?
        .is_some())
}

/// A public account link (0007 §7; 0122 §4), as `view.account_link` holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    /// The local account.
    pub local: String,
    /// The foreign account's key; `None` where the link names its account by username.
    pub foreign: Option<String>,
    /// The issuer.
    pub issuer: String,
    /// The username the provider's profile last gave.
    pub username: Option<String>,
    /// The display name it last gave.
    pub name: Option<String>,
    /// The offset of the link's record in the tenant's `actors` partition.
    pub offset: i64,
}

const LINK_COLUMNS: &str = "local_actor, foreign_actor, issuer, username, name, \"offset\"";

fn link_of(r: &tokio_postgres::Row) -> Link {
    Link {
        local: r.get(0),
        foreign: r.get(1),
        issuer: r.get(2),
        username: r.get(3),
        name: r.get(4),
        offset: r.get(5),
    }
}

/// An account's public links, oldest first.
///
/// # Errors
///
/// The database's.
pub async fn links<C: PgClient>(client: &C, tenant: &str, local: &str) -> Result<Vec<Link>, Error> {
    Ok(client
        .query(
            &format!(
                "SELECT {LINK_COLUMNS} FROM view.account_link
                 WHERE tenant = $1 AND local_actor = $2 ORDER BY \"offset\""
            ),
            &[&tenant, &local],
        )
        .await?
        .iter()
        .map(link_of)
        .collect())
}

/// The link to a foreign account by its key, whoever holds it.
///
/// # Errors
///
/// The database's.
pub async fn link_by_key<C: PgClient>(
    client: &C,
    tenant: &str,
    foreign: &str,
) -> Result<Option<Link>, Error> {
    Ok(client
        .query_opt(
            &format!(
                "SELECT {LINK_COLUMNS} FROM view.account_link
                 WHERE tenant = $1 AND foreign_actor = $2"
            ),
            &[&tenant, &foreign],
        )
        .await?
        .as_ref()
        .map(link_of))
}

/// The link that names an account by issuer and username, whoever holds it.
///
/// # Errors
///
/// The database's.
pub async fn link_by_name<C: PgClient>(
    client: &C,
    tenant: &str,
    issuer: &str,
    username: &str,
) -> Result<Option<Link>, Error> {
    Ok(client
        .query_opt(
            &format!(
                "SELECT {LINK_COLUMNS} FROM view.account_link
                 WHERE tenant = $1 AND issuer = $2 AND username = $3 AND foreign_actor IS NULL"
            ),
            &[&tenant, &issuer, &username],
        )
        .await?
        .as_ref()
        .map(link_of))
}

/// Drops the row of the link whose record is at `offset`, as its erasure does when the
/// projection replays it (0007 §7): for the caller that has just erased the record.
///
/// # Errors
///
/// The database's.
pub async fn forget_link<C: PgClient>(client: &C, tenant: &str, offset: i64) -> Result<(), Error> {
    client
        .query(
            "DELETE FROM view.account_link WHERE tenant = $1 AND \"offset\" = $2",
            &[&tenant, &offset],
        )
        .await?;
    Ok(())
}

/// The bots an account operates on the tenant, by name: key, name and status.
///
/// # Errors
///
/// The database's.
pub async fn subsidiaries<C: PgClient>(
    client: &C,
    tenant: &str,
    operator: &str,
) -> Result<Vec<(String, Option<String>, String)>, Error> {
    Ok(client
        .query(
            "SELECT actor_key, name, status FROM view.actor
             WHERE tenant = $1 AND operator = $2 AND kind = 'bot'
             ORDER BY lower(name)",
            &[&tenant, &operator],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect())
}

/// An account's memberships in force at `now` (µs), the tenant's and the instance's, by
/// group: each with its expiry.
///
/// # Errors
///
/// The database's.
pub async fn memberships<C: PgClient>(
    client: &C,
    tenant: &str,
    key: &str,
    now: i64,
) -> Result<Vec<(String, Option<i64>)>, Error> {
    Ok(client
        .query(
            "SELECT \"group\", expires FROM view.membership
             WHERE tenant IN ($1, '') AND actor_key = $2
               AND (expires IS NULL OR expires > $3)
             ORDER BY \"group\"",
            &[&tenant, &key, &now],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect())
}

/// The members of a group of the tenant at `now` (µs), by actor key.
///
/// # Errors
///
/// The database's.
pub async fn members<C: PgClient>(
    client: &C,
    tenant: &str,
    group: &str,
    now: i64,
) -> Result<Vec<String>, Error> {
    Ok(client
        .query(
            "SELECT actor_key FROM view.membership
             WHERE tenant = $1 AND \"group\" = $2 AND layer = 'tenant'
               AND (expires IS NULL OR expires > $3)
             ORDER BY actor_key",
            &[&tenant, &group, &now],
        )
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect())
}

/// How many members a group of the tenant has at `now` (µs).
///
/// # Errors
///
/// The database's.
pub async fn member_count<C: PgClient>(
    client: &C,
    tenant: &str,
    group: &str,
    now: i64,
) -> Result<i64, Error> {
    Ok(client
        .query_one(
            "SELECT count(*) FROM view.membership
             WHERE tenant = $1 AND \"group\" = $2 AND layer = 'tenant'
               AND (expires IS NULL OR expires > $3)",
            &[&tenant, &group, &now],
        )
        .await?
        .get(0))
}

/// Those of `names` that are groups of the tenant or the instance by configuration or by
/// having had a member.
///
/// # Errors
///
/// The database's.
pub async fn groups_among<C: PgClient>(
    client: &C,
    tenant: &str,
    names: &[String],
) -> Result<Vec<String>, Error> {
    Ok(client
        .query(
            "SELECT name FROM view.\"group\" WHERE tenant IN ($1, '') AND name = ANY($2)
             UNION SELECT DISTINCT \"group\" FROM view.membership
             WHERE tenant IN ($1, '') AND \"group\" = ANY($2)",
            &[&tenant, &names],
        )
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect())
}

/// A tenant's block on an account, in force at `now` (µs): what it removes (`None` for
/// all but reading) and when it ends.
///
/// # Errors
///
/// The database's.
pub async fn tenant_block<C: PgClient>(
    client: &C,
    tenant: &str,
    key: &str,
    now: i64,
) -> Result<Option<(Option<Vec<String>>, Option<i64>)>, Error> {
    let row = client
        .query_opt(
            "SELECT removes, expires FROM view.block
             WHERE tenant = $1 AND actor_key = $2 AND layer = 'tenant'
               AND (expires IS NULL OR expires > $3)",
            &[&tenant, &key, &now],
        )
        .await?;
    Ok(row.map(|r| (r.get(0), r.get(1))))
}

/// A block in force, with the log event that made it.
#[derive(Debug, Clone)]
pub struct Block {
    /// The account blocked.
    pub actor_key: String,
    /// Its name on the tenant.
    pub name: Option<String>,
    /// What the block removes; `None` for all but reading.
    pub removes: Option<Vec<String>>,
    /// When it ends, µs; `None` for never.
    pub expires: Option<i64>,
    /// Whether it blocks the addresses the account uses.
    pub autoblock: bool,
    /// The log ID of the latest `block` or `reblock` event on the account, which is the
    /// block's ID.
    pub logid: Option<i64>,
    /// Who made that event.
    pub by: Option<String>,
    /// When.
    pub time: Option<std::time::SystemTime>,
    /// The reason it gave.
    pub comment: Option<String>,
}

/// The tenant's blocks in force at `now` (µs), the latest made first: all of them, or
/// those on the accounts of `only`. At most `limit`. Every block is returned whoever
/// asks: leaving out one on an account whose name is hidden is the caller's.
///
/// # Errors
///
/// The database's.
pub async fn blocks<C: PgClient>(
    client: &C,
    tenant: &str,
    now: i64,
    only: Option<&[String]>,
    limit: i64,
) -> Result<Vec<Block>, Error> {
    let rows = client
        .query(
            "SELECT b.actor_key, b.removes, b.expires, a.name,
                    l.logid, l.actor_key, l.time, l.comment, b.autoblock
             FROM view.block b
             LEFT JOIN view.actor a ON a.tenant = b.tenant AND a.actor_key = b.actor_key
             LEFT JOIN LATERAL (
               SELECT logid, actor_key, time, comment FROM view.activity
               WHERE tenant = b.tenant AND target_kind = 3 AND target_id = b.actor_key
                 AND log_type = 'block' AND log_action IN ('block', 'reblock')
               ORDER BY time DESC LIMIT 1) l ON true
             WHERE b.tenant = $1 AND b.layer = 'tenant'
               AND (b.expires IS NULL OR b.expires > $2)
               AND ($3 OR b.actor_key = ANY($4))
             ORDER BY l.time DESC NULLS LAST, b.actor_key
             LIMIT $5",
            &[
                &tenant,
                &now,
                &only.is_none(),
                &only.unwrap_or_default(),
                &limit,
            ],
        )
        .await?;
    Ok(rows
        .iter()
        .map(|r| Block {
            actor_key: r.get(0),
            removes: r.get(1),
            expires: r.get(2),
            name: r.get(3),
            autoblock: r.get(8),
            logid: r.get(4),
            by: r.get(5),
            time: r.get(6),
            comment: r.get(7),
        })
        .collect())
}

/// The block in force on an account at `now` (µs), the tenant's before the instance's,
/// with the event that made it when it is the tenant's. `name` and `autoblock` are not read.
///
/// # Errors
///
/// The database's.
pub async fn block_on<C: PgClient>(
    client: &C,
    tenant: &str,
    key: &str,
    now: i64,
) -> Result<Option<Block>, Error> {
    let row = client
        .query_opt(
            "SELECT b.removes, b.expires, l.logid, l.actor_key, l.time, l.comment
             FROM view.block b
             LEFT JOIN LATERAL (
               SELECT logid, actor_key, time, comment FROM view.activity
               WHERE tenant = b.tenant AND target_kind = 3 AND target_id = b.actor_key
                 AND log_type = 'block' AND log_action IN ('block', 'reblock')
                 AND b.layer = 'tenant'
               ORDER BY time DESC LIMIT 1) l ON true
             WHERE b.tenant = $1 AND b.actor_key = $2
               AND (b.expires IS NULL OR b.expires > $3)
             ORDER BY b.layer = 'tenant' DESC LIMIT 1",
            &[&tenant, &key, &now],
        )
        .await?;
    Ok(row.map(|r| Block {
        actor_key: key.to_string(),
        name: None,
        removes: r.get(0),
        expires: r.get(1),
        autoblock: false,
        logid: r.get(2),
        by: r.get(3),
        time: r.get(4),
        comment: r.get(5),
    }))
}

/// The account a block ID names, with its name: the target of the `block` log event with
/// that log ID.
///
/// # Errors
///
/// The database's.
pub async fn blocked_by_id<C: PgClient>(
    client: &C,
    tenant: &str,
    block_id: i64,
) -> Result<Option<(String, Option<String>)>, Error> {
    let row = client
        .query_opt(
            "SELECT a.target_id, v.name FROM view.activity a
             JOIN view.actor v ON v.tenant = a.tenant AND v.actor_key = a.target_id
             WHERE a.tenant = $1 AND a.logid = $2 AND a.log_type = 'block'",
            &[&tenant, &block_id],
        )
        .await?;
    Ok(row.map(|r| (r.get(0), r.get(1))))
}

/// A signing key as `view.signing_key` holds it (07 §5.4): the latest state of one key an
/// actor registered. Times are microseconds since the epoch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SigningKey {
    /// The key ID: z-base-32 of SHA-256 of the public key.
    pub key_id: String,
    /// `ed25519`.
    pub alg: String,
    /// The public key.
    pub public_key: Vec<u8>,
    /// Valid from.
    pub valid_from: u64,
    /// Valid until, where it expires.
    pub valid_until: Option<u64>,
    /// When it was revoked, where it was.
    pub revoked_at: Option<u64>,
    /// The offset of its first record in the tenant's `actors` partition.
    pub registered: u64,
}

/// The actor that registered the signing key `key_id` first on a tenant, where any has
/// (07 §5.4; 01 §2.4). A key signs for one actor: registering it for another is refused,
/// and a signature by it verifies for this one alone, so that a write one actor signed
/// cannot be replayed as another's.
///
/// # Errors
///
/// The database's.
pub async fn signing_key_owner<C: PgClient>(
    client: &C,
    tenant: &str,
    key_id: &str,
) -> Result<Option<String>, Error> {
    Ok(client
        .query_opt(
            "SELECT actor_key FROM view.signing_key WHERE tenant = $1 AND key_id = $2
             ORDER BY registered, actor_key LIMIT 1",
            &[&tenant, &key_id],
        )
        .await?
        .map(|r| r.get(0)))
}

/// The signing key `key_id` on a tenant with the actor it signs for, the one that
/// registered it first (07 §5.4), revoked or not: what a credential's
/// `verificationMethod` resolves to (25 §5.2).
///
/// # Errors
///
/// The database's.
pub async fn signing_key<C: PgClient>(
    client: &C,
    tenant: &str,
    key_id: &str,
) -> Result<Option<(String, SigningKey)>, Error> {
    let micros = |n: i64| u64::try_from(n).unwrap_or(0);
    Ok(client
        .query_opt(
            "SELECT actor_key, key_id, alg, public_key, valid_from, valid_until, revoked_at,
                    registered
             FROM view.signing_key WHERE tenant = $1 AND key_id = $2
             ORDER BY registered, actor_key LIMIT 1",
            &[&tenant, &key_id],
        )
        .await?
        .map(|r| {
            (
                r.get(0),
                SigningKey {
                    key_id: r.get(1),
                    alg: r.get(2),
                    public_key: r.get(3),
                    valid_from: micros(r.get(4)),
                    valid_until: r.get::<_, Option<i64>>(5).map(micros),
                    revoked_at: r.get::<_, Option<i64>>(6).map(micros),
                    registered: micros(r.get(7)),
                },
            )
        }))
}

/// Every signing key an actor has registered on a tenant, revoked ones included, in the
/// order they were registered. Not on a principal's behalf: the write path reads it to
/// verify a signature, and the operator's routes list their own subsidiary's keys; the
/// records are public, as the operator relation is (07 §5.4).
///
/// # Errors
///
/// The database's.
pub async fn signing_keys<C: PgClient>(
    client: &C,
    tenant: &str,
    actor: &str,
) -> Result<Vec<SigningKey>, Error> {
    let micros = |n: i64| u64::try_from(n).unwrap_or(0);
    Ok(client
        .query(
            "SELECT key_id, alg, public_key, valid_from, valid_until, revoked_at, registered
             FROM view.signing_key WHERE tenant = $1 AND actor_key = $2
             ORDER BY registered",
            &[&tenant, &actor],
        )
        .await?
        .iter()
        .map(|r| SigningKey {
            key_id: r.get(0),
            alg: r.get(1),
            public_key: r.get(2),
            valid_from: micros(r.get(3)),
            valid_until: r.get::<_, Option<i64>>(4).map(micros),
            revoked_at: r.get::<_, Option<i64>>(5).map(micros),
            registered: micros(r.get(6)),
        })
        .collect())
}
