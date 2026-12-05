//! Support shared between this crate's integration tests (`mod common;`).
#![allow(dead_code)] // each test binary uses its own part

use serde_json::{Value, json};
use std::sync::atomic::{AtomicI64, Ordering};
use tokio_postgres::Client;

/// Offsets this process has handed to [`write_acl`], so that a row written after another
/// was removed never lands on a frontier an earlier state had.
static NEXT: AtomicI64 = AtomicI64::new(1);

/// Writes a `read` restriction to `group` into `view.acl` directly, for an ACL no record
/// can write yet, and moves the tenant's ACL frontier.
///
/// The hidden-set cache (`triplespace_api_action::pages::hidden`) remembers "nothing is
/// hidden for this principal" by the frontier: the newest row's `offset` together with the
/// row count. A row inserted at offset 0, or replaced in place, can leave both as they
/// were, and the read under test is then answered from before the write. So the row takes
/// an offset above every one in the table and every one this process has used, on an
/// insert and on a replacement alike.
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
}

/// Removes a row [`write_acl`] wrote. The row count moves the frontier here, and the next
/// [`write_acl`] takes a fresh offset.
pub async fn remove_acl(db: &Client, tenant: &str, target: &str) {
    let n = db
        .execute(
            "DELETE FROM view.acl WHERE tenant = $1 AND target = $2",
            &[&tenant, &target],
        )
        .await
        .unwrap();
    assert_eq!(n, 1, "no ACL row for {target}");
}
