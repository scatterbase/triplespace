//! `view.registry` (0013 §5.5): the current configuration, one row per `{kind}:{code}`
//! of a `config` partition. A later record for the same key replaces the row; a `null`
//! content retires it (0015 §3). Instance-level kinds have the empty tenant.

use std::collections::BTreeMap;

use scatter_log::header::Header;
use scatter_log::record::Record;
use scatter_log::registry::PAYLOAD_CONFIG;
use scatter_projection::{Applied, Backend, BoxFuture, Projection, Step};

use crate::backend::PgCx;
use crate::common::{attestation, attested, content, offset_db, split_key, tenant_of, to_jsonb};
use crate::link_hosts::LinkRules;
use scatter_log_postgres::PgClient;

/// The registry projection.
#[derive(Debug, Default, Clone, Copy)]
pub struct RegistryProjection;

/// The projection's name.
pub const NAME: &str = "registry";

impl<B: Backend<Cx = PgCx>> Projection<B> for RegistryProjection {
    fn name(&self) -> &'static str {
        NAME
    }

    fn step(&self) -> Step {
        Step::Registry
    }

    fn accepts(&self, header: &Header) -> bool {
        header.payload_type == PAYLOAD_CONFIG
    }

    fn apply<'a>(
        &'a self,
        cx: &'a mut PgCx,
        record: &'a Record,
    ) -> BoxFuture<'a, Result<Applied, String>> {
        Box::pin(async move {
            // An erased config record says nothing, so the entry stays as the records
            // before it left it and a later one replaces it: the newest record that
            // survives is the entry (03 §9.10; 0126 A29), as [`erased`] leaves it live.
            if record.body().content().is_erased() {
                return Ok(Applied::default());
            }
            let rows = put(cx, record).await?;
            Ok(Applied::rows(usize::try_from(rows).unwrap_or(0)))
        })
    }

    fn reset<'a>(&'a self, cx: &'a mut PgCx, partition: u64) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let tenant = tenant_of(cx, partition).await?;
            cx.execute("DELETE FROM view.registry WHERE tenant = $1", &[&tenant])
                .await
                .map_err(|e| e.to_string())?;
            crate::common::l0_changed(cx, "registry", &tenant).await?;
            Ok(())
        })
    }
}

/// A config record's kind and code. A singleton kind (`primary`, `farm`) is keyed by its
/// kind name alone and reads as `kind:kind` (0046 §2).
fn kind_code(key: &str) -> (&str, &str) {
    split_key(key).unwrap_or((key, key))
}

/// Whether a config record is an instance act (08 §8.3): an attestation naming an
/// authority record is one, and a tenant's `site` record that is one is not the tenant's
/// own value (0085 §2.1) but a template or a lock, whose authority is in the instance
/// `config`. An operator's act on the tenant cites an `instance/act` record in the
/// instance `log` instead, and sets the tenant's own value (0040 A11).
#[must_use]
pub fn instance_act(record: &Record) -> bool {
    let kind = record
        .header()
        .key
        .as_deref()
        .map_or("", |k| kind_code(k).0);
    let authority = attestation(record).and_then(|a| {
        a.get("authority").map(|x| {
            x.get("partition")
                .and_then(scatter_log::cbor::Value::as_u64)
        })
    });
    match authority {
        None => false,
        Some(p) if kind == "site" => p == Some(scatter_log::header::CONFIG_PARTITION),
        Some(_) => true,
    }
}

/// Makes a config record its key's entry: writes the row from its content, or deletes it
/// where the content is `null`, which retires the entry (0015 §3).
async fn put(cx: &PgCx, record: &Record) -> Result<u64, String> {
    let h = record.header();
    let key = h.key.as_deref().ok_or("a config record has a key")?;
    let (kind, code) = kind_code(key);
    let tenant = tenant_of(cx, h.partition).await?;
    let lists = lists_before(cx, kind, code).await?;
    let rows = match content(record)? {
        None => remove(cx, &tenant, kind, code).await?,
        Some(v) => cx
            .execute(
                "INSERT INTO view.registry (tenant, kind, code, config, \"offset\", actor, instance_act)
                 VALUES ($1, $2, $3, $4, $5, $6, $7)
                 ON CONFLICT (tenant, kind, code) DO UPDATE
                 SET config = EXCLUDED.config, \"offset\" = EXCLUDED.\"offset\",
                     actor = EXCLUDED.actor, instance_act = EXCLUDED.instance_act",
                &[
                    &tenant,
                    &kind,
                    &code,
                    &to_jsonb(&v),
                    &offset_db(record)?,
                    &attested(record).actor,
                    &instance_act(record),
                ],
            )
            .await
            .map_err(|e| e.to_string())?,
    };
    changed(cx, &tenant, kind, code).await?;
    if let Some(before) = lists {
        crate::link_hosts::changed(cx, &before, (h.partition, h.offset)).await?;
    }
    Ok(rows)
}

/// The lists of hosts every wiki's items may link to, and its site aliases, where the entry
/// about to change bears on them (06 §4.3, §4.4; 0026 A18, A21).
async fn lists_before(
    cx: &PgCx,
    kind: &str,
    code: &str,
) -> Result<Option<BTreeMap<String, LinkRules>>, String> {
    if !crate::link_hosts::concerns(kind, code) {
        return Ok(None);
    }
    Ok(Some(crate::link_hosts::every(cx).await?))
}

async fn remove(cx: &PgCx, tenant: &str, kind: &str, code: &str) -> Result<u64, String> {
    cx.execute(
        "DELETE FROM view.registry WHERE tenant = $1 AND kind = $2 AND code = $3",
        &[&tenant, &kind, &code],
    )
    .await
    .map_err(|e| e.to_string())
}

/// What follows a change of an entry.
async fn changed(cx: &PgCx, tenant: &str, kind: &str, code: &str) -> Result<(), String> {
    // A role that decides what is projected: the statements already written follow its
    // new binding (06 §7.5; 0116 §5).
    if kind == crate::roles::KIND {
        crate::inverse::role_changed(cx, tenant, code).await?;
    }
    // A server's L0 drops what it holds of the tenant's registry, and of its clusters,
    // which its reconcile policy decides, when this commits (0014 A38).
    crate::common::l0_changed(cx, "registry", tenant).await
}

/// Brings the entry of a config record whose content or attestation was just erased to
/// what a rebuild leaves: the newest record of its key that still has its content is the
/// entry, with who set it where its attestation still says (0126 A66), and with none left
/// there is no entry (03 §9.10; 0126 A29). The erasure's handler for `view.registry`,
/// called in its unit of work.
///
/// # Errors
///
/// The database's, or a record that does not decode.
pub(crate) async fn erased(cx: &PgCx, record: &Record) -> Result<u64, String> {
    let h = record.header();
    let key = h.key.as_deref().ok_or("a config record has a key")?;
    let records = scatter_log_postgres::log::read_by_key(cx, h.partition, key)
        .await
        .map_err(|e| e.to_string())?;
    let newest = records
        .iter()
        .rev()
        .map(|(_, r)| r)
        .find(|r| !r.body().content().is_erased());
    let tenant = tenant_of(cx, h.partition).await?;
    let rows = if let Some(r) = newest {
        put(cx, r).await?
    } else {
        let (kind, code) = kind_code(key);
        let lists = lists_before(cx, kind, code).await?;
        let rows = remove(cx, &tenant, kind, code).await?;
        changed(cx, &tenant, kind, code).await?;
        if let Some(before) = lists {
            crate::link_hosts::changed(cx, &before, (h.partition, h.offset)).await?;
        }
        rows
    };
    // The reconcile policy decides the tenant's clusters: they follow the entry that
    // stands now, as they follow a record that sets it (04 §4.3; 0126 A29).
    if key == crate::identity::POLICY_KEY {
        crate::identity::policy_changed(cx, &tenant).await?;
    }
    Ok(rows)
}

/// Reads one current entry.
pub async fn entry<C: PgClient>(
    client: &C,
    tenant: &str,
    kind: &str,
    code: &str,
) -> Result<Option<serde_json::Value>, tokio_postgres::Error> {
    let row = client
        .query_opt(
            "SELECT config FROM view.registry WHERE tenant = $1 AND kind = $2 AND code = $3",
            &[&tenant, &kind, &code],
        )
        .await?;
    Ok(row.map(|r| r.get(0)))
}
