//! The `triplespace` binary.

#![forbid(unsafe_code)]

// The process allocator is mimalloc (0033 §2, A24): glibc's `malloc` and `free` were a
// third of a Wikidata sync's instructions (docs/testing/performance.md §8). Built without the
// default `mimalloc` feature, the binary uses the system allocator, for heap tools.
#[cfg(feature = "mimalloc")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

use anyhow::Result;
use clap::{Parser, Subcommand};
use triplespace_cli::{
    accounts, adopt, backup_key, blobs, challenge, compact, credential, dump, env_file, fetch,
    follow, forwarder, import_pages, instance, job, key, log_bundle, logins, mediawiki_dump,
    oauth_client, provider, provision, reconcile, registry, restore, rights, role, settings, setup,
    source, sparql_sync, status, sync, tenant, worker,
};

/// Triplespace: a Wikibase as an append-only log.
#[derive(Debug, Parser)]
#[command(name = "triplespace", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
    /// Report what this run uses from the catalogues (permissions, settings, log events) to
    /// this file, one `{kind} {name}` line each, for `tools/probe_report.py` (0107 §1). For
    /// test runs; off unless set.
    #[arg(long, global = true, env = "TRIPLESPACE_PROBE")]
    probe: Option<std::path::PathBuf>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// The instance: create it, or set it up by question and answer; its forwarder keys.
    Instance {
        #[command(subcommand)]
        command: InstanceCommand,
    },
    /// Tenants: create one on an existing instance, by flags or by question and answer;
    /// list them (0018; 0079).
    Tenant {
        #[command(subcommand)]
        command: tenant::TenantCommand,
    },
    /// Carry out tenant requests: a long-running process beside the server, or `--once`
    /// (0111 §3).
    Provision(provision::Provision),
    /// Adopt a frozen Wikibase from its XML dump into a tenant (0035).
    Adopt(adopt::Adopt),
    /// Import pages from any wiki's MediaWiki XML export into a tenant (0008 §9).
    Import(import_pages::Import),
    /// The job queue: list, start, cancel, pause and resume (0104 §4).
    Job {
        #[command(subcommand)]
        command: job::JobCommand,
    },
    /// Sync a provider's dump into its mirror (0002 §8.4).
    Sync(sync::Sync),
    /// Follow a provider's wiki by its recent changes (0092 §1).
    Follow(follow::Follow),
    /// Queue entities for a provider's or source's follower to fetch (0070 §3).
    Fetch(fetch::Fetch),
    /// Keep a triplestore current from an instance's SPARQL Update stream (0032 §6).
    SparqlSync(sparql_sync::SparqlSync),
    /// Compact a provider's mirror by the keys of a range of its records (0013 §3, A96).
    Compact(compact::Compact),
    /// A credential registry's issuer: carry out its requests, and its signing key
    /// (0122 §9).
    Credential {
        #[command(subcommand)]
        command: credential::Credential,
    },
    /// The bot password a provider's follower logs in with (0092 §10).
    UpstreamLogin {
        #[command(subcommand)]
        command: follow::UpstreamLogin,
    },
    /// A tenant's entity sources (0078 §1).
    Source {
        #[command(subcommand)]
        command: source::SourceCommand,
    },
    /// The work queue: run the worker, and list, retry or discard parked items (03 §6.1).
    Worker {
        #[command(subcommand)]
        command: worker::WorkerCommand,
    },
    /// The `reconcile:default` policy record, the instance's or a tenant's (0004 §9).
    Reconcile {
        #[command(subcommand)]
        command: reconcile::ReconcileCommand,
    },
    /// A tenant's role bindings: which of its properties play a role (06 §1.3).
    Role {
        #[command(subcommand)]
        command: role::RoleCommand,
    },
    /// What the registry this binary embeds means for the tenants' sources (0078 §3, §9).
    Registry {
        #[command(subcommand)]
        command: registry::RegistryCommand,
    },
    /// Passwords of primary accounts (0007 §3).
    Password {
        #[command(subcommand)]
        command: PasswordCommand,
    },
    /// Subsidiary accounts and their API keys (0024).
    Subsidiary {
        #[command(subcommand)]
        command: accounts::Subsidiary,
    },
    /// Registration and login challenges (0087 §9).
    Challenge {
        #[command(subcommand)]
        command: ChallengeCommand,
    },
    /// Restore an instance from a backup bundle into an empty database (0103 A2, A9).
    Restore(restore::Restore),
    /// The backup key set: generate a holder's key, register the set, show it, unseal a
    /// share of a backup, reseal a backup to another set (0103 A3).
    BackupKey {
        #[command(subcommand)]
        command: backup_key::BackupKey,
    },
    /// The instance key: rotate it, or repair a tenant's copy of its chain (01 §4.3;
    /// 0006 A54, A73).
    Key {
        #[command(subcommand)]
        command: key::Key,
    },
    /// Client credentials for logging in through external issuers (0088 §3).
    OauthClient {
        #[command(subcommand)]
        command: oauth_client::OAuthClient,
    },
    /// Settings: a tenant's, the instance's, its defaults and locks (0085 §3).
    Settings {
        #[command(subcommand)]
        command: settings::Settings,
    },
    /// Memberships, as instance acts: appointing owners among them (09 §3.6).
    Member {
        #[command(subcommand)]
        command: rights::Member,
    },
    /// Group definitions (09 §3.2).
    Group {
        #[command(subcommand)]
        command: rights::GroupCommand,
    },
    /// ACLs on pages, namespaces, sets and the tenant (09 §4).
    Acl {
        #[command(subcommand)]
        command: rights::AclCommand,
    },
    /// Write a tenant's dumps: the resolved view and the local graph (02 §4.1).
    Dump(dump::Dump),
    /// Write a whole tenant as a MediaWiki dump that a stock MediaWiki with Wikibase can
    /// import: the way out, should Triplespace fail (0130).
    MediawikiDump(mediawiki_dump::MediawikiDump),
    /// Sign every partition's new head and unsigned full segments (0006 §6).
    Checkpoint(log_bundle::Checkpoint),
    /// Write a bundle of the log (0006 §9.1, §9.2; 0103 §1). One of a log that has lost
    /// records is written to its end, and the command then names them and fails (0103 A24).
    Export(log_bundle::Export),
    /// Verify a bundle: that nothing in it is changed or lost, and that a backup has
    /// everything a restore asks of it (0006 §9.3, A82).
    Verify(log_bundle::Verify),
    /// Check the blob store against the log: every file a record names is there, and
    /// with `--depth full` intact (0039 §14).
    VerifyBlobs(blobs::VerifyBlobs),
    /// Copy the files' bytes a backup carries into the blob store: the file step of a
    /// restore, alone.
    RestoreBlobs(restore::RestoreBlobs),
    /// Partitions, heads and projection lags, and any migration not yet applied.
    Status(status::Status),
    /// Apply the migrations this binary carries that the database has not applied.
    Migrate(status::Database),
    /// Instance logins: the migration of tenant-account credentials (0089 §15).
    Logins {
        #[command(subcommand)]
        command: logins::LoginsCommand,
    },
    /// Empty the views and replay every projection from the log. Refused, with nothing
    /// changed, where the log has lost records, unless told to go on (0006 A83).
    Rebuild(status::Rebuild),
}

#[derive(Debug, Subcommand)]
enum PasswordCommand {
    /// Set or replace an account's password from a file or `TRIPLESPACE_PASSWORD`.
    Set(accounts::PasswordSet),
}

#[derive(Debug, Subcommand)]
enum ChallengeCommand {
    /// Print a solution of a challenge.
    Solve(challenge::Solve),
}

#[derive(Debug, Subcommand)]
#[allow(clippy::large_enum_variant)] // parsed once from the command line
enum InstanceCommand {
    /// Create the instance and its primary tenant.
    Create(instance::Create),
    /// Create the instance and its primary tenant by question and answer, then offer to
    /// add more tenants (0018 A36).
    Setup(setup::InstanceSetup),
    /// Forwarder keys, which let a proxy vouch for the client address (0057 §10).
    Forwarder {
        #[command(subcommand)]
        command: forwarder::Forwarder,
    },
    /// Provider mirrors on a running instance (0018 A40).
    Provider {
        #[command(subcommand)]
        command: provider::Provider,
    },
}

fn main() -> Result<()> {
    // Before the runtime starts: the `.env` file is read into the environment (23 §5.1).
    env_file::load()?;
    run()
}

#[tokio::main]
async fn run() -> Result<()> {
    let cli = Cli::parse();
    if let Some(path) = &cli.probe {
        triplespace_cli::probe::start(path)?;
    }
    match cli.command {
        Command::Instance {
            command: InstanceCommand::Create(args),
        } => instance::run(args).await,
        Command::Instance {
            command: InstanceCommand::Setup(args),
        } => setup::run_instance(args).await,
        Command::Instance {
            command: InstanceCommand::Forwarder { command },
        } => forwarder::run(command).await,
        Command::Instance {
            command: InstanceCommand::Provider { command },
        } => provider::run(command).await,
        Command::Tenant { command } => tenant::run(command).await,
        Command::Provision(args) => provision::run(args).await,
        Command::Adopt(args) => adopt::run(args).await,
        Command::Import(args) => import_pages::run(args).await,
        Command::Job { command } => job::run(command).await,
        Command::Sync(args) => sync::run(args).await,
        Command::Follow(args) => follow::run(args).await,
        Command::Fetch(args) => fetch::run(args).await,
        Command::SparqlSync(args) => sparql_sync::run(args).await.map(|_| ()),
        Command::Compact(args) => compact::run(args).await,
        Command::Credential { command } => credential::run(command).await,
        Command::UpstreamLogin { command } => follow::run_login(command).await,
        Command::Source { command } => source::run(command).await,
        Command::Reconcile { command } => reconcile::run(command).await,
        Command::Role { command } => role::run(command).await,
        Command::Worker { command } => worker::run(command).await,
        Command::Registry { command } => registry::run(command).await,
        Command::Password {
            command: PasswordCommand::Set(args),
        } => accounts::run_password_set(args).await,
        Command::Subsidiary { command } => accounts::run_subsidiary(command).await,
        Command::Challenge {
            command: ChallengeCommand::Solve(args),
        } => challenge::run(&args),
        Command::BackupKey { command } => backup_key::run(command).await,
        Command::Key { command } => key::run(command).await,
        Command::Restore(args) => restore::run(args).await,
        Command::OauthClient { command } => oauth_client::run(command).await,
        Command::Settings { command } => settings::run(command).await,
        Command::Member { command } => rights::run_member(command).await,
        Command::Group { command } => rights::run_group(command).await,
        Command::Acl { command } => rights::run_acl(command).await,
        Command::Dump(args) => dump::run(args).await,
        Command::MediawikiDump(args) => mediawiki_dump::run(args).await,
        Command::Checkpoint(args) => log_bundle::run_checkpoint(args).await,
        Command::Export(args) => log_bundle::run_export(args).await,
        Command::Verify(args) => log_bundle::run_verify(args).await,
        Command::VerifyBlobs(args) => blobs::run_verify_blobs(args).await,
        Command::RestoreBlobs(args) => restore::run_blobs(args).await,
        Command::Status(args) => status::run_status(args).await,
        Command::Migrate(args) => status::migrate(args).await,
        Command::Logins { command } => logins::run(command).await,
        Command::Rebuild(args) => status::rebuild(args).await,
    }
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory as _;

    use super::*;

    /// Every command's `--key-file` is the instance key's and reads the one variable that
    /// names it (0006 A75), so that an instance is not created with one key and served with
    /// another; but for `credential`'s, which are issuers' keys.
    #[test]
    fn every_command_takes_the_instance_key_from_one_variable() {
        fn visit(command: &clap::Command, path: &str, found: &mut usize) {
            for arg in command.get_arguments().filter(|a| a.get_id() == "key_file") {
                let env = arg.get_env().and_then(|e| e.to_str());
                if path.starts_with("triplespace credential") {
                    continue;
                }
                assert_eq!(env, Some("TRIPLESPACE_KEY_FILE"), "{path}");
                *found += 1;
            }
            for sub in command.get_subcommands() {
                visit(sub, &format!("{path} {}", sub.get_name()), found);
            }
        }
        let mut found = 0;
        visit(&Cli::command(), "triplespace", &mut found);
        assert!(found > 10, "{found}");
    }
}
