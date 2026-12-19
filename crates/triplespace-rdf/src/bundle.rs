//! Bundles of the log for publication and backup (0006 §9.1, §9.2; 0103 §1): what both
//! `triplespace export` and the dump's public bundle need. The partitions and their
//! origins, the instance's `key:` records, and [`Reader`], which decides what an export
//! leaves out of each record for a reader (0006 A30, A31).

use scatter_actors::{Effective, ReadDecision, Timestamp, read_decision};
use scatter_integrity::bundle::Withhold;
use scatter_integrity::checkpoint::{instance_origin, tenant_origin};
use scatter_integrity::keys::KeyChain;
use scatter_log::body::{ATTESTATION, COMMENT, CONTENT, CORE_PARTS, MAX_PARTS};
use scatter_log::header::CONFIG_PARTITION;
use scatter_log::record::Record;
use scatter_log::store::Slot;
use scatter_log_postgres::{PgClient, checkpoints};
use tokio_postgres::GenericClient;
use tokio_postgres::types::ToSql;
use triplespace_projections::acl_read;
use triplespace_projections::common::{PAYLOAD_CHANGESET, Partitions};

pub use scatter_integrity::checkpoint::host_of;
use triplespace_projections::common::target_kind;
use triplespace_projections::feed::{self, Viewer};

fn now_micros() -> u64 {
    u64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_micros()),
    )
    .unwrap_or(u64::MAX)
}

/// One partition as the registry describes it.
#[derive(Debug, Clone)]
pub struct PartitionRow {
    /// The partition ID.
    pub partition: u64,
    /// The tenant, empty for an instance partition.
    pub tenant: String,
    /// The graph name.
    pub name: String,
    /// `logged` or `hashed`.
    pub integrity: String,
    /// `public`, `internal` or `private`.
    pub export: String,
    /// The origin line recorded at creation (01 §4.2; 0006 A29); none for a partition
    /// created before the column existed that no migration could fill.
    pub origin: Option<String>,
    /// The graph IRI.
    pub graph_iri: String,
    /// `full` or `latest`.
    pub history: String,
    /// The hash named in the genesis record.
    pub hash: String,
}

impl PartitionRow {
    /// The row as a backup bundle carries it (0103 A2), for a restore to register the
    /// partition again.
    #[must_use]
    pub fn registry(&self) -> scatter_integrity::PartitionRegistry {
        scatter_integrity::PartitionRegistry {
            tenant: (!self.tenant.is_empty()).then(|| self.tenant.clone()),
            graph_iri: self.graph_iri.clone(),
            history: self.history.clone(),
            integrity: self.integrity.clone(),
            export: self.export.clone(),
            hash: self.hash.clone(),
        }
    }
}

/// The partitions, all or one tenant's, ascending by ID.
pub async fn partition_rows<C: GenericClient>(
    client: &C,
    tenant: Option<&str>,
) -> Result<Vec<PartitionRow>, String> {
    // The driver's client of the connection: a statement through it runs in the
    // transaction `client` may be.
    let client = client.client();
    let rows = match tenant {
        Some(t) => scatter_log_postgres::registry::of_tenant(client, t).await,
        None => scatter_log_postgres::registry::all(client).await,
    }
    .map_err(|e| format!("reading the partition registry: {e}"))?;
    Ok(rows
        .into_iter()
        .map(|r| PartitionRow {
            partition: r.partition,
            tenant: r.tenant.unwrap_or_default(),
            name: r.name,
            integrity: r.integrity,
            export: r.export,
            origin: r.origin,
            graph_iri: r.graph_iri,
            history: r.history,
            hash: r.hash,
        })
        .collect())
}

/// The tenant's current base, from the instance registry.
pub async fn tenant_base<C: GenericClient>(client: &C, tenant: &str) -> Result<String, String> {
    client
        .query_opt(
            "SELECT config->>'base' FROM view.registry WHERE tenant = '' AND kind = 'tenant' AND code = $1",
            &[&tenant],
        )
        .await
        .map_err(|e| e.to_string())?
        .and_then(|r| r.get::<_, Option<String>>(0))
        .ok_or_else(|| format!("no base for tenant `{tenant}`"))
}

/// A partition's origin line, which everything that signs, bundles or proves goes
/// through: the one its registry row recorded at creation (01 §4.2; 0006 A29), so that a
/// tenant aliased to a new host signs under the host it was created under. Only a
/// partition created before `log.partition.origin` existed, and that no migration could
/// fill, falls back to its first checkpoint's or manifest's origin, and before any to one
/// derived from the tenant's current host, or the farm's: the best that can be done when
/// the host at creation was not recorded (0006 A29).
pub async fn origin_of<C: PgClient + GenericClient>(
    client: &C,
    row: &PartitionRow,
    farm_host: &str,
) -> Result<String, String> {
    if let Some(origin) = &row.origin {
        return Ok(origin.clone());
    }
    let s = |e: scatter_integrity::checkpoints::CheckpointStoreError| e.to_string();
    if let Some(first) = checkpoints::list(client, row.partition)
        .await
        .map_err(s)?
        .first()
    {
        return Ok(first.checkpoint.origin.clone());
    }
    if let Some((n, first)) = checkpoints::manifests(client, row.partition)
        .await
        .map_err(s)?
        .first()
    {
        let suffix = format!("/segment/{n}");
        if let Some(origin) = first.checkpoint.origin.strip_suffix(&suffix) {
            return Ok(origin.to_string());
        }
    }
    Ok(if row.tenant.is_empty() {
        instance_origin(farm_host, &row.name)
    } else {
        tenant_origin(
            &host_of(&tenant_base(client, &row.tenant).await?),
            &row.name,
        )
    })
}

/// The `key:` records of a `config` partition, in order, read through any connection:
/// the instance's for `None`, and for `Some(tenant)` the tenant's own, which its founding
/// record opened with a copy of the instance key (01 §4.3; 0018 §2). What a tenant's
/// `/.well-known/tlog/keys` serves and its bundles and exports carry.
///
/// # Errors
///
/// When the database fails, or the tenant has no `config` partition.
pub async fn key_records<C: PgClient + GenericClient>(
    client: &C,
    tenant: Option<&str>,
) -> Result<Vec<Record>, String> {
    const PAGE: usize = 1000;
    let partition = match tenant {
        None => CONFIG_PARTITION,
        Some(t) => partition_rows(client, Some(t))
            .await?
            .into_iter()
            .find(|r| r.name == "config")
            .map(|r| r.partition)
            .ok_or_else(|| format!("tenant `{t}` has no config partition"))?,
    };
    let mut out = Vec::new();
    let mut from = 0;
    loop {
        let page = scatter_log_postgres::log::scan(client, partition, from, PAGE)
            .await
            .map_err(|e| e.to_string())?;
        let Some((last, _)) = page.last() else {
            break;
        };
        from = last + 1;
        let done = page.len() < PAGE;
        out.extend(
            page.into_iter()
                .map(|(_, r)| r)
                .filter(KeyChain::is_key_record),
        );
        if done {
            break;
        }
    }
    Ok(out)
}

/// Which offsets [`Reader::decide`] looks at.
#[derive(Debug, Clone)]
pub enum Offsets<'a> {
    /// Every offset of the partitions.
    All,
    /// A range of them.
    Range(std::ops::Range<u64>),
    /// These offsets, in any of the partitions.
    At(&'a [u64]),
}

/// What a reader may read on one tenant: what an export scope keeps of each record.
pub struct Reader {
    effective: Effective,
    /// What the reader may see.
    pub viewer: Viewer,
}

/// The visibility bits of an activity row (0023 §5), as MediaWiki numbers them.
mod bits {
    pub const CONTENT: i16 = 1;
    pub const COMMENT: i16 = 2;
    pub const USER: i16 = 4;
}

/// The parts that a record's visibility bits hide, with its attestation where its
/// actor's name is hidden from the reader.
fn withheld_parts(visibility: i16, actor_hidden: bool) -> Vec<usize> {
    let mut parts = Vec::new();
    if visibility & bits::CONTENT != 0 {
        // The content is the core part and every part after the core three: a page
        // record keeps its text in one of those (`scatter_pages::TEXT_PART`), so the core
        // part alone would leave the text in the record.
        parts.push(CONTENT);
        parts.extend(CORE_PARTS..MAX_PARTS);
    }
    if visibility & bits::COMMENT != 0 {
        parts.push(COMMENT);
    }
    if visibility & bits::USER != 0 || actor_hidden {
        parts.push(ATTESTATION);
    }
    parts
}

impl Reader {
    /// The reader `effective` (an anonymous reader's, for an export) of `tenant`, refusing
    /// a tenant it may not read.
    ///
    /// # Errors
    ///
    /// A tenant the reader may not read, or a database failure.
    pub async fn new<C: Partitions>(
        tx: &C,
        tenant: &str,
        effective: Effective,
    ) -> Result<Self, String> {
        let at = Timestamp(now_micros());
        if !acl_read::tenant_readable(tx, tenant, &effective, at).await? {
            return Err(format!(
                "tenant `{tenant}` is not readable by this reader, so it has no export"
            ));
        }
        Ok(Self {
            viewer: Viewer::build(tx, tenant, &effective, at).await?,
            effective,
        })
    }

    /// What to withhold of each record of the partitions `ids`, of those `offsets` names:
    /// by its activity row where it has one, and by the target its header names where it
    /// has none (`decide_unlisted`).
    ///
    /// # Errors
    ///
    /// A database failure.
    #[allow(clippy::too_many_lines)]
    pub async fn decide<C: Partitions>(
        &self,
        tx: &C,
        tenant: &str,
        ids: &[i64],
        offsets: Offsets<'_>,
    ) -> Result<std::collections::BTreeMap<(u64, u64), Withhold>, String> {
        let bound = |n: u64| i64::try_from(n).unwrap_or(i64::MAX);
        let (from, to, at): (Option<i64>, Option<i64>, Option<Vec<i64>>) = match offsets {
            Offsets::All => (None, None, None),
            Offsets::Range(r) => (Some(bound(r.start)), Some(bound(r.end)), None),
            Offsets::At(list) => (None, None, Some(list.iter().map(|&o| bound(o)).collect())),
        };
        // The feeds' own row rules (0006 A31), selected per row rather than filtering:
        // whether the viewer may see the row's target at all, and whether a suppression
        // event is its group's (09 §6.5). A null answer (a suppression naming no group) is
        // "may not".
        let mut params: Vec<feed::Param> = vec![
            Box::new(tenant.to_string()),
            Box::new(ids.to_vec()),
            Box::new(from),
            Box::new(to),
            Box::new(at.clone()),
        ];
        let targets = feed::visible_targets(&self.viewer.hidden, &mut params)
            .unwrap_or_else(|| "true".into());
        let suppressions = feed::visible_suppressions(&self.viewer, &mut params);
        let lp = scatter_log_postgres::registry::join("lp", "a.partition");
        let sql = format!(
            "SELECT a.partition, a.\"offset\", a.target_kind, a.target_id,
                    a.params->'of'->>'kind', a.params->'of'->>'id', a.visibility,
                    a.actor_key, lp.name,
                    coalesce(({targets}), false), coalesce(({suppressions}), false)
             FROM view.activity a
             {lp}
             WHERE a.tenant = $1 AND a.partition = ANY($2)
               AND ($3::bigint IS NULL OR a.\"offset\" >= $3)
               AND ($4::bigint IS NULL OR a.\"offset\" < $4)
               AND ($5::bigint[] IS NULL OR a.\"offset\" = ANY($5))"
        );
        let refs: Vec<&(dyn ToSql + Sync)> = params
            .iter()
            .map(|p| p.as_ref() as &(dyn ToSql + Sync))
            .collect();
        let rows = tx
            .query(&sql, &refs)
            .await
            .map_err(|e| format!("reading view.activity: {e}"))?;
        let window = (from, to, at);
        let at = Timestamp(now_micros());
        let actors: Vec<String> = rows
            .iter()
            .filter_map(|r| r.get::<_, Option<String>>(7))
            .collect();
        let hidden_actors =
            acl_read::hidden_actors(tx, tenant, &actors, |g| self.viewer.reads_in(g), at).await?;
        let mut readable: std::collections::HashMap<(i16, String), bool> =
            std::collections::HashMap::new();
        let mut out = std::collections::BTreeMap::new();
        for r in &rows {
            let partition = scatter_log_postgres::ids::partition_from_db(r.get(0));
            let offset = u64::try_from(r.get::<_, i64>(1)).unwrap_or_default();
            let kind: Option<i16> = r.get(2);
            let id: Option<String> = r.get(3);
            let of_kind: Option<i16> = r.get::<_, Option<String>>(4).and_then(|k| k.parse().ok());
            let of_id: Option<String> = r.get(5);
            let partition_name: String = r.get(8);
            // Absent: a target a confidential restriction hides.
            if !r.get::<_, bool>(9) {
                out.insert((partition, offset), Withhold::Record);
                continue;
            }
            // A suppression event is its group's (09 §6.5).
            if !r.get::<_, bool>(10) {
                out.insert((partition, offset), Withhold::AllParts);
                continue;
            }
            // A target the reader may not read, deleted or restricted: its records' parts.
            let (tk, tid) = if kind == Some(target_kind::RECORD) {
                (of_kind, of_id)
            } else {
                (kind, id)
            };
            if let (Some(tk), Some(tid)) = (tk, tid)
                && !self
                    .reads(tx, tenant, (tk, tid), &partition_name, at, &mut readable)
                    .await?
            {
                out.insert((partition, offset), Withhold::AllParts);
                continue;
            }
            // The parts a record ACL hides, and a hidden actor's attestation.
            let visibility: i16 = r.get(6);
            let actor: Option<String> = r.get(7);
            let parts = withheld_parts(
                visibility,
                actor.is_some_and(|a| hidden_actors.contains(&a)),
            );
            if !parts.is_empty() {
                out.insert((partition, offset), Withhold::Parts(parts));
            }
        }
        self.decide_unlisted(tx, tenant, ids, window.clone(), at, &mut readable, &mut out)
            .await?;
        self.decide_versions(tx, tenant, ids, window, at, &mut out)
            .await?;
        Ok(out)
    }

    /// What to withhold of the file versions' own parts, added to `out` (12 §9; 0039
    /// A25): an `upload` record has no activity row, so its page alone decides it in
    /// `decide_unlisted`, and a version hidden on its own (revision deletion or
    /// suppression, `view.file_version.visibility` from its `record` ACL; 0023 §10) or by
    /// a hidden uploader's name (09 §6.3) is decided here, by the same bits as an activity
    /// row's. A record already withheld whole is left as it is.
    async fn decide_versions<C: Partitions>(
        &self,
        tx: &C,
        tenant: &str,
        ids: &[i64],
        (from, to, list): (Option<i64>, Option<i64>, Option<Vec<i64>>),
        at: Timestamp,
        out: &mut std::collections::BTreeMap<(u64, u64), Withhold>,
    ) -> Result<(), String> {
        let rows = tx
            .query(
                "SELECT v.partition, v.\"offset\", v.visibility, v.actor_key
                 FROM view.file_version v
                 WHERE v.tenant = $1 AND v.partition = ANY($2)
                   AND ($3::bigint IS NULL OR v.\"offset\" >= $3)
                   AND ($4::bigint IS NULL OR v.\"offset\" < $4)
                   AND ($5::bigint[] IS NULL OR v.\"offset\" = ANY($5))",
                &[&tenant, &ids, &from, &to, &list],
            )
            .await
            .map_err(|e| format!("reading view.file_version: {e}"))?;
        let actors: Vec<String> = rows
            .iter()
            .filter_map(|r| r.get::<_, Option<String>>(3))
            .collect();
        let hidden_actors =
            acl_read::hidden_actors(tx, tenant, &actors, |g| self.viewer.reads_in(g), at).await?;
        for r in &rows {
            let at_record = (
                scatter_log_postgres::ids::partition_from_db(r.get(0)),
                u64::try_from(r.get::<_, i64>(1)).unwrap_or_default(),
            );
            if out.contains_key(&at_record) {
                continue;
            }
            let visibility: i16 = r.get(2);
            let actor: Option<String> = r.get(3);
            let parts = withheld_parts(
                visibility,
                actor.is_some_and(|a| hidden_actors.contains(&a)),
            );
            if !parts.is_empty() {
                out.insert(at_record, Withhold::Parts(parts));
            }
        }
        Ok(())
    }

    /// What to withhold of the records that have no activity row, added to `out`: a
    /// record follows its target whether or not a row says so (09 §5.3; 17 §1.1; the
    /// audit's R19). A load's change sets in a mirror or an entity source have none
    /// (03 §4.6), and they are every record a large mirror holds.
    ///
    /// The target is the one the header names: a change set's key is its entity, and a
    /// page, thread or `upload` record carries its page ID, so a version of a deleted or
    /// restricted file page is withheld with the page (12 §9). A target a confidential restriction
    /// hides gives the leaf alone, and one the reader may not read otherwise gives no
    /// part, as for a record with a row. Only the records that could be withheld are
    /// read, so that an export of a mirror does not ask about each record of its load: a
    /// change set whose entity is hidden, has an ACL or is in a set, and every change set
    /// when a namespace, a graph or the tenant is under a moderation restriction, which
    /// reaches each entity's chain (09 §4.4). A page or thread record with no row is one
    /// the projection has not applied, and each is asked about.
    ///
    /// Not covered: the attestation of a load whose actor's name is hidden (09 §6.3),
    /// which would name every record of the load.
    #[allow(clippy::too_many_arguments)]
    async fn decide_unlisted<C: Partitions>(
        &self,
        tx: &C,
        tenant: &str,
        ids: &[i64],
        (from, to, list): (Option<i64>, Option<i64>, Option<Vec<i64>>),
        at: Timestamp,
        readable: &mut std::collections::HashMap<(i16, String), bool>,
        out: &mut std::collections::BTreeMap<(u64, u64), Withhold>,
    ) -> Result<(), String> {
        let mut params: Vec<feed::Param> = vec![
            Box::new(tenant.to_string()),
            Box::new(ids.to_vec()),
            Box::new(from),
            Box::new(to),
            Box::new(list),
            Box::new(PAYLOAD_CHANGESET.to_string()),
            Box::new(vec![
                triplespace_projections::pages::PAYLOAD.to_string(),
                triplespace_projections::threads::PAYLOAD.to_string(),
                triplespace_projections::files::PAYLOAD.to_string(),
            ]),
        ];
        let targets = feed::visible_targets(&self.viewer.hidden, &mut params)
            .unwrap_or_else(|| "true".into());
        let (entity, page) = (target_kind::ENTITY, target_kind::PAGE);
        let records = scatter_log_postgres::reads::slice("$2", "$3", "$4", "$5");
        let lp = scatter_log_postgres::registry::join("lp", "a.partition");
        let sql = format!(
            "SELECT a.partition, a.\"offset\", a.target_kind, a.target_id, lp.name,
                    coalesce(({targets}), false), lp.hash
             FROM (SELECT r.partition, r.\"offset\", $1::text AS tenant,
                          (CASE WHEN r.payload_type = $6 THEN {entity} ELSE {page} END)::smallint
                              AS target_kind,
                          CASE WHEN r.payload_type = $6 THEN r.key
                               ELSE coalesce(r.page_id::text, r.key) END AS target_id,
                          NULL::jsonb AS params
                   FROM {records} r
                   WHERE r.payload_type = $6 OR r.payload_type = ANY($7)) a
             {lp}
             WHERE a.target_id IS NOT NULL
               AND (a.target_kind = {page}
                    OR NOT coalesce(({targets}), false)
                    OR EXISTS (SELECT 1 FROM view.acl c WHERE c.tenant = a.tenant
                               AND c.target = 'acl:entity:' || a.target_id)
                    OR EXISTS (SELECT 1 FROM view.set_member m WHERE m.tenant = a.tenant
                               AND m.kind = 'entity' AND m.id = a.target_id)
                    OR EXISTS (SELECT 1 FROM view.acl c WHERE c.tenant = a.tenant
                               AND c.read_kind = 'moderation'
                               AND (c.target LIKE 'acl:namespace:%'
                                    OR c.target LIKE 'acl:graph:%'
                                    OR c.target LIKE 'acl:tenant:%')))
               AND NOT EXISTS (SELECT 1 FROM view.activity x WHERE x.tenant = a.tenant
                               AND x.partition = a.partition AND x.\"offset\" = a.\"offset\")"
        );
        let refs: Vec<&(dyn ToSql + Sync)> = params
            .iter()
            .map(|p| p.as_ref() as &(dyn ToSql + Sync))
            .collect();
        let rows = tx
            .query(&sql, &refs)
            .await
            .map_err(|e| format!("reading the log's records: {e}"))?;
        for r in &rows {
            scatter_log_postgres::reads::check_hash(r.get(4), r.get(6))
                .map_err(|e| e.to_string())?;
            let at_record = (
                scatter_log_postgres::ids::partition_from_db(r.get(0)),
                u64::try_from(r.get::<_, i64>(1)).unwrap_or_default(),
            );
            let target: (i16, String) = (r.get(2), r.get(3));
            let partition_name: String = r.get(4);
            if !r.get::<_, bool>(5) {
                out.insert(at_record, Withhold::Record);
            } else if !self
                .reads(tx, tenant, target, &partition_name, at, readable)
                .await?
            {
                out.insert(at_record, Withhold::AllParts);
            }
        }
        Ok(())
    }

    /// [`Self::target_readable`], asked once per target.
    async fn reads<C: Partitions>(
        &self,
        tx: &C,
        tenant: &str,
        target: (i16, String),
        graph: &str,
        at: Timestamp,
        known: &mut std::collections::HashMap<(i16, String), bool>,
    ) -> Result<bool, String> {
        if let Some(ok) = known.get(&target) {
            return Ok(*ok);
        }
        let ok = self
            .target_readable(tx, tenant, target.0, &target.1, graph, at)
            .await?;
        known.insert(target, ok);
        Ok(ok)
    }

    /// Whether the reader may read an entity or page now, by its chain (09 §5).
    async fn target_readable<C: Partitions>(
        &self,
        tx: &C,
        tenant: &str,
        kind: i16,
        id: &str,
        graph: &str,
        at: Timestamp,
    ) -> Result<bool, String> {
        Ok(match kind {
            target_kind::ENTITY => {
                // The entity as it is held, and the record's own graph: a record of an
                // entity that is absent is withheld whichever graph it is in, as its
                // activity rows are (`feed::visible_targets`; 09 §9.2).
                let held = acl_read::Held::read(tx, tenant, id).await?.and(graph);
                let chain = acl_read::entity_chain(tx, tenant, id, &held).await?;
                read_decision(&self.effective, &chain, at) == ReadDecision::Readable
            }
            target_kind::PAGE => match id.parse::<u64>() {
                Ok(page) => acl_read::page_readable(tx, tenant, &self.effective, page).await?,
                Err(_) => true,
            },
            _ => true,
        })
    }
}

/// How a route names a partition: by ID, as record IRIs do, or by name, as origin lines
/// and `/.well-known/tlog/` do.
#[derive(Debug, Clone, Copy)]
pub enum PartitionRef<'a> {
    /// The partition ID.
    Id(u64),
    /// The partition's name on its tenant.
    Name(&'a str),
}

/// The partition `which` of `tenant` if it is published to `reader`: the tenant's own,
/// `public`, and of no graph a confidential restriction hides from the reader (17 §1.1).
///
/// # Errors
///
/// A database failure.
pub async fn published<C: GenericClient>(
    client: &C,
    tenant: &str,
    reader: &Reader,
    which: PartitionRef<'_>,
) -> Result<Option<PartitionRow>, String> {
    Ok(partition_rows(client, Some(tenant))
        .await?
        .into_iter()
        .find(|r| match which {
            PartitionRef::Id(id) => r.partition == id,
            PartitionRef::Name(name) => r.name == name,
        })
        .filter(|r| r.export == "public" && !reader.viewer.hidden.graphs.contains(&r.name)))
}

pub use scatter_integrity::records::Shown;

/// What an export shows of `slot` under `withhold`, as [`scatter_integrity::bundle`]
/// writes it.
///
/// # Errors
///
/// A part index the body does not have.
pub fn redact(slot: Slot, withhold: Option<&Withhold>) -> Result<Shown, String> {
    let mut record = match (slot, withhold) {
        (slot, Some(Withhold::Record)) => return Ok(Shown::Leaf(slot.leaf())),
        (Slot::Compacted { leaf }, _) => return Ok(Shown::Leaf(leaf)),
        (Slot::Record(r), _) => r,
    };
    let present: Vec<usize> = record
        .body()
        .parts()
        .iter()
        .enumerate()
        .filter(|(_, p)| !p.is_erased())
        .map(|(i, _)| i)
        .collect();
    let parts: Vec<usize> = match withhold {
        Some(Withhold::Parts(want)) => present.into_iter().filter(|i| want.contains(i)).collect(),
        Some(Withhold::AllParts) => present,
        _ => Vec::new(),
    };
    for &i in &parts {
        record.body_mut().erase(i).map_err(|e| e.to_string())?;
    }
    Ok(Shown::Record {
        record,
        withheld: parts,
    })
}
