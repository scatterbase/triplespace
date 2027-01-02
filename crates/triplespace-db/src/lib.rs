//! The database layer of a Triplespace instance (0013 §4–7; 0005 §2): the `view`,
//! `private` and `ops` schemas and their migrations, the runner that applies every
//! crate's migrations in build order and records them in `ops.migration`, the roles and
//! grants that enforce `private`'s privacy, connection pools, and replica routing by
//! WAL position.
//!
//! - [`migrate`]: [`Migrator`], which applies `scatter-log-postgres`'s migrations and then
//!   this crate's ([`MIGRATIONS`]), checksummed, idempotent, recorded;
//! - [`private`]: the portability class of every `private` table (0027 §2), checked
//!   against the live schema;
//! - [`ops`]: what a backup does with every `ops` table (0103 A4), likewise checked;
//! - [`grants`]: the roles and every grant, ensured on every migration run so that a
//!   restored database regains them, and per-partition grants, including the accounts
//!   partition's exclusion;
//! - [`pool`]: `deadpool-postgres` pools from a URL, and [`pool::bounded`], which cancels a
//!   query that runs too long or whose caller has gone;
//! - [`lease`]: one connection per pool for each request, which its units of work share;
//! - [`routing`]: read-your-writes across replicas by LSN (0013 §7);
//! - [`projection_state`]: `ops.projection_state`, how far each projection has replayed;
//! - [`rebuild`]: `ops.rebuild`, the mark of a rebuild that has not finished.
//!
//! Tests run against a real database named by `TRIPLESPACE_TEST_DATABASE_URL`.

mod acl;
pub mod grants;
pub mod lease;
pub mod migrate;
pub mod ops;
pub mod pool;
pub mod private;
pub mod projection_state;
pub mod rebuild;
pub mod routing;
pub mod scratch;
pub mod stores;

pub use migrate::{Applied, MigrateError, Migrator};
pub use scatter_log_postgres::Migration;
/// The one conversion between 64-bit IDs and the `bigint` columns that store them (0018
/// §2), for the crates above this one that write SQL without depending on
/// `scatter-log-postgres`: a partition ID read as `i64` is half the time negative.
pub use scatter_log_postgres::ids;
/// The partition registry, for the same crates: which partitions there are and what each
/// is (22 §1.2 rule 13; 0006 A62).
pub use scatter_log_postgres::registry;

/// This crate's migrations, in order, after `scatter-log-postgres`'s.
pub const MIGRATIONS: &[Migration] = &[
    Migration {
        name: "0001_ops",
        sql: include_str!("../migrations/0001_ops.sql"),
    },
    Migration {
        name: "0002_view",
        sql: include_str!("../migrations/0002_view.sql"),
    },
    Migration {
        name: "0003_private",
        sql: include_str!("../migrations/0003_private.sql"),
    },
    Migration {
        name: "0004_roles",
        sql: include_str!("../migrations/0004_roles.sql"),
    },
    Migration {
        name: "0005_resolved_compression",
        sql: include_str!("../migrations/0005_resolved_compression.sql"),
    },
    Migration {
        name: "0006_private_session",
        sql: include_str!("../migrations/0006_private_session.sql"),
    },
    Migration {
        name: "0007_private_forwarder",
        sql: include_str!("../migrations/0007_private_forwarder.sql"),
    },
    Migration {
        name: "0008_view_lookup_indexes",
        sql: include_str!("../migrations/0008_view_lookup_indexes.sql"),
    },
    Migration {
        name: "0009_keyed_map_aliases",
        sql: include_str!("../migrations/0009_keyed_map_aliases.sql"),
    },
    Migration {
        name: "0010_revision_state",
        sql: include_str!("../migrations/0010_revision_state.sql"),
    },
    Migration {
        name: "0011_settings_and_preferences",
        sql: include_str!("../migrations/0011_settings_and_preferences.sql"),
    },
    Migration {
        name: "0012_registration",
        sql: include_str!("../migrations/0012_registration.sql"),
    },
    Migration {
        name: "0013_external_identity",
        sql: include_str!("../migrations/0013_external_identity.sql"),
    },
    Migration {
        name: "0014_pages",
        sql: include_str!("../migrations/0014_pages.sql"),
    },
    Migration {
        name: "0015_threads",
        sql: include_str!("../migrations/0015_threads.sql"),
    },
    Migration {
        name: "0016_access_controls",
        sql: include_str!("../migrations/0016_access_controls.sql"),
    },
    Migration {
        name: "0017_set_members",
        sql: include_str!("../migrations/0017_set_members.sql"),
    },
    Migration {
        name: "0018_inbox",
        sql: include_str!("../migrations/0018_inbox.sql"),
    },
    Migration {
        name: "0019_purges",
        sql: include_str!("../migrations/0019_purges.sql"),
    },
    Migration {
        name: "0020_page_title_bytes",
        sql: include_str!("../migrations/0020_page_title_bytes.sql"),
    },
    Migration {
        name: "0021_watch",
        sql: include_str!("../migrations/0021_watch.sql"),
    },
    Migration {
        name: "0022_followers",
        sql: include_str!("../migrations/0022_followers.sql"),
    },
    Migration {
        name: "0023_reports",
        sql: include_str!("../migrations/0023_reports.sql"),
    },
    Migration {
        name: "0024_work_attempts",
        sql: include_str!("../migrations/0024_work_attempts.sql"),
    },
    Migration {
        name: "0025_page_random",
        sql: include_str!("../migrations/0025_page_random.sql"),
    },
    Migration {
        name: "0026_email",
        sql: include_str!("../migrations/0026_email.sql"),
    },
    Migration {
        name: "0027_logins",
        sql: include_str!("../migrations/0027_logins.sql"),
    },
    Migration {
        name: "0028_binding_username",
        sql: include_str!("../migrations/0028_binding_username.sql"),
    },
    Migration {
        name: "0029_name_tombstone",
        sql: include_str!("../migrations/0029_name_tombstone.sql"),
    },
    Migration {
        name: "0030_partition_origin",
        sql: include_str!("../migrations/0030_partition_origin.sql"),
    },
    Migration {
        name: "0031_job_queue",
        sql: include_str!("../migrations/0031_job_queue.sql"),
    },
    Migration {
        name: "0032_job_batch",
        sql: include_str!("../migrations/0032_job_batch.sql"),
    },
    Migration {
        name: "0033_follow_job",
        sql: include_str!("../migrations/0033_follow_job.sql"),
    },
    Migration {
        name: "0034_record_policies",
        sql: include_str!("../migrations/0034_record_policies.sql"),
    },
    Migration {
        name: "0035_service_grants",
        sql: include_str!("../migrations/0035_service_grants.sql"),
    },
    Migration {
        name: "0036_caller_lookup",
        sql: include_str!("../migrations/0036_caller_lookup.sql"),
    },
    Migration {
        name: "0037_forwarder_key_ops",
        sql: include_str!("../migrations/0037_forwarder_key_ops.sql"),
    },
    Migration {
        name: "0038_ops_backup_classes",
        sql: include_str!("../migrations/0038_ops_backup_classes.sql"),
    },
    Migration {
        name: "0039_job_not_before",
        sql: include_str!("../migrations/0039_job_not_before.sql"),
    },
    Migration {
        name: "0040_view_autovacuum",
        sql: include_str!("../migrations/0040_view_autovacuum.sql"),
    },
    Migration {
        name: "0041_provision",
        sql: include_str!("../migrations/0041_provision.sql"),
    },
    Migration {
        name: "0042_tenant_invitation",
        sql: include_str!("../migrations/0042_tenant_invitation.sql"),
    },
    Migration {
        name: "0043_tenant_lifecycle",
        sql: include_str!("../migrations/0043_tenant_lifecycle.sql"),
    },
    Migration {
        name: "0044_follow_gap",
        sql: include_str!("../migrations/0044_follow_gap.sql"),
    },
    Migration {
        name: "0045_entity_fetch",
        sql: include_str!("../migrations/0045_entity_fetch.sql"),
    },
    Migration {
        name: "0046_page_text",
        sql: include_str!("../migrations/0046_page_text.sql"),
    },
    Migration {
        name: "0047_entity_ref",
        sql: include_str!("../migrations/0047_entity_ref.sql"),
    },
    Migration {
        name: "0048_rdf_delta",
        sql: include_str!("../migrations/0048_rdf_delta.sql"),
    },
    Migration {
        name: "0049_job_failures",
        sql: include_str!("../migrations/0049_job_failures.sql"),
    },
    Migration {
        name: "0050_resolver_identifier_keys",
        sql: include_str!("../migrations/0050_resolver_identifier_keys.sql"),
    },
    Migration {
        name: "0051_same_as",
        sql: include_str!("../migrations/0051_same_as.sql"),
    },
    Migration {
        name: "0052_clusters",
        sql: include_str!("../migrations/0052_clusters.sql"),
    },
    Migration {
        name: "0053_reader_purges",
        sql: include_str!("../migrations/0053_reader_purges.sql"),
    },
    Migration {
        name: "0054_projected_statement",
        sql: include_str!("../migrations/0054_projected_statement.sql"),
    },
    Migration {
        name: "0055_projection_rule",
        sql: include_str!("../migrations/0055_projection_rule.sql"),
    },
    Migration {
        name: "0056_projection_work_key",
        sql: include_str!("../migrations/0056_projection_work_key.sql"),
    },
    Migration {
        name: "0057_entity_cluster",
        sql: include_str!("../migrations/0057_entity_cluster.sql"),
    },
    Migration {
        name: "0058_purge_hook",
        sql: include_str!("../migrations/0058_purge_hook.sql"),
    },
    Migration {
        name: "0059_stream_fill",
        sql: include_str!("../migrations/0059_stream_fill.sql"),
    },
    Migration {
        name: "0060_partition_view",
        sql: include_str!("../migrations/0060_partition_view.sql"),
    },
    Migration {
        name: "0061_autoblock",
        sql: include_str!("../migrations/0061_autoblock.sql"),
    },
    Migration {
        name: "0062_ip_block",
        sql: include_str!("../migrations/0062_ip_block.sql"),
    },
    Migration {
        name: "0063_site_stats",
        sql: include_str!("../migrations/0063_site_stats.sql"),
    },
    Migration {
        name: "0064_rdf_retraction",
        sql: include_str!("../migrations/0064_rdf_retraction.sql"),
    },
    Migration {
        name: "0065_composition_failure",
        sql: include_str!("../migrations/0065_composition_failure.sql"),
    },
    Migration {
        name: "0066_l0_epoch",
        sql: include_str!("../migrations/0066_l0_epoch.sql"),
    },
    Migration {
        name: "0067_cache_epoch",
        sql: include_str!("../migrations/0067_cache_epoch.sql"),
    },
    Migration {
        name: "0068_resolved_version_seq",
        sql: include_str!("../migrations/0068_resolved_version_seq.sql"),
    },
    Migration {
        name: "0069_cache_epoch_from_the_clock",
        sql: include_str!("../migrations/0069_cache_epoch_from_the_clock.sql"),
    },
    Migration {
        name: "0070_signing_key",
        sql: include_str!("../migrations/0070_signing_key.sql"),
    },
    Migration {
        name: "0071_binding_name",
        sql: include_str!("../migrations/0071_binding_name.sql"),
    },
    Migration {
        name: "0072_account_links",
        sql: include_str!("../migrations/0072_account_links.sql"),
    },
    Migration {
        name: "0073_files",
        sql: include_str!("../migrations/0073_files.sql"),
    },
    Migration {
        name: "0074_erase_vacuum",
        sql: include_str!("../migrations/0074_erase_vacuum.sql"),
    },
    Migration {
        name: "0075_talk_page_thread",
        sql: include_str!("../migrations/0075_talk_page_thread.sql"),
    },
    Migration {
        name: "0076_entity_reservation",
        sql: include_str!("../migrations/0076_entity_reservation.sql"),
    },
    Migration {
        name: "0077_mirror_hold",
        sql: include_str!("../migrations/0077_mirror_hold.sql"),
    },
    Migration {
        name: "0078_follow_upstream_lag",
        sql: include_str!("../migrations/0078_follow_upstream_lag.sql"),
    },
    Migration {
        name: "0079_frozen_key_records",
        sql: include_str!("../migrations/0079_frozen_key_records.sql"),
    },
    Migration {
        name: "0080_append_only_grants",
        sql: include_str!("../migrations/0080_append_only_grants.sql"),
    },
    Migration {
        name: "0081_term_prefix_names",
        sql: include_str!("../migrations/0081_term_prefix_names.sql"),
    },
    Migration {
        name: "0082_binding_record",
        sql: include_str!("../migrations/0082_binding_record.sql"),
    },
    Migration {
        name: "0083_mirror_hold_released",
        sql: include_str!("../migrations/0083_mirror_hold_released.sql"),
    },
    Migration {
        name: "0084_export_epoch",
        sql: include_str!("../migrations/0084_export_epoch.sql"),
    },
    Migration {
        name: "0085_dump_withdrawn",
        sql: include_str!("../migrations/0085_dump_withdrawn.sql"),
    },
    Migration {
        name: "0086_fill_shared",
        sql: include_str!("../migrations/0086_fill_shared.sql"),
    },
    Migration {
        name: "0087_activity_job_params",
        sql: include_str!("../migrations/0087_activity_job_params.sql"),
    },
    Migration {
        name: "0088_actor_local",
        sql: include_str!("../migrations/0088_actor_local.sql"),
    },
    Migration {
        name: "0089_private_vacuum",
        sql: include_str!("../migrations/0089_private_vacuum.sql"),
    },
    Migration {
        name: "0090_moved_text",
        sql: include_str!("../migrations/0090_moved_text.sql"),
    },
    Migration {
        name: "0091_signing_key_one_owner",
        sql: include_str!("../migrations/0091_signing_key_one_owner.sql"),
    },
    Migration {
        name: "0092_stream_hidden",
        sql: include_str!("../migrations/0092_stream_hidden.sql"),
    },
    Migration {
        name: "0093_erased_queues",
        sql: include_str!("../migrations/0093_erased_queues.sql"),
    },
    Migration {
        name: "0095_activity_acts_alone",
        sql: include_str!("../migrations/0095_activity_acts_alone.sql"),
    },
    Migration {
        name: "0096_hidden_text",
        sql: include_str!("../migrations/0096_hidden_text.sql"),
    },
    Migration {
        name: "0097_rebuild_mark",
        sql: include_str!("../migrations/0097_rebuild_mark.sql"),
    },
    Migration {
        name: "0098_job_authority",
        sql: include_str!("../migrations/0098_job_authority.sql"),
    },
    Migration {
        name: "0099_hidden_posts",
        sql: include_str!("../migrations/0099_hidden_posts.sql"),
    },
    Migration {
        name: "0100_erasure_basis",
        sql: include_str!("../migrations/0100_erasure_basis.sql"),
    },
    Migration {
        name: "0101_newest_at_grant",
        sql: include_str!("../migrations/0101_newest_at_grant.sql"),
    },
    Migration {
        name: "0102_record_table_attached",
        sql: include_str!("../migrations/0102_record_table_attached.sql"),
    },
    Migration {
        name: "0103_sitelink",
        sql: include_str!("../migrations/0103_sitelink.sql"),
    },
    Migration {
        name: "0104_sitelink_tenants",
        sql: include_str!("../migrations/0104_sitelink_tenants.sql"),
    },
    Migration {
        name: "0105_private_partitions",
        sql: include_str!("../migrations/0105_private_partitions.sql"),
    },
    Migration {
        name: "0106_sitelink_host",
        sql: include_str!("../migrations/0106_sitelink_host.sql"),
    },
    Migration {
        name: "0107_gone",
        sql: include_str!("../migrations/0107_gone.sql"),
    },
    Migration {
        name: "0108_streams_restored",
        sql: include_str!("../migrations/0108_streams_restored.sql"),
    },
    Migration {
        name: "0109_record_table_truncate",
        sql: include_str!("../migrations/0109_record_table_truncate.sql"),
    },
    Migration {
        name: "0110_job_adoption",
        sql: include_str!("../migrations/0110_job_adoption.sql"),
    },
    Migration {
        name: "0111_erased_scope",
        sql: include_str!("../migrations/0111_erased_scope.sql"),
    },
    Migration {
        name: "0112_talk_untitled",
        sql: include_str!("../migrations/0112_talk_untitled.sql"),
    },
    Migration {
        name: "0113_source_types",
        sql: include_str!("../migrations/0113_source_types.sql"),
    },
    Migration {
        name: "0114_talk_begun",
        sql: include_str!("../migrations/0114_talk_begun.sql"),
    },
    Migration {
        name: "0115_entity_talk",
        sql: include_str!("../migrations/0115_entity_talk.sql"),
    },
    Migration {
        name: "0116_merged_page",
        sql: include_str!("../migrations/0116_merged_page.sql"),
    },
];

/// The crate name migrations are recorded under.
pub const CRATE: &str = "triplespace-db";

/// A migrator loaded with every schema in 0005 §7's build order: the log, then this
/// crate. Crates that own later tables add theirs. Every run ends by ensuring the roles
/// and grants ([`grants::ensure`]), so that a restored database regains them.
#[must_use]
pub fn migrator() -> Migrator {
    Migrator::new()
        .with("scatter-log-postgres", scatter_log_postgres::MIGRATIONS)
        .with(CRATE, MIGRATIONS)
        .with_grants()
}
