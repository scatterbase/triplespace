//! What a log has lost as a whole (01 §8.3; 0006 A82, A83), for the commands that stop for
//! it: beside the records each partition lacks, the partitions that only the instance's
//! `config` shows to be gone, and what a loss leaves of the instance.

use std::collections::BTreeSet;

use anyhow::{Result, bail};
use scatter_log::Lost;
use scatter_log::store::{LogStore, NAMED_RUNS};
use scatter_projection::PassedOver;
use triplespace_projections::Farm;

use crate::common::{farm_from, instance_config, registered};
use crate::tenant::PARTITIONS;

/// The `config` partitions that are gone, of `tenants` and of whoever has another partition
/// among `held`, each given with its tenant and its name. A tenant's `config` registers its
/// other partitions, and only its `tenant:` record, or what is left of them, says that
/// there was one.
pub(crate) fn configs_gone<'a>(
    tenants: impl IntoIterator<Item = &'a str>,
    held: &[(Option<&'a str>, &'a str)],
) -> Vec<Lost> {
    let mut owners: BTreeSet<&str> = tenants.into_iter().collect();
    owners.extend(held.iter().filter_map(|(tenant, _)| *tenant));
    owners
        .into_iter()
        .filter(|tenant| !held.contains(&(Some(tenant), "config")))
        .map(|tenant| Lost {
            partition: None,
            tenant: Some(tenant.into()),
            name: "config".into(),
            runs: Vec::new(),
        })
        .collect()
}

/// What a whole instance's log lacks, and what is left of the instance without it.
#[derive(Debug)]
pub(crate) struct Loss {
    /// What is lost.
    pub(crate) lost: Vec<Lost>,
    /// The tenants that have partitions and whose `tenant:` record is gone: there is none of
    /// the slug, or the newest is of a tenant that had it before and is erased.
    unregistered: Vec<String>,
    /// The farm, or why the log does not say it.
    farm: Result<Farm>,
}

impl Loss {
    /// Adds to `lost`, what was found in the partitions of `log`, which are `held`, what the
    /// instance's `config` shows to be gone.
    ///
    /// # Errors
    ///
    /// The store's, or an instance `config` that does not read.
    pub(crate) async fn of<S: LogStore>(
        log: &S,
        lost: Vec<Lost>,
        held: &[(Option<&str>, &str)],
    ) -> Result<Self> {
        let config = instance_config(log).await?;
        let tenants = registered(&config);
        let mut out = Self {
            farm: farm_from(&config),
            lost: configs_gone(
                tenants
                    .iter()
                    .filter(|t| t.status != "erased")
                    .map(|t| t.slug.as_str()),
                held,
            ),
            unregistered: Vec::new(),
        };
        out.lost.extend(lost);
        let owners: BTreeSet<&str> = held.iter().filter_map(|(tenant, _)| *tenant).collect();
        out.unregistered = owners
            .into_iter()
            .filter(|slug| {
                tenants
                    .iter()
                    .all(|t| t.slug != *slug || t.status == "erased")
            })
            .map(str::to_string)
            .collect();
        Ok(out)
    }

    /// The farm, for what goes on with the log as it is: refused where the log has lost
    /// anything, unless that is `accepted`; and accepted or not where the `farm` record is
    /// lost, without which there is no instance to replay it for. The refusal is `losses`,
    /// what is lost, and `advice`, which says how to go on.
    ///
    /// # Errors
    ///
    /// The refusal; or a log that is whole and holds no instance.
    pub(crate) fn accept(self, accepted: bool, losses: &str, advice: &str) -> Result<Accepted> {
        if self.lost.is_empty() {
            return Ok(Accepted {
                farm: self.farm?,
                lost: Vec::new(),
                unregistered: self.unregistered,
            });
        }
        let list = Lost::list(&self.lost);
        let farm = match self.farm {
            Ok(farm) if accepted => farm,
            Ok(_) => bail!(
                "{losses}: {list}.{} {advice}",
                meaning(&self.lost, &self.unregistered)
            ),
            Err(e) => bail!(
                "{losses}: {list}. Among them is the `farm` record, without which there is no \
                 instance ({e:#}): --accept-lost does not help, and only an earlier backup that \
                 holds the record does"
            ),
        };
        Ok(Accepted {
            farm,
            lost: self.lost,
            unregistered: self.unregistered,
        })
    }
}

/// A log that is replayed as it is.
#[derive(Debug)]
pub(crate) struct Accepted {
    /// The farm.
    pub(crate) farm: Farm,
    /// What it lacks.
    pub(crate) lost: Vec<Lost>,
    /// The tenants whose `tenant:` record is gone.
    pub(crate) unregistered: Vec<String>,
}

/// What losses mean that do more than leave a gap (03 §6.1), a sentence each after another:
/// nothing registers `tenants` any more, and whole partitions among `lost` are gone.
pub(crate) fn meaning(lost: &[Lost], tenants: &[String]) -> String {
    unserved(tenants) + &closed(lost)
}

/// What it means that a partition is gone whole which every wiki is made with, or a mirror:
/// nothing registers it again, and a write that needs it is refused. Empty for none.
fn closed(lost: &[Lost]) -> String {
    let named: Vec<String> = lost
        .iter()
        .filter(|l| l.runs.is_empty())
        .filter_map(|l| match &l.tenant {
            Some(tenant) if l.name == "config" || PARTITIONS.contains(&l.name.as_str()) => {
                Some(format!("`{}` of `{tenant}`", l.name))
            }
            None if l.name.starts_with("mirror/") => Some(format!("`{}`", l.name)),
            _ => None,
        })
        .collect();
    if named.is_empty() {
        return String::new();
    }
    format!(
        " Nothing makes {} again, so nothing can be saved there any more.",
        named.join(", ")
    )
}

/// What it means that nothing registers `tenants` any more; empty for none.
fn unserved(tenants: &[String]) -> String {
    let named: Vec<String> = tenants.iter().map(|t| format!("`{t}`")).collect();
    match named.as_slice() {
        [] => String::new(),
        [one] => format!(
            " The record that registers {one} is gone, and no server serves that wiki without it."
        ),
        _ => format!(
            " The records that register {} are gone, and no server serves those wikis without them.",
            named.join(", ")
        ),
    }
}

/// The records a replay of a log with losses passed over, by partition, a line each and the
/// first few of them.
pub(crate) fn passed_over(passed: &[(u64, PassedOver)]) -> Vec<String> {
    let mut out: Vec<String> = passed
        .iter()
        .take(NAMED_RUNS)
        .map(|(partition, p)| {
            let records = match p.records {
                1 => format!("the record at offset {}", p.first),
                n => format!("{n} records, the first at offset {}", p.first),
            };
            format!(
                "`{}` lacks {records} of {partition:#018x}: {}",
                p.projection, p.message
            )
        })
        .collect();
    if passed.len() > NAMED_RUNS {
        let records: u64 = passed[NAMED_RUNS..].iter().map(|(_, p)| p.records).sum();
        out.push(format!(
            "and {records} more, of other projections or partitions"
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn farm() -> Farm {
        Farm {
            slug: "f".into(),
            code: "f".into(),
            base: "https://f.example/".into(),
        }
    }

    /// 01 §8.3 (0006 A83): a tenant's `config` is missed by its registration, and by the
    /// partitions it left behind.
    #[test]
    fn a_config_that_is_gone_is_named() {
        let held = [
            (None, "config"),
            (Some("a"), "config"),
            (Some("a"), "local"),
            (Some("c"), "local"),
        ];
        let gone: Vec<String> = configs_gone(["a", "b"], &held)
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(
            gone,
            [
                "`config` of `b` is gone, the whole partition",
                "`config` of `c` is gone, the whole partition"
            ]
        );
        assert_eq!(configs_gone(["a"], &held[..3]), []);
    }

    /// 03 §6.1; 01 §8.2 (0006 A83; 0103 A24): what a loss is refused with, and that a lost
    /// `farm` record is refused whatever was accepted.
    #[test]
    fn a_loss_is_accepted_only_where_an_instance_is_left() {
        let lost = || {
            vec![Lost {
                partition: Some(7),
                tenant: Some("a".into()),
                name: "local".into(),
                runs: std::iter::once(3..5).collect(),
            }]
        };
        let without = |lost, farm| Loss {
            lost,
            unregistered: vec!["b".into()],
            farm,
        };
        let refused = |loss: Loss, accepted| {
            let accepted = loss.accept(accepted, "nothing was done: lost", "Look again");
            accepted.unwrap_err().to_string()
        };
        let whole = without(Vec::new(), Ok(farm()));
        assert!(whole.accept(false, "", "").unwrap().lost.is_empty());
        let e = refused(without(lost(), Ok(farm())), false);
        assert!(
            e.starts_with("nothing was done: lost: `local` of `a`"),
            "{e}"
        );
        assert!(e.contains(". The record that registers `b` is gone"), "{e}");
        assert!(e.ends_with(" without it. Look again"), "{e}");
        let went = without(lost(), Ok(farm())).accept(true, "", "").unwrap();
        assert_eq!((went.lost, went.unregistered), (lost(), vec!["b".into()]));
        let none = || Err(anyhow::anyhow!("no `farm` record"));
        for accepted in [false, true] {
            let e = refused(without(lost(), none()), accepted);
            assert!(e.contains("--accept-lost does not help"), "{e}");
        }
        assert_eq!(
            refused(without(Vec::new(), none()), true),
            "no `farm` record"
        );
    }

    /// 03 §6.1 (0006 A83): a partition that is gone whole is one nothing is saved to again,
    /// which one that lacks records is not.
    #[test]
    fn a_partition_that_is_gone_is_said_to_be_closed() {
        let lost = |tenant: Option<&str>, name: &str, runs| Lost {
            partition: Some(7),
            tenant: tenant.map(Into::into),
            name: name.into(),
            runs,
        };
        let some = || std::iter::once(3..5).collect();
        let lost = [
            lost(Some("a"), "pages", Vec::new()),
            lost(Some("a"), "local", some()),
            lost(None, "mirror/wikidata", Vec::new()),
        ];
        assert_eq!(
            meaning(&lost, &["b".into()]),
            " The record that registers `b` is gone, and no server serves that wiki without it. \
             Nothing makes `pages` of `a`, `mirror/wikidata` again, so nothing can be saved \
             there any more."
        );
        assert_eq!(meaning(&lost[1..2], &[]), "");
    }

    /// 03 §6.1 (0006 A83): what a replay passed over is named, the first few of it.
    #[test]
    fn what_was_passed_over_is_named() {
        let passed = |records| PassedOver {
            projection: "jobs".into(),
            records,
            first: 4,
            message: "no job starts there".into(),
        };
        assert_eq!(
            passed_over(&[(7, passed(1)), (8, passed(3))]),
            [
                "`jobs` lacks the record at offset 4 of 0x0000000000000007: no job starts there",
                "`jobs` lacks 3 records, the first at offset 4 of 0x0000000000000008: no job \
                 starts there",
            ]
        );
        let many: Vec<_> = (0..12).map(|p| (p, passed(2))).collect();
        assert_eq!(passed_over(&many).len(), 11);
        assert!(passed_over(&many)[10].starts_with("and 4 more"));
    }
}
