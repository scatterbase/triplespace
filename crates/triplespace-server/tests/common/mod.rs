//! Support shared between this crate's integration tests (`mod common;`).
#![allow(dead_code)] // each test binary uses its own part

use serde_json::{Value, json};
use std::sync::atomic::{AtomicI64, Ordering};
use tokio_postgres::Client;

/// Offsets this process has handed to [`write_acl`], one per row it writes.
static NEXT: AtomicI64 = AtomicI64::new(1);

/// Writes a `read` restriction to `group` into `view.acl` directly, for an ACL no record
/// can write yet, and moves the tenant's L0 epoch on as the ACL projection does (0014 A39),
/// so that what a server holds of the tenant's ACLs is not served after it.
pub async fn write_acl(
    db: &Client,
    tenant: &str,
    target: &str,
    group: &str,
    read_kind: &str,
    extra: Option<Value>,
) {
    db.execute(
        "INSERT INTO view.acl (tenant, target, restrictions, read_kind, extra, \"offset\")
         VALUES ($1, $2, $3, $4, $5,
                 (SELECT coalesce(max(\"offset\"), 0) FROM view.acl WHERE tenant = $1) + $6)
         ON CONFLICT (tenant, target) DO UPDATE
         SET restrictions = EXCLUDED.restrictions, read_kind = EXCLUDED.read_kind,
             extra = EXCLUDED.extra, \"offset\" = EXCLUDED.\"offset\"",
        &[
            &tenant,
            &target,
            &json!({"read": {"group": group}}),
            &read_kind,
            &extra,
            &NEXT.fetch_add(1, Ordering::Relaxed),
        ],
    )
    .await
    .unwrap();
    triplespace_projections::common::bump_l0_epoch(db, tenant)
        .await
        .unwrap();
}

/// Removes a row [`write_acl`] wrote, and moves the tenant's L0 epoch on.
pub async fn remove_acl(db: &Client, tenant: &str, target: &str) {
    let n = db
        .execute(
            "DELETE FROM view.acl WHERE tenant = $1 AND target = $2",
            &[&tenant, &target],
        )
        .await
        .unwrap();
    assert_eq!(n, 1, "no ACL row for {target}");
    triplespace_projections::common::bump_l0_epoch(db, tenant)
        .await
        .unwrap();
}
