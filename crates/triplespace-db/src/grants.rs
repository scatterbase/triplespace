//! The roles and grants that enforce `private`'s privacy (0013 §4), applied so that they
//! converge: [`ensure`] creates any role that is missing and gives what is missing of the
//! grants the migrations give and of each partition's, and the migration runner calls it on
//! every run. It asks before it changes anything, so where nothing is missing it locks
//! nothing that a running server would notice (A142). A database restored from `pg_dump` onto another server, which has none of the roles,
//! or restored with `--no-privileges`, is made whole by `triplespace migrate` (08 §6.7).
//!
//! A log partition's child table is created when the partition is, so its grant is given
//! then, by [`grant_partition`], and again by every [`ensure`]. A private partition, whose
//! `export` is [`PRIVATE_EXPORT`], is hidden from every role but the accounts role: its
//! child table by its grant, and its rows in the parent `log.record` by row-level security
//! ([`POLICIES`]), since Postgres checks privileges only on the table a query names. The
//! tenants' `accounts` and the instance's `logins` are private (0013 A139).

use tokio_postgres::GenericClient;

use scatter_log_postgres::ids::{partition_from_db, record_table};

/// The roles the migrations create.
pub mod role {
    /// The server and the ingester.
    pub const SERVER: &str = "ts_server";
    /// `triplespace-accounts`.
    pub const ACCOUNTS: &str = "ts_accounts";
    /// `triplespace-notify`.
    pub const NOTIFY: &str = "ts_notify";
    /// `triplespace-federation`.
    pub const FEDERATION: &str = "ts_federation";
    /// `verify`, read-only on the log.
    pub const VERIFY: &str = "ts_verify";
    /// The provisioner (0111 §3): a member of [`SERVER`] that may also execute
    /// [`super::CREATE_RECORD_TABLE`] and [`super::CREATE_SEQUENCE`].
    pub const PROVISION: &str = "ts_provision";

    /// Every role, in the order the migrations create them: `0004_roles`'s, then
    /// `0041_provision`'s.
    pub const ALL: [&str; 6] = [SERVER, ACCOUNTS, NOTIFY, FEDERATION, VERIFY, PROVISION];
}

/// The function that creates a registered partition's record table as the database owner,
/// which [`role::PROVISION`] may execute (`0041_provision`; 0111 §3).
pub const CREATE_RECORD_TABLE: &str = "log.create_record_table";

/// The function that creates one sequence of a tenant as the database owner, which
/// [`role::PROVISION`] may execute (`0041_provision`; 0111 A1).
pub const CREATE_SEQUENCE: &str = "log.create_sequence";

/// The function that freezes or unfreezes a tenant partition's record table: a trigger
/// that refuses inserts, attached or dropped (`0043_tenant_lifecycle`; 0111 A3).
pub const SET_FROZEN: &str = "log.set_frozen";

/// The function that drops an erased tenant's record tables, log bookkeeping rows and
/// sequences (`0043_tenant_lifecycle`; 0111 A3).
pub const DROP_TENANT_STORAGE: &str = "log.drop_tenant_storage";

/// The SQLSTATE a frozen tenant's record table refuses an insert with.
pub const FROZEN_SQLSTATE: &str = "TSFRZ";

/// The `export` of a partition hidden from every role but [`role::ACCOUNTS`], as
/// `log.partition` holds it (0013 A139).
pub const PRIVATE_EXPORT: &str = "private";

/// Every grant the migrations give, in their order: `0004_roles`'s after its role
/// creation, then each later migration's. Every statement is idempotent. A migration that
/// adds a grant adds it here too: `every_migration_grant_is_ensured` fails until it does,
/// and the database test `ensure_restores_what_migrations_granted` compares the result.
pub const GRANTS: &str = "
GRANT USAGE ON SCHEMA log, view, ops TO ts_server, ts_accounts, ts_notify, ts_federation;
GRANT USAGE ON SCHEMA log TO ts_verify;
GRANT USAGE ON SCHEMA private TO ts_accounts, ts_notify, ts_federation;
GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA log, view, ops TO ts_server, ts_accounts, ts_notify, ts_federation;
GRANT USAGE, SELECT, UPDATE ON ALL SEQUENCES IN SCHEMA log, view, ops TO ts_server, ts_accounts, ts_notify, ts_federation;
GRANT SELECT ON ALL TABLES IN SCHEMA log TO ts_verify;
GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA private TO ts_accounts;
ALTER DEFAULT PRIVILEGES IN SCHEMA log, view, ops GRANT SELECT, INSERT, UPDATE, DELETE ON TABLES TO ts_server, ts_accounts, ts_notify, ts_federation;
ALTER DEFAULT PRIVILEGES IN SCHEMA log, view, ops GRANT USAGE, SELECT, UPDATE ON SEQUENCES TO ts_server, ts_accounts, ts_notify, ts_federation;
ALTER DEFAULT PRIVILEGES IN SCHEMA log GRANT SELECT ON TABLES TO ts_verify;
ALTER DEFAULT PRIVILEGES IN SCHEMA private GRANT SELECT, INSERT, UPDATE, DELETE ON TABLES TO ts_accounts;
GRANT SELECT, INSERT, UPDATE, DELETE ON private.inbox, private.inbox_state TO ts_notify, ts_accounts;
GRANT SELECT ON private.watch TO ts_notify;
GRANT SELECT ON private.email TO ts_notify;
GRANT USAGE, SELECT, UPDATE ON ALL SEQUENCES IN SCHEMA private TO ts_accounts;
ALTER DEFAULT PRIVILEGES IN SCHEMA private GRANT USAGE, SELECT, UPDATE ON SEQUENCES TO ts_accounts;
GRANT SELECT ON private.preference TO ts_notify;
REVOKE ALL ON FUNCTION ops.caller_session(text, text), ops.caller_key(text, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION ops.caller_session(text, text), ops.caller_key(text, text) TO ts_server, ts_accounts;
GRANT ts_server TO ts_provision;
REVOKE ALL ON FUNCTION log.create_record_table(bigint) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION log.create_record_table(bigint) TO ts_provision;
REVOKE ALL ON FUNCTION log.create_sequence(text, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION log.create_sequence(text, text) TO ts_provision;
REVOKE ALL ON FUNCTION log.set_frozen(bigint, boolean) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION log.set_frozen(bigint, boolean) TO ts_provision;
REVOKE ALL ON FUNCTION log.drop_tenant_storage(text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION log.drop_tenant_storage(text) TO ts_provision;
REVOKE ALL ON FUNCTION ops.autoblock_note(text, text, text, integer), ops.autoblock_for(text, text, text), ops.autoblock_list(text), ops.autoblock_lift(text, bigint) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION ops.autoblock_note(text, text, text, integer), ops.autoblock_for(text, text, text), ops.autoblock_list(text), ops.autoblock_lift(text, bigint) TO ts_server, ts_accounts;
REVOKE ALL ON FUNCTION ops.ip_block_set(text, text, text[], text, text, timestamptz, boolean, boolean), ops.ip_block_for(text, text), ops.ip_block_list(text, text), ops.ip_block_lift(text, text, bigint) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION ops.ip_block_set(text, text, text[], text, text, timestamptz, boolean, boolean), ops.ip_block_for(text, text), ops.ip_block_list(text, text), ops.ip_block_lift(text, text, bigint) TO ts_server, ts_accounts;
GRANT MAINTAIN ON ALL TABLES IN SCHEMA log, view TO ts_server;
ALTER DEFAULT PRIVILEGES IN SCHEMA log, view GRANT MAINTAIN ON TABLES TO ts_server;
GRANT MAINTAIN ON ALL TABLES IN SCHEMA private TO ts_accounts;
ALTER DEFAULT PRIVILEGES IN SCHEMA private GRANT MAINTAIN ON TABLES TO ts_accounts;
REVOKE INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA log FROM ts_notify, ts_federation;
REVOKE USAGE, UPDATE ON ALL SEQUENCES IN SCHEMA log FROM ts_notify, ts_federation;
REVOKE UPDATE, DELETE ON ALL TABLES IN SCHEMA log FROM ts_server, ts_accounts;
GRANT UPDATE (next_offset) ON log.partition TO ts_server, ts_accounts;
GRANT UPDATE (newest_at) ON log.partition TO ts_server, ts_accounts;
GRANT UPDATE (body, erased, erased_by), DELETE ON log.record TO ts_server, ts_accounts;
ALTER DEFAULT PRIVILEGES IN SCHEMA log REVOKE INSERT, UPDATE, DELETE ON TABLES FROM ts_notify, ts_federation;
ALTER DEFAULT PRIVILEGES IN SCHEMA log REVOKE USAGE, UPDATE ON SEQUENCES FROM ts_notify, ts_federation;
ALTER DEFAULT PRIVILEGES IN SCHEMA log REVOKE UPDATE, DELETE ON TABLES FROM ts_server, ts_accounts;
";

/// The row-level security of `log.record` that `0034_record_policies` and
/// `0105_private_partitions` give, each policy created only where it is missing: a restore
/// onto a server without the roles a policy names leaves it out, and the table, its
/// security enabled, then shows the public roles nothing. Each statement locks `log.record`,
/// which every reader and writer of the log then waits behind, so [`ensure`] asks first
/// whether anything of it is missing ([`POLICY_NAMES`]). A policy that exists is left alone,
/// and a migration that changes one gives it a new name. A migration that adds or changes a policy adds it here too:
/// `every_migration_grant_is_ensured` fails until it does.
pub const POLICIES: &str = "
ALTER TABLE log.record ENABLE ROW LEVEL SECURITY;
DO $$ BEGIN
IF NOT EXISTS (SELECT 1 FROM pg_policy WHERE polrelid = 'log.record'::regclass AND polname = 'ts_accounts_reads_all') THEN
CREATE POLICY ts_accounts_reads_all ON log.record TO ts_accounts USING (true) WITH CHECK (true);
END IF;
IF NOT EXISTS (SELECT 1 FROM pg_policy WHERE polrelid = 'log.record'::regclass AND polname = 'ts_public_skips_private') THEN
CREATE POLICY ts_public_skips_private ON log.record TO ts_server, ts_notify, ts_federation, ts_verify USING (partition NOT IN (SELECT p.partition FROM log.partition p WHERE p.export = 'private')) WITH CHECK (partition NOT IN (SELECT p.partition FROM log.partition p WHERE p.export = 'private'));
END IF;
END $$;
";

/// The policies of [`POLICIES`].
pub const POLICY_NAMES: [&str; 2] = ["ts_accounts_reads_all", "ts_public_skips_private"];

/// What [`ensure`] did.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Ensured {
    /// The roles it created, which the server did not have.
    pub created_roles: Vec<String>,
    /// What it gave, or took back, because it was missing or should not be there: each
    /// statement. Empty where the database had everything.
    pub given: Vec<String>,
    /// Whether `log.record` lacked its row-level security or a policy, and was given it.
    pub policies: bool,
}

/// Creates every role in [`role::ALL`] the server lacks, returning those it created.
/// Needs `CREATEROLE`. The migration runner calls it before any migration, so that
/// `0004_roles` finds them made: two sessions creating one role at once fail with
/// `unique_violation`, which `0004_roles` does not catch, and this does.
pub async fn ensure_roles<C: GenericClient>(
    client: &C,
) -> Result<Vec<String>, tokio_postgres::Error> {
    let mut created = Vec::new();
    let existing: Vec<String> = client
        .query(
            "SELECT rolname::text FROM pg_roles WHERE rolname = ANY($1)",
            &[&role::ALL.as_slice()],
        )
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect();
    for r in role::ALL {
        if existing.iter().any(|e| e == r) {
            continue;
        }
        // Another session may create it between the check and here, as two databases on
        // one server migrating at once would: that is what was wanted. A concurrent
        // creation is reported as `unique_violation`, a prior one as `duplicate_object`.
        client
            .batch_execute(&format!(
                "DO $$ BEGIN CREATE ROLE {r} NOLOGIN; \
                 EXCEPTION WHEN duplicate_object OR unique_violation THEN NULL; END $$;"
            ))
            .await?;
        created.push(r.to_string());
    }
    Ok(created)
}

/// Creates every role the server lacks ([`ensure_roles`]), then gives what the database
/// lacks of [`GRANTS`], of each partition's grant and of [`POLICIES`]. Idempotent; run by the
/// migration runner after every run, so that a database restored without its roles or its
/// grants regains them (0013 §4; 08 §6.7). Where nothing is missing it only reads (A142).
///
/// Granting needs to own the objects, as the role that ran the migrations, or restored the
/// database with `--no-owner`, does. Default privileges are set for the role that runs
/// it, which is the one that will create later tables and partitions.
pub async fn ensure<C: GenericClient>(client: &C) -> Result<Ensured, tokio_postgres::Error> {
    let created_roles = ensure_roles(client).await?;
    let mut wanted = GRANTS.to_owned();
    for row in client
        .query(
            "SELECT partition, export FROM log.partition ORDER BY partition",
            &[],
        )
        .await?
    {
        let partition = partition_from_db(row.get::<_, i64>(0));
        let export: String = row.get(1);
        wanted += &partition_grants(partition, export == PRIVATE_EXPORT);
    }
    let given = crate::acl::missing(client, &role::ALL, &wanted).await?;
    if !given.is_empty() {
        client.batch_execute(&given.join(";\n")).await?;
    }
    let policies: bool = client
        .query_one(
            "SELECT NOT c.relrowsecurity OR (SELECT count(*) FROM pg_policy p
                                              WHERE p.polrelid = c.oid AND p.polname = ANY($1)) < $2
             FROM pg_class c WHERE c.oid = 'log.record'::regclass",
            &[
                &POLICY_NAMES.as_slice(),
                &i64::try_from(POLICY_NAMES.len()).unwrap_or(i64::MAX),
            ],
        )
        .await?
        .get(0);
    if policies {
        client.batch_execute(POLICIES).await?;
    }
    Ok(Ensured {
        created_roles,
        given,
        policies,
    })
}

/// Grants a partition's record table to the roles that may see it. A private partition
/// ([`PRIVATE_EXPORT`]) is granted to the accounts role alone and revoked from the others.
/// A role that writes the log may add rows to this table, as a bulk append does; what it
/// updates or deletes, to erase or to compact, it reaches through `log.record` (0013 A126). The
/// public API's role may vacuum either (`MAINTAIN`), which shows it no row: the erasure
/// worker connects as it (01 §5.2; 0013 A121).
pub async fn grant_partition<C: GenericClient>(
    client: &C,
    partition: u64,
    private: bool,
) -> Result<(), tokio_postgres::Error> {
    client
        .batch_execute(&partition_grants(partition, private))
        .await
}

/// The statements of [`grant_partition`].
pub(crate) fn partition_grants(partition: u64, private: bool) -> String {
    let table = record_table(partition);
    if private {
        format!(
            "REVOKE ALL ON {table} FROM {}, {}, {}, {};
             GRANT SELECT, INSERT ON {table} TO {};
             GRANT MAINTAIN ON {table} TO {};",
            role::SERVER,
            role::NOTIFY,
            role::FEDERATION,
            role::VERIFY,
            role::ACCOUNTS,
            role::SERVER
        )
    } else {
        format!(
            "GRANT SELECT, INSERT ON {table} TO {}, {};
             GRANT SELECT ON {table} TO {}, {}, {};
             GRANT MAINTAIN ON {table} TO {};",
            role::SERVER,
            role::ACCOUNTS,
            role::NOTIFY,
            role::FEDERATION,
            role::VERIFY,
            role::SERVER
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn normalized(s: &str) -> String {
        s.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// The statements of migrations that a later one took back, and the one that did.
    /// `0105_private_partitions` put `ts_public_skips_private` in this policy's place.
    const REPLACED: [&str; 2] = [
        "CREATE POLICY ts_public_skips_accounts ON log.record ",
        "DROP POLICY IF EXISTS ts_public_skips_accounts ON log.record",
    ];

    /// Every `GRANT`, `ALTER DEFAULT PRIVILEGES`, `CREATE POLICY` and row-level security
    /// statement in a migration is in [`GRANTS`] or [`POLICIES`], so that a restored
    /// database regains it (0013 §4), but for those of [`REPLACED`].
    #[test]
    fn every_migration_grant_is_ensured() {
        let ensured = normalized(&format!("{GRANTS}{POLICIES}"));
        let mut seen = 0;
        for (crate_name, m) in crate::migrator().migrations() {
            let sql = m
                .sql
                .lines()
                .filter(|l| !l.trim_start().starts_with("--"))
                .collect::<Vec<_>>()
                .join("\n");
            for stmt in sql.split(';') {
                let stmt = normalized(stmt);
                let upper = stmt.to_ascii_uppercase();
                if upper.starts_with("GRANT ")
                    || upper.starts_with("REVOKE ")
                    || upper.starts_with("ALTER DEFAULT PRIVILEGES")
                    || upper.starts_with("CREATE POLICY")
                    || upper.starts_with("ALTER POLICY")
                    || upper.starts_with("DROP POLICY")
                    || upper.contains("ROW LEVEL SECURITY")
                {
                    seen += 1;
                    if REPLACED.iter().any(|r| stmt.starts_with(r)) {
                        continue;
                    }
                    assert!(
                        ensured.contains(&format!("{stmt};")),
                        "{crate_name}/{}: `{stmt}` is not in grants::GRANTS",
                        m.name
                    );
                }
            }
        }
        assert!(seen >= 22, "found only {seen} grant statements");
    }

    /// The policies hide the partitions [`ensure`] and [`grant_partition`]'s callers call
    /// private, and the accounts and the logins are among them (0013 A139).
    #[test]
    fn the_policies_hide_the_private_partitions() {
        // Each is asked for by its name before any is made (A142).
        assert_eq!(
            POLICIES.matches("CREATE POLICY ").count(),
            POLICY_NAMES.len()
        );
        for name in POLICY_NAMES {
            assert!(
                POLICIES.contains(&format!("CREATE POLICY {name} ON")),
                "{name}"
            );
        }
        assert!(POLICIES.contains(&format!("p.export = '{PRIVATE_EXPORT}'")));
        assert_eq!(
            scatter_log::registry::Export::Private.as_str(),
            PRIVATE_EXPORT
        );
        let registry = scatter_log::registry::GraphRegistry::embedded();
        for name in ["accounts", "logins"] {
            let (graph, _) = registry.lookup(name).expect("a registered graph");
            assert_eq!(graph.export.as_str(), PRIVATE_EXPORT, "{name}");
        }
    }
}
