//! Who may attest a record where (01 §1.4; 08 §8.1; 0046 A15, A16; 0040 A10, A12, A13): the append policy
//! every Triplespace write path passes to `scatter-log-postgres`'s append family, which
//! refuses a record whose attestor these rules do not allow before writing it.
//!
//! [`decide`] is the rule, pure; [`Rules`] is the [`AppendPolicy`] that loads what the rule
//! needs (the farm code, the primary tenant's issuer, each tenant's issuer) from
//! `view.registry` once, and again before it refuses anything, so a tenant created or a
//! primary role transferred since is seen.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use scatter_log::cbor::Value;
use scatter_log_postgres::check::{AppendPolicy, Appending, PolicyFuture};

use crate::common::{PAYLOAD_KEYED_SURROGATE, PAYLOAD_LOGEVENT};

/// What [`decide`] needs to know about the instance.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Facts {
    /// The farm code: the operator is `instance:{code}` and farm accounts `{code}:{id}`.
    pub farm: Option<String>,
    /// The primary tenant's issuer code.
    pub primary: Option<String>,
    /// Each tenant's issuer code, by slug.
    pub issuers: HashMap<String, String>,
}

impl Facts {
    /// Reads them: the farm and the primary tenant from `view.registry`, each tenant's
    /// issuer from its founding record.
    ///
    /// # Errors
    ///
    /// When the database fails.
    pub async fn load(client: &tokio_postgres::Client) -> Result<Self, String> {
        let db = |e: tokio_postgres::Error| e.to_string();
        let farm = crate::tenants::farm(client)
            .await
            .map_err(db)?
            .map(|f| f.code);
        // Each tenant's issuer is derived from its founding record's leaf (0079 §1), which
        // exists before anything else of the tenant is written, and before its `tenant:`
        // record is projected; the registry's copy covers a tenant whose `config` this
        // database does not hold from offset 0.
        let mut issuers: HashMap<String, String> = crate::tenants::issuers(client)
            .await
            .map_err(db)?
            .into_iter()
            .collect();
        for (tenant, leaf) in scatter_log_postgres::log::first_leaves(client, "config")
            .await
            .map_err(|e| e.to_string())?
        {
            issuers.insert(tenant, scatter_actors::issuer::derived_code(&leaf));
        }
        let primary = crate::tenants::primary(client)
            .await
            .map_err(db)?
            .and_then(|slug| issuers.get(&slug).cloned());
        Ok(Self {
            farm,
            primary,
            issuers,
        })
    }

    fn is_tenant_issuer(&self, issuer: &str) -> bool {
        self.issuers.values().any(|i| i == issuer)
    }
}

/// The attestation fields the rule reads.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Attestor {
    /// The actor key.
    pub actor: Option<String>,
    /// Whether it names an authority record (08 §8.3).
    pub authority: bool,
    /// Whether it carries a signature.
    pub signature: bool,
    /// Whether it names a job.
    pub job: bool,
}

impl Attestor {
    /// Reads a body's attestation part; an absent or erased part reads as no fields.
    #[must_use]
    pub fn of(body: &scatter_log::body::Body) -> Self {
        let Ok(Some(a)) = body.attestation().value() else {
            return Self::default();
        };
        Self {
            actor: a.get("actor").and_then(Value::as_text).map(str::to_owned),
            authority: a.get("authority").is_some(),
            signature: a.get("signature").is_some(),
            job: a.get("job").is_some(),
        }
    }
}

/// The partitions an upstream source's records go to (01 §1.4), by name.
fn upstream(name: &str, farm: Option<&str>) -> bool {
    let own = |prefix: &str| farm.is_some_and(|f| name == format!("{prefix}/{f}"));
    name.starts_with("mirror/")
        || name.starts_with("files/")
        || (name.starts_with("actors/") && !own("actors"))
        || (name.starts_with("log/") && !own("log"))
}

/// Whether a logevent's content is a `tenant/request`: an owner of the tenant offered the
/// primary role files its acceptance as one (08 §7.5).
fn tenant_request(body: &scatter_log::body::Body) -> bool {
    body.content().value().ok().flatten().is_some_and(|c| {
        c.get("type").and_then(Value::as_text) == Some("tenant")
            && c.get("action").and_then(Value::as_text) == Some("request")
    })
}

/// What [`decide`] says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// The record may be written.
    Allow,
    /// It may not, for this reason.
    Refuse(String),
}

/// Whether `who` may attest `appending` (01 §1.4; 08 §8.1; 0046 A15; 0040 A10).
#[must_use]
pub fn decide(facts: &Facts, appending: &Appending<'_>, who: &Attestor) -> Verdict {
    let farm = facts.farm.as_deref();
    let operator = farm.map(|f| format!("instance:{f}"));
    // The founding attestation: no actor, a signature, at offset 0 of a `config` (08 §8.3).
    let founding = appending.offset == 0 && appending.name == "config" && who.signature;
    let Some(actor) = who.actor.as_deref() else {
        // No actor: a founding record, or a revision whose source hid its author, which
        // must name the job that wrote it (0040 A10): in a tenant's partitions, or in an
        // instance partition an upstream source's records go to (01 §1.4; 0046 A17).
        let imported = appending.tenant.is_some() || upstream(appending.name, farm);
        return if founding || (who.job && imported) {
            Verdict::Allow
        } else if who.job {
            Verdict::Refuse(format!(
                "an attestation that names no actor is an upstream author's, which the instance partition `{}` does not hold (01 §1.4)",
                appending.name
            ))
        } else {
            Verdict::Refuse(
                "an attestation that names no actor must name the job that wrote it".into(),
            )
        };
    };
    let issuer = actor.split_once(':').map_or(actor, |(i, _)| i);
    // The instance's operator, before the farm record exists: `instance create`'s first
    // records, which carry the instance attestation.
    let is_operator = match &operator {
        Some(o) => actor == o,
        None => issuer == "instance",
    };
    if let Some(slug) = appending.tenant {
        // 08 §8.1: a tenant's own actors (its issuer's accounts, `local:` and its `actor:`
        // surrogates), another wiki's author under the job that imported or adopted the
        // record, or the instance with an authority record.
        let own = facts.issuers.get(slug).map(String::as_str);
        if issuer == "local"
            || issuer == scatter_actors::issuer::ACTOR
            || own == Some(issuer)
            || (who.job && !is_operator && own.is_some())
            || (is_operator && who.authority && who.signature)
        {
            Verdict::Allow
        } else if own.is_none() {
            Verdict::Refuse(format!("`{slug}` is not a tenant this instance knows"))
        } else if is_operator {
            Verdict::Refuse(format!(
                "the operator attests in `{slug}`'s partitions only with an authority record and the instance key's signature (08 §8.1)"
            ))
        } else {
            Verdict::Refuse(format!(
                "`{actor}` is not one of `{slug}`'s actors, and only they or the instance attest in its partitions (08 §8.1)"
            ))
        }
    } else {
        // 01 §1.4: instance partitions.
        let allowed = is_operator
            || farm.is_some_and(|f| issuer == f)
            || (who.job && upstream(appending.name, farm))
            || facts.primary.as_deref() == Some(issuer)
            || (facts.is_tenant_issuer(issuer)
                && (appending.name == "logins"
                    || (appending.name == "log"
                        && (appending.payload_type == PAYLOAD_KEYED_SURROGATE
                            || (appending.payload_type == PAYLOAD_LOGEVENT
                                && tenant_request(appending.body))))));
        if allowed {
            Verdict::Allow
        } else {
            Verdict::Refuse(format!(
                "`{actor}` may not attest in the instance partition `{}` (01 §1.4)",
                appending.name
            ))
        }
    }
}

/// The append policy over [`decide`], with the facts it needs kept between appends.
#[derive(Debug, Default)]
pub struct Rules {
    facts: Mutex<Option<Facts>>,
}

impl Rules {
    /// A policy with nothing loaded yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// One shared by every writer in a process.
    #[must_use]
    pub fn shared() -> Arc<dyn AppendPolicy> {
        static RULES: std::sync::OnceLock<Arc<Rules>> = std::sync::OnceLock::new();
        RULES.get_or_init(|| Arc::new(Rules::new())).clone()
    }

    fn cached(&self) -> Option<Facts> {
        self.facts.lock().expect("attestor facts").clone()
    }
}

impl AppendPolicy for Rules {
    fn check<'a>(
        &'a self,
        client: &'a tokio_postgres::Client,
        appending: Appending<'a>,
    ) -> PolicyFuture<'a> {
        Box::pin(async move {
            let who = Attestor::of(appending.body);
            if let Some(facts) = self.cached()
                && decide(&facts, &appending, &who) == Verdict::Allow
            {
                return Ok(());
            }
            // Nothing loaded, or a refusal on what was: read the facts again first.
            let facts = Facts::load(client).await?;
            let verdict = decide(&facts, &appending, &who);
            *self.facts.lock().expect("attestor facts") = Some(facts);
            match verdict {
                Verdict::Allow => Ok(()),
                Verdict::Refuse(why) => Err(why),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use scatter_log::body::Body;

    fn facts() -> Facts {
        Facts {
            farm: Some("farm".into()),
            primary: Some("prim".into()),
            issuers: [("alpha", "prim"), ("beta", "beta1")]
                .into_iter()
                .map(|(s, i)| (s.to_string(), i.to_string()))
                .collect(),
        }
    }

    fn at<'a>(tenant: Option<&'a str>, name: &'a str, body: &'a Body) -> Appending<'a> {
        Appending {
            partition: 1,
            tenant,
            name,
            offset: 5,
            payload_type: "scatter:v0/page",
            key: None,
            body,
        }
    }

    fn who(actor: Option<&str>) -> Attestor {
        Attestor {
            actor: actor.map(str::to_owned),
            ..Attestor::default()
        }
    }

    // 08 §8.1 (0040 A10, A12, A13): a tenant's own actors, another wiki's author beside its
    // job, or the instance with an authority record.
    #[test]
    fn a_tenants_partitions() {
        let body = Body::core(&Value::Null, &Value::Null, &Value::Null).unwrap();
        let f = facts();
        let beta = at(Some("beta"), "local", &body);
        assert_eq!(decide(&f, &beta, &who(Some("beta1:3"))), Verdict::Allow);
        assert_eq!(decide(&f, &beta, &who(Some("local:3"))), Verdict::Allow);
        assert!(matches!(
            decide(&f, &beta, &who(Some("prim:3"))),
            Verdict::Refuse(_)
        ));
        assert!(matches!(
            decide(&f, &beta, &who(Some("instance:farm"))),
            Verdict::Refuse(_)
        ));
        let act = Attestor {
            actor: Some("instance:farm".into()),
            authority: true,
            signature: true,
            job: false,
        };
        assert_eq!(decide(&f, &beta, &act), Verdict::Allow);
        // A surrogate is the tenant's own; another wiki's author needs the job beside it.
        assert_eq!(decide(&f, &beta, &who(Some("actor:3"))), Verdict::Allow);
        let imported = Attestor {
            actor: Some("enwiki:5".into()),
            job: true,
            ..Attestor::default()
        };
        assert_eq!(decide(&f, &beta, &imported), Verdict::Allow);
        assert!(matches!(
            decide(&f, &beta, &who(Some("enwiki:5"))),
            Verdict::Refuse(_)
        ));
        // A hidden author needs a job.
        assert!(matches!(decide(&f, &beta, &who(None)), Verdict::Refuse(_)));
        let hidden = Attestor {
            job: true,
            ..Attestor::default()
        };
        assert_eq!(decide(&f, &beta, &hidden), Verdict::Allow);
    }

    // 01 §1.4 (0046 A15, A16): instance partitions.
    #[test]
    fn instance_partitions() {
        let body = Body::core(&Value::Null, &Value::Null, &Value::Null).unwrap();
        let f = facts();
        let config = at(None, "config", &body);
        assert_eq!(
            decide(&f, &config, &who(Some("instance:farm"))),
            Verdict::Allow
        );
        assert_eq!(decide(&f, &config, &who(Some("prim:1"))), Verdict::Allow);
        assert_eq!(decide(&f, &config, &who(Some("farm:9"))), Verdict::Allow);
        assert!(matches!(
            decide(&f, &config, &who(Some("beta1:1"))),
            Verdict::Refuse(_)
        ));
        // Another tenant's actor: its own login, but not the instance `config`.
        let logins = at(None, "logins", &body);
        assert_eq!(decide(&f, &logins, &who(Some("beta1:1"))), Verdict::Allow);
        assert!(matches!(
            decide(&f, &logins, &who(Some("other:1"))),
            Verdict::Refuse(_)
        ));
        // A keyed-surrogate mapping in the instance `log`.
        let mut surrogate = at(None, "log", &body);
        surrogate.payload_type = PAYLOAD_KEYED_SURROGATE;
        assert_eq!(
            decide(&f, &surrogate, &who(Some("beta1:1"))),
            Verdict::Allow
        );
        // An upstream actor in a mirror, with the job beside it.
        let mirror = at(None, "mirror/wikidata", &body);
        let upstream = Attestor {
            actor: Some("wikidatawiki:7".into()),
            job: true,
            ..Attestor::default()
        };
        assert_eq!(decide(&f, &mirror, &upstream), Verdict::Allow);
        assert!(matches!(
            decide(&f, &mirror, &who(Some("wikidatawiki:7"))),
            Verdict::Refuse(_)
        ));
        // A hidden upstream author, with the job: in a mirror, never in the instance's own
        // partitions (0046 A17).
        let hidden = Attestor {
            job: true,
            ..Attestor::default()
        };
        assert_eq!(decide(&f, &mirror, &hidden), Verdict::Allow);
        assert!(matches!(decide(&f, &config, &hidden), Verdict::Refuse(_)));
        assert!(matches!(decide(&f, &logins, &hidden), Verdict::Refuse(_)));
        // The founding record.
        let mut founding = at(None, "config", &body);
        founding.offset = 0;
        let signed = Attestor {
            signature: true,
            ..Attestor::default()
        };
        assert_eq!(
            decide(&Facts::default(), &founding, &signed),
            Verdict::Allow
        );
    }
}
