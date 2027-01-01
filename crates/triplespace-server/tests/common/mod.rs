//! Support shared between this crate's integration tests (`mod common;`).
#![allow(dead_code)] // each test binary uses its own part

use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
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

/// The tenant's rows in every view an erasure of local revisions and uploads reaches, one
/// string per row, by the query that reads them, so a rebuild can be compared with what
/// the erasure wrote (01 §5.3).
pub async fn views(database: &str, tenant: &str) -> Vec<(&'static str, Vec<String>)> {
    const QUERIES: [&str; 24] = [
        "SELECT p.name || (to_jsonb(a) - 'tenant' - 'partition')::text
         FROM view.activity a JOIN log.partition p USING (partition)
         WHERE a.tenant = $1 ORDER BY 1",
        "SELECT concat_ws('|', entity_id, revid, \"offset\", coalesce(md5(state), '-'), text_offset)
         FROM view.entity_revision WHERE tenant = $1 ORDER BY 1",
        "SELECT concat_ws('|', entity_id, \"offset\", md5(state))
         FROM view.graph_state WHERE tenant = $1 ORDER BY 1",
        "SELECT concat_ws('|', entity_id, graph, \"offset\", upstream_version, encode(content_hash, 'hex'), size)
         FROM view.entity_source WHERE tenant = $1 ORDER BY 1",
        "SELECT concat_ws('|', id, page_id, local_offset, local_revid, md5(coalesce(resolved, ''::bytea)))
         FROM view.entity WHERE tenant = $1 ORDER BY 1",
        "SELECT concat_ws('|', entity_id, kind, lang, ordinal, text)
         FROM view.term WHERE tenant = $1 ORDER BY 1",
        "SELECT concat_ws('|', page_id, ns, title, content_model, latest_offset, latest_revid, is_redirect,
                len, deleted, reserved)
         FROM view.page WHERE tenant = $1 ORDER BY 1",
        "SELECT concat_ws('|', page_id, target_page_id) FROM view.redirect WHERE tenant = $1 ORDER BY 1",
        "SELECT concat_ws('|', page_id, md5(row(t.*)::text)) FROM view.page_text t WHERE tenant = $1 ORDER BY 1",
        "SELECT concat_ws('|', from_page, target_kind, target_id, from_render)
         FROM view.page_link WHERE tenant = $1 ORDER BY 1",
        "SELECT concat_ws('|', page_id, category, from_render)
         FROM view.page_category WHERE tenant = $1 ORDER BY 1",
        "SELECT concat_ws('|', entity_id) FROM view.identifier WHERE tenant = $1 ORDER BY 1",
        "SELECT concat_ws('|', url_key, entity_id, host, site_id, title, badges::text, graph)
         FROM view.sitelink WHERE tenant = $1 ORDER BY 1",
        "SELECT concat_ws('|', page_id, target_kind, target_id, talk_page_id, subject, status, post_count)
         FROM view.thread WHERE tenant = $1 ORDER BY 1",
        "SELECT concat_ws('|', revid, thread_id, coalesce(parent_revid::text, '-'),
                coalesce(actor, '-'), latest_offset)
         FROM view.post WHERE tenant = $1 ORDER BY 1",
        "SELECT concat_ws('|', thread_id, talk_page_id, home, attached_revid)
         FROM view.thread_attachment WHERE tenant = $1 ORDER BY 1",
        "SELECT concat_ws('|', page_id, target_kind, target_id)
         FROM view.talk_page WHERE tenant = $1 ORDER BY 1",
        "SELECT concat_ws('|', talk_page_id, thread_id, latest_offset, latest_revid)
         FROM view.talk_page_thread WHERE tenant = $1 ORDER BY 1",
        "SELECT concat_ws('|', job_id, status, coalesce(counts::text, '-'), finished, finish_offset)
         FROM view.job WHERE tenant = $1 ORDER BY 1",
        "SELECT concat_ws('|', job_id, line, match_key, reason)
         FROM view.job_reject WHERE tenant = $1 ORDER BY 1",
        "SELECT row(t.*)::text FROM view.file t WHERE tenant = $1 ORDER BY 1",
        "SELECT row(t.*)::text FROM view.file_version t WHERE tenant = $1 ORDER BY 1",
        "SELECT row(t.*)::text FROM view.blob t WHERE scope = $1 ORDER BY 1",
        "SELECT row(t.*)::text FROM view.gone t WHERE tenant = $1 ORDER BY 1",
    ];
    let db = connected(database).await;
    let mut out = Vec::new();
    for q in QUERIES {
        let rows = db
            .query(q, &[&tenant])
            .await
            .unwrap_or_else(|e| panic!("{q}: {e}"));
        out.push((q, rows.iter().map(|r| r.get::<_, String>(0)).collect()));
    }
    out
}

/// Rebuilds the database from its log, as `triplespace rebuild` does.
pub async fn rebuild(database: &str) {
    let farm = triplespace_cli::common::farm_at(database).await.unwrap();
    triplespace_cli::status::rebuild_database(database, &farm)
        .await
        .expect("the rebuild");
}

/// Fails unless a rebuild derived the views as they were before it.
pub fn alike(before: &[(&str, Vec<String>)], after: &[(&str, Vec<String>)]) {
    for ((q, b), (_, a)) in before.iter().zip(after) {
        assert_eq!(a, b, "a rebuild derives what the erasure wrote: {q}");
    }
}

/// Rebuilds the database from its log and asserts that every view an erasure reaches
/// comes out as the erasure left it (01 §5.3: a rebuild needs nothing more).
pub async fn rebuilds_alike(database: &str, tenant: &str) {
    let before = views(database, tenant).await;
    rebuild(database).await;
    alike(&before, &views(database, tenant).await);
}

/// A connection of its own to the database at `database`, as the role the test's URL
/// names.
async fn connected(database: &str) -> Client {
    let (db, conn) = database
        .parse::<tokio_postgres::Config>()
        .expect("the database's URL")
        .connect(tokio_postgres::NoTls)
        .await
        .expect("connect");
    tokio::spawn(async move {
        let _ = conn.await;
    });
    db
}

/// Every column of every table of `view`, `private`, `log` and `ops` that holds one of
/// `markers`, in any case, with the markers it holds. `ops` is searched so that a queue
/// that copies a part of a record is found (0126 Q2). A byte column is read as its bytes'
/// text and as their hexadecimal digits, and every other column as its text form, so a
/// text array, a JSON document and a search vector are searched as a text column is, and
/// a hash is found whether it is kept as digits or as bytes. The columns are read from
/// `information_schema`, so a table added later is searched with no one listing it; a
/// partition is read through its parent, so that a column has one name in every run
/// (0126 §3; 03 §9.11 step 3). It reads over a connection of its own to the database at
/// `database`, as the role the test's URL names, which reads all four schemas.
pub async fn held_at(database: &str, markers: &[&str]) -> BTreeMap<String, BTreeSet<String>> {
    held_in(&connected(database).await, markers).await
}

/// Fails unless each of `markers` is in some column: what the search cannot see, it
/// cannot show to be erased. For before an erasure.
pub async fn held_first(database: &str, markers: &[&str]) {
    let found = held_at(database, markers).await;
    for m in markers {
        assert!(
            found.values().any(|ms| ms.contains(*m)),
            "`{m}` is in no column before the erasure, so the search would not see it left \
             behind: {found:#?}"
        );
    }
}

/// Fails unless the columns that hold any of `markers` are exactly `kept`: none, after an
/// erasure that leaves nothing, or the columns of what the erasure is meant to leave. It
/// is checked both ways, so a column listed as kept that no longer holds a marker fails
/// too, and the list a test passes only shrinks (0126 §3; 03 §9.11).
pub async fn held_only(database: &str, markers: &[&str], kept: &[&str], when: &str) {
    let found = held_at(database, markers).await;
    let columns: Vec<&str> = found.keys().map(String::as_str).collect();
    let mut kept: Vec<&str> = kept.to_vec();
    kept.sort_unstable();
    assert_eq!(columns, kept, "{when}: {found:#?}");
}

async fn held_in(db: &Client, markers: &[&str]) -> BTreeMap<String, BTreeSet<String>> {
    let columns = db
        .query(
            "SELECT c.table_schema::text, c.table_name::text, c.column_name::text, c.data_type::text
             FROM information_schema.columns c
             JOIN information_schema.tables t USING (table_schema, table_name)
             JOIN pg_catalog.pg_namespace n ON n.nspname = c.table_schema
             JOIN pg_catalog.pg_class r ON r.relnamespace = n.oid AND r.relname = c.table_name
             WHERE c.table_schema IN ('view', 'private', 'log', 'ops') AND t.table_type = 'BASE TABLE'
               AND NOT r.relispartition
             ORDER BY 1, 2, 3",
            &[],
        )
        .await
        .expect("the columns");
    assert!(
        columns.len() > 100,
        "the schemas are read: {}",
        columns.len()
    );
    let markers: Vec<String> = markers.iter().map(ToString::to_string).collect();
    let mut out: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for c in &columns {
        let (schema, table, column, kind): (String, String, String, String) =
            (c.get(0), c.get(1), c.get(2), c.get(3));
        // A byte column is read both ways: as text, for a text in a record's bytes, and
        // as hexadecimal digits, for a hash kept as its bytes.
        let holds = if kind == "bytea" {
            format!(
                "(encode(t.\"{column}\", 'escape') ILIKE '%' || m || '%'
                  OR encode(t.\"{column}\", 'hex') ILIKE '%' || m || '%')"
            )
        } else {
            format!("t.\"{column}\"::text ILIKE '%' || m || '%'")
        };
        let q = format!(
            "SELECT m FROM unnest($1::text[]) m WHERE EXISTS (
                 SELECT 1 FROM \"{schema}\".\"{table}\" t WHERE {holds})"
        );
        let rows = db
            .query(&q, &[&markers])
            .await
            .unwrap_or_else(|e| panic!("{schema}.{table}.{column}: {e}"));
        for r in rows {
            out.entry(format!("{schema}.{table}.{column}"))
                .or_default()
                .insert(r.get(0));
        }
    }
    out
}
