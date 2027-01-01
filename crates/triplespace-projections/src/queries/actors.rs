//! Accounts, memberships, blocks and groups: `view.actor`, `view.membership`, `view.block`
//! and `view."group"`.
//!
//! Whether a viewer may see an account's name is the viewer's to say (09 §6.3): a response
//! takes an actor from [`crate::acl_read::Viewer::actors`] (09 §9.9). So a function here
//! that serves a request returns a key and never a name: the one that reads the names is
//! this crate's alone, for the viewer, and [`own_name`] tells an account its own.

use scatter_actors::KeyId;
// A lookup by name takes a `&UserName` (0129 §2, A8; 22 §1.2 rule 14). It is named from
// here by a crate above that may not depend on `scatter-actors`.
pub use scatter_actors::{NameKey, UserName};
use scatter_log_postgres::PgClient;
use tokio_postgres::Error;

/// An account's row on a tenant, without its name: a response takes the name from the
/// viewer (09 §9.9).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    /// Its key.
    pub key: String,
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
            "SELECT actor_key, kind, status, operator FROM view.actor
             WHERE tenant = $1 AND actor_key = $2",
            &[&tenant, &key],
        )
        .await?;
    Ok(row.map(|r| Account {
        key: r.get(0),
        kind: r.get(1),
        status: r.get(2),
        operator: r.get(3),
    }))
}

/// An account's name as the account itself has it: the name on the tenant's own row for its
/// key; `None` when there is no row or the row has no name. For the account a session is
/// being opened for, by a sign-in or an invitation's code, which no viewer decides: a
/// request that shows another actor asks [`crate::acl_read::Viewer::actor`] (09 §9.9).
///
/// # Errors
///
/// The database's.
pub async fn own_name<C: PgClient>(
    client: &C,
    tenant: &str,
    key: &str,
) -> Result<Option<String>, Error> {
    Ok(client
        .query_opt(
            "SELECT name FROM view.actor WHERE tenant = $1 AND actor_key = $2",
            &[&tenant, &key],
        )
        .await?
        .and_then(|r| r.get(0)))
}

/// The names of some actor keys, on the tenant before the instance: each key that has a row,
/// with the name of the first row where it has one, what its source called it (0007 §4), its
/// kind and its IRI.
/// This crate's alone: a request reaches these names through
/// [`crate::acl_read::Viewer::actors`] (09 §9.9).
///
/// # Errors
///
/// The database's.
pub(crate) async fn names_here_or_shared<C: PgClient>(
    client: &C,
    tenant: &str,
    keys: &[String],
) -> Result<Vec<ToldActor>, Error> {
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    Ok(client
        .query(
            "SELECT DISTINCT ON (actor_key) actor_key, name, raw, kind, iri
             FROM view.actor WHERE actor_key = ANY($1) AND tenant IN ($2, '')
             ORDER BY actor_key, (tenant = $2) DESC",
            &[&keys, &tenant],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4)))
        .collect())
}

/// A key with what its row tells: the name, the raw value, the kind and the IRI.
pub(crate) type ToldActor = (
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);

/// The actor key a user name or a key names, on the tenant before the instance and the
/// tenant's own account before another issuer's, and whether it was found as a key.
///
/// The argument is text as written, since it is a key or a name and a key has no other
/// spelling: it is matched as a key and, without case, as the name any issuer recorded,
/// and so is its normal form (`UserName::normalize`; 0129 §2, A8), against any issuer's
/// names too: another issuer's actor has a user page here (a credential registry's
/// profile), whose title reaches this as `Alice_smith`. So `alice_smith` names the actor
/// `Alice smith`, here as at every lookup by name.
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
             WHERE tenant IN ($1, '')
               AND (lower(name) = lower($2) OR actor_key = $2
                    OR lower(name) = lower($3))
             ORDER BY (tenant = $1) DESC, local DESC, (name IS NOT DISTINCT FROM $2) DESC,
                      (name IS NOT DISTINCT FROM $3) DESC, actor_key LIMIT 1",
            &[
                &tenant,
                &name_or_key,
                &UserName::normalize(name_or_key).as_str(),
            ],
        )
        .await?;
    Ok(row.map(|r| (r.get(0), r.get(1))))
}

/// The key of the tenant's own account or bot with exactly this name.
///
/// # Errors
///
/// The database's.
pub async fn key_of_account<C: PgClient>(
    client: &C,
    tenant: &str,
    name: &UserName,
) -> Result<Option<String>, Error> {
    let row = client
        .query_opt(
            "SELECT actor_key FROM view.actor WHERE tenant = $1 AND name = $2
               AND local AND kind IN ('registered', 'bot')",
            &[&tenant, &name.as_str()],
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

/// The key of the named account of the tenant whose number is `user_id`. With
/// `registered`, a registered account only. A number names no one, so it leads to the
/// account whoever asks; what the caller is told of the account is the viewer's (09 §9.9).
///
/// # Errors
///
/// The database's.
pub async fn account_by_user_id<C: PgClient>(
    client: &C,
    tenant: &str,
    user_id: u64,
    registered: bool,
) -> Result<Option<String>, Error> {
    let row = client
        .query_opt(
            "SELECT actor_key FROM view.actor
             WHERE tenant = $1 AND name IS NOT NULL AND (NOT $3::bool OR kind = 'registered')
               AND split_part(actor_key, ':', 2) = $2
             ORDER BY actor_key LIMIT 1",
            &[&tenant, &user_id.to_string(), &registered],
        )
        .await?;
    Ok(row.map(|r| r.get(0)))
}

/// The key of the tenant's own registered account with this name, compared without
/// case. A row read for a caller that asks its viewer next: a name hidden from the caller
/// leads to no account (09 §6.3, §9.9).
///
/// # Errors
///
/// The database's.
pub async fn registered_by_name<C: PgClient>(
    client: &C,
    tenant: &str,
    name: &UserName,
) -> Result<Option<String>, Error> {
    let row = client
        .query_opt(
            "SELECT actor_key FROM view.actor
             WHERE tenant = $1 AND local AND kind = 'registered' AND lower(name) = lower($2)",
            &[&tenant, &name.as_str()],
        )
        .await?;
    Ok(row.map(|r| r.get(0)))
}

/// Whether an issuer has an active account or bot with this name, compared without case.
///
/// # Errors
///
/// The database's.
pub async fn active_account_named<C: PgClient>(
    client: &C,
    issuer: &str,
    name: &UserName,
) -> Result<bool, Error> {
    Ok(client
        .query_opt(
            "SELECT 1 FROM view.actor WHERE issuer = $1 AND lower(name) = lower($2)
               AND kind IN ('registered', 'bot') AND status = 'active'",
            &[&issuer, &name.as_str()],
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

/// The bots an account operates on the tenant, in the order of their names: each one's key
/// and status.
///
/// # Errors
///
/// The database's.
pub async fn subsidiaries<C: PgClient>(
    client: &C,
    tenant: &str,
    operator: &str,
) -> Result<Vec<(String, String)>, Error> {
    Ok(client
        .query(
            "SELECT actor_key, status FROM view.actor
             WHERE tenant = $1 AND operator = $2 AND kind = 'bot'
             ORDER BY lower(name)",
            &[&tenant, &operator],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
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
    /// The reason it gave, whoever asks: withholding a hidden one is the caller's, by
    /// `visibility` (0126 A62).
    pub comment: Option<String>,
    /// That event's record: its partition and offset.
    pub event: Option<(u64, u64)>,
    /// That event's visibility bits (0023 §5), which hide its comment and its user.
    pub visibility: i16,
}

/// The record of a block's event, from its two columns.
fn event_of(partition: Option<i64>, offset: Option<i64>) -> Option<(u64, u64)> {
    Some((
        scatter_log_postgres::ids::partition_from_db(partition?),
        u64::try_from(offset?).ok()?,
    ))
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
            "SELECT b.actor_key, b.removes, b.expires,
                    l.logid, l.actor_key, l.time, l.comment, b.autoblock,
                    l.partition, l.\"offset\", l.visibility
             FROM view.block b
             LEFT JOIN LATERAL (
               SELECT logid, actor_key, time, comment, partition, \"offset\", visibility
                 FROM view.activity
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
            autoblock: r.get(7),
            logid: r.get(3),
            by: r.get(4),
            time: r.get(5),
            comment: r.get(6),
            event: event_of(r.get(8), r.get(9)),
            visibility: r.get::<_, Option<i16>>(10).unwrap_or(0),
        })
        .collect())
}

/// The block in force on an account at `now` (µs), the tenant's before the instance's,
/// with the event that made it when it is the tenant's. `autoblock` is not read.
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
            "SELECT b.removes, b.expires, l.logid, l.actor_key, l.time, l.comment,
                    l.partition, l.\"offset\", l.visibility
             FROM view.block b
             LEFT JOIN LATERAL (
               SELECT logid, actor_key, time, comment, partition, \"offset\", visibility
                 FROM view.activity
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
        removes: r.get(0),
        expires: r.get(1),
        autoblock: false,
        logid: r.get(2),
        by: r.get(3),
        time: r.get(4),
        comment: r.get(5),
        event: event_of(r.get(6), r.get(7)),
        visibility: r.get::<_, Option<i16>>(8).unwrap_or(0),
    }))
}

/// The key of the account a block ID names: the target of the `block` log event with that
/// log ID, where the tenant has a row for it.
///
/// # Errors
///
/// The database's.
pub async fn blocked_by_id<C: PgClient>(
    client: &C,
    tenant: &str,
    block_id: i64,
) -> Result<Option<String>, Error> {
    let row = client
        .query_opt(
            "SELECT a.target_id FROM view.activity a
             JOIN view.actor v ON v.tenant = a.tenant AND v.actor_key = a.target_id
             WHERE a.tenant = $1 AND a.logid = $2 AND a.log_type = 'block'",
            &[&tenant, &block_id],
        )
        .await?;
    Ok(row.map(|r| r.get(0)))
}

/// A signing key as `view.signing_key` holds it (07 §5.4): the latest state of one key an
/// actor registered. Times are microseconds since the epoch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SigningKey {
    /// The key ID: z-base-32 of SHA-256 of the public key. The column holds what the
    /// projection wrote from a validated record, and is read through [`KeyId::parse`]
    /// (22 §1.2 rule 14; 0129 §2).
    pub key_id: KeyId,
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

/// The actor that owns the signing key `key_id` on a tenant, where any has registered it
/// (07 §5.4; 01 §2.4). A key signs for one actor, which the table's unique index on
/// `(tenant, key_id)` states (0129 §1, A5): registering it for another is refused, and a
/// signature by it verifies for this one alone, so that a write one actor signed cannot be
/// replayed as another's.
///
/// # Errors
///
/// The database's.
pub async fn signing_key_owner<C: PgClient>(
    client: &C,
    tenant: &str,
    key_id: &KeyId,
) -> Result<Option<String>, Error> {
    Ok(client
        .query_opt(
            "SELECT actor_key FROM view.signing_key WHERE tenant = $1 AND key_id = $2",
            &[&tenant, &key_id.as_str()],
        )
        .await?
        .map(|r| r.get(0)))
}

/// The signing key `key_id` on a tenant with the actor it signs for, its one owner
/// (07 §5.4; 0129 §1, A5), revoked or not: what a credential's
/// `verificationMethod` resolves to (25 §5.2).
///
/// # Errors
///
/// The database's.
pub async fn signing_key<C: PgClient>(
    client: &C,
    tenant: &str,
    key_id: &KeyId,
) -> Result<Option<(String, SigningKey)>, Error> {
    let micros = |n: i64| u64::try_from(n).unwrap_or(0);
    Ok(client
        .query_opt(
            "SELECT actor_key, key_id, alg, public_key, valid_from, valid_until, revoked_at,
                    registered
             FROM view.signing_key WHERE tenant = $1 AND key_id = $2",
            &[&tenant, &key_id.as_str()],
        )
        .await?
        .map(|r| {
            (
                r.get(0),
                SigningKey {
                    // The row was found by it.
                    key_id: key_id.clone(),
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

/// The actors that own any of the signing keys `key_ids` on a tenant, revoked or not:
/// whose key records say who may sign with them (01 §2.4, §8.5). One actor per key, since
/// one owns it (0129 §1, A5): an actor whose record of a key came after another's holds
/// no row for it and is not returned.
///
/// # Errors
///
/// The database's.
pub async fn signing_key_holders<C: PgClient>(
    client: &C,
    tenant: &str,
    key_ids: &[KeyId],
) -> Result<Vec<String>, Error> {
    let key_ids: Vec<&str> = key_ids.iter().map(KeyId::as_str).collect();
    Ok(client
        .query(
            "SELECT DISTINCT actor_key FROM view.signing_key
             WHERE tenant = $1 AND key_id = ANY($2) ORDER BY actor_key",
            &[&tenant, &key_ids],
        )
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect())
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
        .filter_map(|r| {
            Some(SigningKey {
                // The projection writes a validated record's key ID, so every row parses;
                // one that did not would name no key, and is left out.
                key_id: KeyId::parse(r.get(0)).ok()?,
                alg: r.get(1),
                public_key: r.get(2),
                valid_from: micros(r.get(3)),
                valid_until: r.get::<_, Option<i64>>(4).map(micros),
                revoked_at: r.get::<_, Option<i64>>(5).map(micros),
                registered: micros(r.get(6)),
            })
        })
        .collect())
}

/// The key of the surrogate actor a tenant made for an imported author (`issuer`
/// `actor`), the earliest when there are several. An ingest's read of what it wrote.
///
/// # Errors
///
/// The database's.
pub async fn surrogate_actor<C: PgClient>(
    client: &C,
    tenant: &str,
    kind: &str,
    raw: &str,
) -> Result<Option<String>, Error> {
    Ok(client
        .query_opt(
            "SELECT actor_key FROM view.actor
             WHERE tenant = $1 AND issuer = 'actor' AND kind = $2 AND raw = $3
             ORDER BY \"offset\" LIMIT 1",
            &[&tenant, &kind, &raw],
        )
        .await?
        .map(|r| r.get(0)))
}

/// The offset, in the tenant's `actors` partition, of the actor record a surrogate's row is
/// drawn from; `None` for any other actor and for one the tenant has no row for. The
/// erasure's read of its target (0126 A61), which holds the record itself to being a
/// surrogate's.
///
/// # Errors
///
/// The database's.
pub async fn surrogate_record<C: PgClient>(
    client: &C,
    tenant: &str,
    key: &str,
) -> Result<Option<u64>, Error> {
    Ok(client
        .query_opt(
            "SELECT \"offset\" FROM view.actor
             WHERE tenant = $1 AND actor_key = $2 AND issuer = 'actor'",
            &[&tenant, &key],
        )
        .await?
        .and_then(|r| u64::try_from(r.get::<_, i64>(0)).ok()))
}

/// Whether a tenant has a row for an actor key. A write's read of its target (a thread
/// on an account's talk page); it answers no principal.
///
/// # Errors
///
/// The database's.
pub async fn known<C: PgClient>(client: &C, tenant: &str, key: &str) -> Result<bool, Error> {
    Ok(client
        .query_opt(
            "SELECT 1 FROM view.actor WHERE tenant = $1 AND actor_key = $2",
            &[&tenant, &key],
        )
        .await?
        .is_some())
}

/// The tenant's own row for an actor key as a rename reads it: its kind, status and
/// name. A write's read of its target.
///
/// # Errors
///
/// The database's.
pub async fn named_row<C: PgClient>(
    client: &C,
    tenant: &str,
    key: &str,
) -> Result<Option<(String, String, Option<String>)>, Error> {
    Ok(client
        .query_opt(
            "SELECT kind, status, name FROM view.actor WHERE tenant = $1 AND actor_key = $2",
            &[&tenant, &key],
        )
        .await?
        .map(|r| (r.get(0), r.get(1), r.get(2))))
}

/// A registered account's name on the tenant's own row; `None` for any other kind of
/// actor. A rename's read of the accounts a login holds.
///
/// # Errors
///
/// The database's.
pub async fn registered_name<C: PgClient>(
    client: &C,
    tenant: &str,
    key: &str,
) -> Result<Option<String>, Error> {
    Ok(client
        .query_opt(
            "SELECT name FROM view.actor WHERE tenant = $1 AND actor_key = $2 AND kind = 'registered'",
            &[&tenant, &key],
        )
        .await?
        .and_then(|r| r.get(0)))
}

/// The keys of the actors an account operates, on the tenant and the instance (0024 §1).
/// A Nuke's read of what its target stands for.
///
/// # Errors
///
/// The database's.
pub async fn operated<C: tokio_postgres::GenericClient>(
    client: &C,
    tenant: &str,
    operator: &str,
) -> Result<Vec<String>, Error> {
    Ok(client
        .query(
            "SELECT DISTINCT actor_key FROM view.actor
             WHERE tenant IN ($1, '') AND operator = $2 AND actor_key <> $2",
            &[&tenant, &operator],
        )
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect())
}

/// The account that operates an actor, as the tenant's own row has it; `None` when there
/// is no row or the actor operates itself.
///
/// # Errors
///
/// The database's.
pub async fn operator_of<C: tokio_postgres::GenericClient>(
    client: &C,
    tenant: &str,
    key: &str,
) -> Result<Option<String>, Error> {
    Ok(client
        .query_opt(
            "SELECT operator FROM view.actor WHERE tenant = $1 AND actor_key = $2",
            &[&tenant, &key],
        )
        .await?
        .and_then(|r| r.get(0)))
}

/// The bots an account operates, by name: each one's key, name, status and groups. The
/// operator's own list; the handler decides who the caller is.
///
/// # Errors
///
/// The database's.
pub async fn operated_bots<C: tokio_postgres::GenericClient>(
    client: &C,
    tenant: &str,
    operator: &str,
) -> Result<Vec<(String, Option<String>, String, Vec<String>)>, Error> {
    Ok(client
        .query(
            "SELECT a.actor_key, a.name, a.status,
                    COALESCE((SELECT array_agg(DISTINCT m.\"group\" ORDER BY m.\"group\")
                              FROM view.membership m
                              WHERE m.tenant = a.tenant AND m.actor_key = a.actor_key), '{}')
             FROM view.actor a
             WHERE a.tenant = $1 AND a.operator = $2 AND a.kind = 'bot'
             ORDER BY lower(a.name)",
            &[&tenant, &operator],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
        .collect())
}

/// The groups an account is an explicit member of in the tenant's layer at `now`. A
/// membership write's read of its target.
///
/// # Errors
///
/// The database's.
pub async fn explicit_groups<C: PgClient>(
    client: &C,
    tenant: &str,
    key: &str,
    now: i64,
) -> Result<Vec<String>, Error> {
    Ok(client
        .query(
            "SELECT \"group\" FROM view.membership
             WHERE tenant = $1 AND actor_key = $2 AND layer = 'tenant'
               AND (expires IS NULL OR expires > $3)",
            &[&tenant, &key, &now],
        )
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect())
}

/// The groups with an explicit member in the tenant's layer at `now`.
///
/// # Errors
///
/// The database's.
pub async fn populated_groups<C: PgClient>(
    client: &C,
    tenant: &str,
    now: i64,
) -> Result<Vec<String>, Error> {
    Ok(client
        .query(
            "SELECT DISTINCT \"group\" FROM view.membership
             WHERE tenant = $1 AND layer = 'tenant' AND (expires IS NULL OR expires > $2)",
            &[&tenant, &now],
        )
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect())
}

/// Whether a tenant has an owner whose membership stands by the database's clock.
///
/// # Errors
///
/// The database's.
pub async fn has_owner<C: tokio_postgres::GenericClient>(
    client: &C,
    tenant: &str,
) -> Result<bool, Error> {
    Ok(client
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM view.membership
                            WHERE tenant = $1 AND \"group\" = 'owner'
                              AND (expires IS NULL OR expires > (extract(epoch FROM now()) * 1e6)::bigint))",
            &[&tenant],
        )
        .await?
        .get(0))
}

/// Whether an account has a block in force in the tenant's layer at `now`. A block
/// write's read of its target.
///
/// # Errors
///
/// The database's.
pub async fn blocked_in_tenant<C: PgClient>(
    client: &C,
    tenant: &str,
    key: &str,
    now: i64,
) -> Result<bool, Error> {
    Ok(client
        .query_opt(
            "SELECT 1 FROM view.block
             WHERE tenant = $1 AND actor_key = $2 AND layer = 'tenant'
               AND (expires IS NULL OR expires > $3)",
            &[&tenant, &key, &now],
        )
        .await?
        .is_some())
}

/// An actor's row as a request's identity is read from it: its name, kind, status and
/// operator, the last three as the view holds them.
#[derive(Debug, Clone)]
pub struct Standing {
    /// The account's name; none for an actor that has none.
    pub name: Option<String>,
    /// `registered`, `bot`, …
    pub kind: String,
    /// `active`, `disabled`, …
    pub status: String,
    /// A bot's operator.
    pub operator: Option<String>,
}

/// The tenant's own row for an actor key, as the identity of a request and a login read
/// it. It takes no viewer: it is the caller's own row, read to say who the caller is.
///
/// # Errors
///
/// The database's.
pub async fn standing<C: tokio_postgres::GenericClient>(
    client: &C,
    tenant: &str,
    key: &str,
) -> Result<Option<Standing>, Error> {
    Ok(client
        .query_opt(
            "SELECT name, kind, status, operator FROM view.actor WHERE tenant = $1 AND actor_key = $2",
            &[&tenant, &key],
        )
        .await?
        .map(|r| Standing {
            name: r.get(0),
            kind: r.get(1),
            status: r.get(2),
            operator: r.get(3),
        }))
}

/// The groups an actor is a member of at `now`, in microseconds. The identity's read of
/// the caller's own memberships.
///
/// # Errors
///
/// The database's.
pub async fn groups_in_force<C: tokio_postgres::GenericClient>(
    client: &C,
    tenant: &str,
    key: &str,
    now: i64,
) -> Result<Vec<String>, Error> {
    Ok(client
        .query(
            "SELECT \"group\" FROM view.membership
             WHERE tenant = $1 AND actor_key = $2 AND (expires IS NULL OR expires > $3)",
            &[&tenant, &key, &now],
        )
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect())
}

/// The blocks on an actor in force at `now`, in microseconds: what each removes (none
/// for a block of everything) and whether it blocks the addresses the actor uses. The
/// identity's read of the caller's own blocks.
///
/// # Errors
///
/// The database's.
pub async fn blocks_in_force<C: tokio_postgres::GenericClient>(
    client: &C,
    tenant: &str,
    key: &str,
    now: i64,
) -> Result<Vec<(Option<Vec<String>>, bool)>, Error> {
    Ok(client
        .query(
            "SELECT removes, autoblock FROM view.block
             WHERE tenant = $1 AND actor_key = $2 AND (expires IS NULL OR expires > $3)",
            &[&tenant, &key, &now],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect())
}

/// The tenant's own account of a normalized name: its key, kind and status. A login's read
/// of the account that is signing in. An imported page's author may have the same name,
/// from another issuer, and is nobody who logs in here.
///
/// # Errors
///
/// The database's.
pub async fn by_name<C: tokio_postgres::GenericClient>(
    client: &C,
    tenant: &str,
    name: &UserName,
) -> Result<Option<(String, String, String)>, Error> {
    Ok(client
        .query_opt(
            "SELECT actor_key, kind, status FROM view.actor
             WHERE tenant = $1 AND name = $2 AND local",
            &[&tenant, &name.as_str()],
        )
        .await?
        .map(|r| (r.get(0), r.get(1), r.get(2))))
}

// The rule that a chosen name differs from every name of the tenant's own by more than
// case is a rule across `view.actor`'s rows, so it is its owner's (22 §1.2 rule 13;
// 0129 §1); it is reached from here as every read is.
pub use crate::actors::name_taken;

/// The names of the accounts at `(tenants[i], keys[i])`, as `(tenant, key, name)`, for
/// those that have one. The operator's check of account names against their logins'
/// identities, which reads every tenant's.
///
/// # Errors
///
/// The database's.
pub async fn names_of<C: tokio_postgres::GenericClient>(
    client: &C,
    tenants: &[String],
    keys: &[String],
) -> Result<Vec<(String, String, String)>, Error> {
    Ok(client
        .query(
            "SELECT v.tenant, v.actor_key, v.name
               FROM unnest($1::text[], $2::text[]) AS p(tenant, key)
               JOIN view.actor v ON v.tenant = p.tenant AND v.actor_key = p.key
              WHERE v.name IS NOT NULL",
            &[&tenants, &keys],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect())
}

/// The keys of the tenant's own registered accounts and bots with these names. The
/// notification consumer's read of who a mention addresses; it runs behind the write
/// path and takes no viewer.
///
/// # Errors
///
/// The database's.
pub async fn accounts_named<C: PgClient>(
    client: &C,
    tenant: &str,
    names: &[UserName],
) -> Result<Vec<String>, Error> {
    let names: Vec<&str> = names.iter().map(UserName::as_str).collect();
    Ok(client
        .query(
            "SELECT actor_key FROM view.actor WHERE tenant = $1 AND name = ANY($2)
               AND local AND kind IN ('registered', 'bot')",
            &[&tenant, &names],
        )
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect())
}

/// The members of a group on the tenant as of a membership record in the `actors`
/// partition: those whose membership was recorded before the offset `before` and had not
/// lapsed at `at` (microseconds). The notification consumer's read of who a group's
/// notification addresses.
///
/// # Errors
///
/// The database's.
pub async fn members_before<C: PgClient>(
    client: &C,
    tenant: &str,
    group: &str,
    before: i64,
    at: i64,
) -> Result<Vec<String>, Error> {
    Ok(client
        .query(
            "SELECT actor_key FROM view.membership
             WHERE tenant = $1 AND \"group\" = $2 AND layer = 'tenant'
               AND \"offset\" < $3 AND (expires IS NULL OR expires > $4)",
            &[&tenant, &group, &before, &at],
        )
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect())
}

/// The owners of a tenant, by actor key, in key order: every row of the `owner` group,
/// whatever its layer or expiry, as the operator's commands read it.
///
/// # Errors
///
/// The database's.
pub async fn owners<C: PgClient>(client: &C, tenant: &str) -> Result<Vec<String>, Error> {
    Ok(client
        .query(
            "SELECT actor_key FROM view.membership
              WHERE tenant = $1 AND \"group\" = 'owner' ORDER BY actor_key",
            &[&tenant],
        )
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect())
}

/// Whether an actor is among [`owners`]. The operator's check before a tenant's
/// lifecycle act.
///
/// # Errors
///
/// The database's.
pub async fn is_owner<C: PgClient>(client: &C, tenant: &str, key: &str) -> Result<bool, Error> {
    Ok(client
        .query_opt(
            "SELECT 1 FROM view.membership WHERE tenant = $1 AND \"group\" = 'owner' AND actor_key = $2",
            &[&tenant, &key],
        )
        .await?
        .is_some())
}

/// The tenant's own accounts that have one of these keys or one of these names, as
/// `(key, name)`. An adoption's read of what the tenant already holds of its accounts. One
/// that vanished (07 §3.2) shows a placeholder, which is no name of its own: it is found by
/// that, which no other can have, and not by its key.
///
/// # Errors
///
/// The database's.
pub async fn named_accounts<C: PgClient>(
    client: &C,
    tenant: &str,
    keys: &[String],
    names: &[String],
) -> Result<Vec<(String, String)>, Error> {
    Ok(client
        .query(
            "SELECT actor_key, name FROM view.actor
              WHERE tenant = $1 AND local AND name = ANY($3)
             UNION
             SELECT actor_key, name FROM view.actor
              WHERE tenant = $1 AND local AND name IS NOT NULL AND actor_key = ANY($2)
                AND status <> 'vanished'",
            &[&tenant, &keys, &names],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect())
}

/// A row of an actor key on any tenant, the first by tenant: the tenant and the name.
/// The operator's migration of accounts to logins reads it, across tenants.
///
/// # Errors
///
/// The database's.
pub async fn anywhere<C: tokio_postgres::GenericClient>(
    client: &C,
    key: &str,
) -> Result<Option<(String, Option<String>)>, Error> {
    Ok(client
        .query_opt(
            "SELECT tenant, name FROM view.actor WHERE actor_key = $1 ORDER BY tenant LIMIT 1",
            &[&key],
        )
        .await?
        .map(|r| (r.get(0), r.get(1))))
}
