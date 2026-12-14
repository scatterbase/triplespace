//! `view.registry` (0013 §5.5): the current configuration, one row per `{kind}:{code}`
//! of a `config` partition. A later record for the same key replaces the row; a `null`
//! content retires it (0015 §3). Instance-level kinds have the empty tenant.

use scatter_log::header::Header;
use scatter_log::record::Record;
use scatter_log::registry::PAYLOAD_CONFIG;
use scatter_projection::{Applied, Backend, BoxFuture, Projection, Step};

use crate::backend::PgCx;
use crate::common::{attestation, attested, content, offset_db, split_key, tenant_of, to_jsonb};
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
            let h = record.header();
            let key = h.key.as_deref().ok_or("a config record has a key")?;
            // A singleton kind (`primary`, `farm`) is keyed by its kind name alone and
            // reads as `kind:kind` (0046 §2).
            let (kind, code) = split_key(key).unwrap_or((key, key));
            let tenant = tenant_of(cx, h.partition).await?;
            // Who wrote it, and whether it is an instance act (08 §8.3): an attestation
            // naming an authority record is one, and a tenant's `site` record that is
            // one is not the tenant's own value (0085 §2.1): a template or a lock, whose
            // authority is in the instance `config`. An operator's act on the tenant
            // cites an `instance/act` record in the instance `log` instead, and sets the
            // tenant's own value (0040 A11).
            let actor = attested(record).actor;
            let authority = attestation(record).and_then(|a| {
                a.get("authority").map(|x| {
                    x.get("partition")
                        .and_then(scatter_log::cbor::Value::as_u64)
                })
            });
            let instance_act = match authority {
                None => false,
                Some(p) if kind == "site" => p == Some(scatter_log::header::CONFIG_PARTITION),
                Some(_) => true,
            };
            let rows = match content(record)? {
                None => cx
                    .execute(
                        "DELETE FROM view.registry WHERE tenant = $1 AND kind = $2 AND code = $3",
                        &[&tenant, &kind, &code],
                    )
                    .await
                    .map_err(|e| e.to_string())?,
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
                            &actor,
                            &instance_act,
                        ],
                    )
                    .await
                    .map_err(|e| e.to_string())?,
            };
            // A role that decides what is projected: the statements already written
            // follow its new binding (06 §7.5; 0116 §5).
            if kind == crate::roles::KIND {
                crate::inverse::role_changed(cx, &tenant, code).await?;
            }
            // A server's L0 drops what it holds of the tenant's registry, and of its
            // clusters, which its reconcile policy decides, when this commits (0014 A38).
            crate::common::l0_changed(cx, "registry", &tenant).await?;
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
