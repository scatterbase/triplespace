//! Bundles of the log for publication and backup (0006 §9.1, §9.2; 0103 §1): what both
//! `triplespace export` and the dump's public bundle need. The partitions and their
//! origins, the instance's `key:` records, [`Reader`], which decides what an export
//! leaves out of each record for a reader (0006 A30, A31), and [`write()`], which writes the
//! bundle with its extract: the records its own rest on that it does not hold (01 §8.5).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use scatter_actors::{Effective, KeyRecord, ReadDecision, Timestamp, read_decision};
pub use scatter_integrity::bundle::Withhold;
use scatter_integrity::bundle::{BundlePartition, Needs, add_extract, export_scoped};
use scatter_integrity::checkpoint::{instance_origin, tenant_origin_of_use};
use scatter_integrity::keys::KeyChain;
use scatter_integrity::records::{Entry, RecordsPartition};
use scatter_log::body::{ATTESTATION, Body, COMMENT, CONTENT, CORE_PARTS, MAX_PARTS};
use scatter_log::header::CONFIG_PARTITION;
use scatter_log::record::Record;
use scatter_log::registry::{History, Registrations};
use scatter_log::store::{Lost, Slot};
use scatter_log_postgres::{PgClient, checkpoints, log, merkle, reads};
use tokio_postgres::types::ToSql;
use tokio_postgres::{GenericClient, Transaction};
use triplespace_projections::acl_read;
use triplespace_projections::actors::payload;
use triplespace_projections::common::{PAYLOAD_CHANGESET, Partitions};

pub use scatter_integrity::checkpoint::host_of;
use triplespace_projections::common::target_kind;
use triplespace_projections::erasure;
use triplespace_projections::feed::{self, Viewer};
use triplespace_projections::tenants::{self, TenantEntry};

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
    /// The tenant whose it is, none for the instance, and its name.
    #[must_use]
    pub fn whose(&self) -> (Option<&str>, &str) {
        (tenant_of(&self.tenant), &self.name)
    }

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
    Ok(rows.into_iter().map(PartitionRow::from).collect())
}

/// One partition, where it is registered.
///
/// # Errors
///
/// The database's, as text.
pub async fn partition_row<C: PgClient>(
    client: &C,
    partition: u64,
) -> Result<Option<PartitionRow>, String> {
    let row = scatter_log_postgres::registry::describe(client, partition)
        .await
        .map_err(|e| format!("reading the partition registry: {e}"))?;
    Ok(row.map(PartitionRow::from))
}

impl From<scatter_log_postgres::registry::Registered> for PartitionRow {
    fn from(r: scatter_log_postgres::registry::Registered) -> Self {
        Self {
            partition: r.partition,
            tenant: r.tenant.unwrap_or_default(),
            name: r.name,
            integrity: r.integrity,
            export: r.export,
            origin: r.origin,
            graph_iri: r.graph_iri,
            history: r.history,
            hash: r.hash,
        }
    }
}

/// The tenant's current base, from the instance registry.
pub async fn tenant_base<C: GenericClient>(client: &C, tenant: &str) -> Result<String, String> {
    tenants::tenant(client, tenant)
        .await
        .map_err(|e| e.to_string())?
        .map(|t| t.base)
        .ok_or_else(|| format!("no base for tenant `{tenant}`"))
}

/// A partition's origin line, which everything that signs, bundles or proves goes
/// through: the one its registry row recorded at creation (01 §4.2; 0006 A29), so that a
/// tenant aliased to a new host signs under the host it was created under. Only a
/// partition created before `log.partition.origin` existed, and that no migration could
/// fill, falls back to its first checkpoint's or manifest's origin, and before any to one
/// derived from the tenant's current host and which use of it the tenant is, or the farm's:
/// the best that can be done when the host at creation was not recorded (0006 A29, A84). The
/// first checkpoint then fixes it, so it is taken from the tenant's record in the log and not
/// from the registry, which may be behind.
pub async fn origin_of<C: PgClient + GenericClient>(
    client: &C,
    row: &PartitionRow,
    farm_host: &str,
) -> Result<String, String> {
    if let Some(origin) = &row.origin {
        return Ok(origin.clone());
    }
    let s = |e: scatter_integrity::checkpoints::CheckpointStoreError| e.to_string();
    if let Some(first) = checkpoints::covering(client, row.partition, 0)
        .await
        .map_err(s)?
    {
        return Ok(first.checkpoint.origin);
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
        let tenant = tenants::recorded(client, &row.tenant)
            .await?
            .and_then(|config| TenantEntry::from_config(row.tenant.clone(), &config))
            .ok_or_else(|| format!("no record of a base for tenant `{}`", row.tenant))?;
        tenant_origin_of_use(&host_of(&tenant.base), tenant.host_use, &row.name)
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

/// Whose reads include the basis of an `erase` record: its reason class and the reference
/// to its authority (09 §6.6).
const VIEW_ERASURES: &str = "ts-viewerasures";

/// The window of [`Offsets`] as a statement's parameters: from, to, and the offsets named.
type Window = (Option<i64>, Option<i64>, Option<Vec<i64>>);

/// The `erase` records among those a reader decides on, each with the part that holds its
/// basis ([`erasure::basis_part`]) and the key it names, if it names one.
type Bases = BTreeMap<(u64, u64), (usize, Option<String>)>;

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
/// actor's name is hidden from the reader. An `erase` record's basis is among those the
/// content bit gives, and no bit decides it: [`Reader::decide`] withholds it whatever they
/// say, and [`Reader::left_parts`] gives it by a right of its own.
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
    /// The basis of an `erase` record, its reason class and authority, is withheld whoever
    /// asks (09 §6.6; 0006 A80), a holder of `ts-viewerasures` too: what is decided here is
    /// what a bundle, a dump or an export carries, and its maker hands that on. The
    /// record's route alone gives it, by [`Self::left_parts`]. For a record that holds its
    /// basis in its content, the content is withheld. The rest of an `erase` record is
    /// shown though its target is not readable, a page that is gone, deleted or restricted
    /// for moderation: its header, the feeds and the parts it erased say the same, and
    /// without it the log could not account for them (01 §8.3). One whose target is absent
    /// for the reader is absent too, and so is every record it would account for: by its
    /// activity row, or where it has none by the entity it names (`decide_erasures`).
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
        let bases = Self::bases(tx, ids, &window).await?;
        let mut unlisted = bases.clone();
        let at = Timestamp(now_micros());
        let actors: Vec<String> = rows
            .iter()
            .filter_map(|r| r.get::<_, Option<String>>(7))
            .collect();
        let hidden_actors = self.viewer.hidden_names(tx, &actors).await?;
        let mut readable: std::collections::HashMap<(i16, String), bool> =
            std::collections::HashMap::new();
        let mut out = std::collections::BTreeMap::new();
        for r in &rows {
            let partition = scatter_log_postgres::ids::partition_from_db(r.get(0));
            let offset = u64::try_from(r.get::<_, i64>(1)).unwrap_or_default();
            unlisted.remove(&(partition, offset));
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
            // A target the reader may not read, deleted or restricted: its records' parts,
            // but for the record of an erasure, which loses its basis alone, below.
            let (tk, tid) = if kind == Some(target_kind::RECORD) {
                (of_kind, of_id)
            } else {
                (kind, id)
            };
            if let (Some(tk), Some(tid)) = (tk, tid)
                && !bases.contains_key(&(partition, offset))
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
        self.decide_versions(tx, tenant, ids, window, &mut out)
            .await?;
        self.decide_erasures(tx, tenant, unlisted, &mut out).await?;
        // Last, so that no rule above it can give a basis back.
        for (at_record, (basis, _)) in bases {
            withhold_too(&mut out, at_record, basis);
        }
        Ok(out)
    }

    /// The `erase` records of the partitions `ids` within `window`, by what the log says
    /// of each: its payload type and its parts. An activity row does not tell them, since
    /// one of `config` or of an entity source has none.
    async fn bases<C: PgClient>(
        tx: &C,
        ids: &[i64],
        (from, to, list): &Window,
    ) -> Result<Bases, String> {
        use scatter_log_postgres::reads::Slice;
        let rows = Slice::new(1, 2, 3, 4)
            .query(
                tx,
                |records| {
                    format!(
                        "SELECT r.partition, r.\"offset\", r.body FROM {records} r
                          WHERE r.payload_type = $5"
                    )
                },
                &[&ids, from, to, list, &erasure::PAYLOAD],
            )
            .await
            .map_err(read_error)?;
        rows.iter()
            .map(|r| {
                let at_record = (
                    scatter_log_postgres::ids::partition_from_db(r.get(Slice::FIRST)),
                    u64::try_from(r.get::<_, i64>(Slice::FIRST + 1)).unwrap_or_default(),
                );
                let body = Body::decode(r.get(Slice::FIRST + 2))
                    .map_err(|e| format!("reading the log's records: {e}"))?;
                let content = body.content().value().ok().flatten();
                let key = content
                    .as_ref()
                    .and_then(|c| c.get("targets")?.get("key")?.as_text())
                    .map(str::to_owned);
                Ok((at_record, (erasure::basis_part(&body), key)))
            })
            .collect()
    }

    /// Withholds whole, in `out`, those of `erasures` that took an entity the reader may not
    /// know of (09 §5.3; 0126 A84). They are the `erase` records with no activity row, which
    /// a takedown writes in an entity source's partition.
    async fn decide_erasures<C: PgClient>(
        &self,
        tx: &C,
        tenant: &str,
        erasures: Bases,
        out: &mut BTreeMap<(u64, u64), Withhold>,
    ) -> Result<(), String> {
        let keyed: Vec<((u64, u64), String)> = erasures
            .into_iter()
            .filter_map(|(at_record, (_, key))| Some((at_record, key?)))
            .collect();
        let bound: Vec<i64> = keyed
            .iter()
            .map(|((partition, _), _)| scatter_log_postgres::ids::partition_to_db(*partition))
            .collect();
        let keys: Vec<String> = keyed.iter().map(|(_, key)| key.clone()).collect();
        let mut params: Vec<feed::Param> = vec![
            Box::new(tenant.to_string()),
            Box::new(bound),
            Box::new(keys),
        ];
        let Some(targets) =
            feed::visible_targets(&self.viewer.hidden, &mut params).filter(|_| !keyed.is_empty())
        else {
            return Ok(());
        };
        let refs: Vec<&(dyn ToSql + Sync)> = params
            .iter()
            .map(|p| p.as_ref() as &(dyn ToSql + Sync))
            .collect();
        let shown = tx
            .query(
                &format!(
                    "SELECT coalesce(({targets}), false)
                     FROM (SELECT $1::text AS tenant, x.partition, {}::smallint AS target_kind,
                                  x.target_id, NULL::jsonb AS params, x.n
                           FROM unnest($2::bigint[], $3::text[])
                                WITH ORDINALITY AS x(partition, target_id, n)) a
                     ORDER BY a.n",
                    target_kind::ENTITY
                ),
                &refs,
            )
            .await
            .map_err(|e| format!("reading what an erasure took: {e}"))?;
        for ((at_record, _), shown) in keyed.into_iter().zip(shown) {
            if !shown.get::<_, bool>(0) {
                out.insert(at_record, Withhold::Record);
            }
        }
        Ok(())
    }

    /// The parts of `record` that are kept from the rest and given to this reader, of those
    /// [`Self::decide`] gives as [`Withhold::Parts`]. For the record's route alone, which
    /// says of each that it is hidden: an export, a bundle and a dump carry no hidden part,
    /// whoever asks for them.
    ///
    /// Those a hiding withholds are left to the group it names (0023 §5; 09 §6.2; 0126
    /// A63). The attestation of an account whose name is hidden from the reader is not one,
    /// whatever the record's own hiding says.
    ///
    /// The basis of an `erase` record is given to a holder of `ts-viewerasures` and to no
    /// other (09 §6.6; 0016 A58), the group a hiding of the record names included. Where the
    /// content holds it and is hidden as well, the reader must pass both.
    ///
    /// # Errors
    ///
    /// A database failure.
    pub async fn left_parts<C: Partitions>(
        &self,
        tx: &C,
        tenant: &str,
        record: &Record,
    ) -> Result<Vec<usize>, String> {
        let h = record.header();
        let (partition, offset) = (h.partition, h.offset);
        let rows =
            triplespace_projections::queries::activity::hiding_of(tx, tenant, partition, &[offset])
                .await
                .map_err(|e| format!("reading what is hidden of a record: {e}"))?;
        // A record with no row, of `config` or of an entity source, has nothing hidden.
        let (visibility, actor) = rows
            .into_iter()
            .next()
            .map_or((0, None), |(_, visibility, actor)| (visibility, actor));
        let bits = self
            .viewer
            .left_parts(tx, [(partition, offset, visibility)])
            .await?
            .remove(&(partition, offset))
            .unwrap_or(0);
        let mut parts = withheld_parts(bits, false);
        if let Some(actor) = actor
            && parts.contains(&ATTESTATION)
            && self
                .viewer
                .hidden_names(tx, std::slice::from_ref(&actor))
                .await?
                .contains(&actor)
        {
            parts.retain(|p| *p != ATTESTATION);
        }
        if h.payload_type == erasure::PAYLOAD {
            let basis = erasure::basis_part(record.body());
            let hidden = basis == CONTENT && visibility & bits::CONTENT != 0;
            let given =
                self.effective.holds(VIEW_ERASURES) && (!hidden || parts.contains(&CONTENT));
            parts.retain(|p| *p != basis);
            if given {
                parts.push(basis);
            }
        }
        Ok(parts)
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
        (from, to, list): Window,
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
        let hidden_actors = self.viewer.hidden_names(tx, &actors).await?;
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
        (from, to, list): Window,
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
        // The log's records are read through the store's slice, which runs the statement
        // and checks the hash function of every partition of `ids` (22 §1.2 rule 13;
        // 0129 §1); each row leads with its partition's name.
        let records = scatter_log_postgres::reads::Slice::new(2, 3, 4, 5);
        let statement = |records: &str| {
            format!(
                "SELECT a.partition, a.\"offset\", a.target_kind, a.target_id,
                    coalesce(({targets}), false)
             FROM (SELECT r.partition, r.\"offset\", $1::text AS tenant,
                          (CASE WHEN r.payload_type = $6 THEN {entity} ELSE {page} END)::smallint
                              AS target_kind,
                          CASE WHEN r.payload_type = $6 THEN r.key
                               ELSE coalesce(r.page_id::text, r.key) END AS target_id,
                          NULL::jsonb AS params
                   FROM {records} r
                   WHERE r.payload_type = $6 OR r.payload_type = ANY($7)) a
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
            )
        };
        let refs: Vec<&(dyn ToSql + Sync)> = params
            .iter()
            .map(|p| p.as_ref() as &(dyn ToSql + Sync))
            .collect();
        let rows = records
            .query(tx, statement, &refs)
            .await
            .map_err(read_error)?;
        let first = scatter_log_postgres::reads::Slice::FIRST;
        for r in &rows {
            let partition_name: String = r.get(0);
            let at_record = (
                scatter_log_postgres::ids::partition_from_db(r.get(first)),
                u64::try_from(r.get::<_, i64>(first + 1)).unwrap_or_default(),
            );
            let target: (i16, String) = (r.get(first + 2), r.get(first + 3));
            if !r.get::<_, bool>(first + 4) {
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

/// Adds the part `part` to what `out` withholds of the record `at_record`, where that is
/// not every part of it already.
fn withhold_too(out: &mut BTreeMap<(u64, u64), Withhold>, at_record: (u64, u64), part: usize) {
    match out
        .entry(at_record)
        .or_insert_with(|| Withhold::Parts(Vec::new()))
    {
        Withhold::Parts(parts) if !parts.contains(&part) => parts.push(part),
        Withhold::Parts(_) | Withhold::AllParts | Withhold::Record => {}
    }
}

/// Why the log's records were not read. A refusal reads as it did when this reader checked
/// each row itself.
fn read_error(e: scatter_log::store::StoreError) -> String {
    match e {
        e @ scatter_log::store::StoreError::Refused(_) => e.to_string(),
        e => format!("reading the log's records: {e}"),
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

/// Whether what is asked of holds a partition, by its name and its export policy.
pub type Holds<'a> = &'a (dyn Fn(&str, &str) -> bool + Send + Sync);

/// A bundle to write.
#[derive(Clone, Copy)]
pub struct Plan<'a> {
    /// The tenant whose partitions these are; the whole instance's for `None`.
    pub tenant: Option<&'a str>,
    /// The partitions.
    pub partitions: &'a [BundlePartition],
    /// The scope: `backup`, or `export` for what an anonymous reader may read.
    pub scope: &'a str,
    /// What to leave out of each `(partition, offset)`.
    pub withhold: &'a BTreeMap<(u64, u64), Withhold>,
    /// Whose view an export is: its reader decides what the extract shows too.
    pub reader: Option<&'a Reader>,
    /// The farm's host, for a partition whose row records no origin ([`origin_of`]).
    pub farm_host: &'a str,
    /// When, microseconds since the epoch.
    pub created: u64,
    /// Which of the tenant's partitions, or of the instance's and everyone's, the bundle is
    /// to hold: one that is registered and gone is said ([`lost_from`]).
    pub holds: Holds<'a>,
    /// The directory, which must not exist or be empty.
    pub dest: &'a Path,
}

/// What the `config` partitions among `rows` say of the partitions they register.
async fn registrations<C: PgClient>(
    client: &C,
    rows: &[PartitionRow],
) -> Result<Registrations, String> {
    let mut out = Registrations::default();
    for config in rows.iter().filter(|r| r.name == "config") {
        let records = reads::by_key_prefix(client, config.partition, "graph:").await;
        for (_, record, _) in records.map_err(|e| e.to_string())? {
            out.note(tenant_of(&config.tenant), &record);
        }
    }
    Ok(out)
}

/// The tenant a registry row names: the empty string is the instance.
fn tenant_of(row: &str) -> Option<&str> {
    (!row.is_empty()).then_some(row)
}

/// The records lost from the partition of `row`, or of those at `offsets` alone, where what
/// `said` registers it as, or its row where nothing does, is never compacted (01 §8.1).
async fn lost_of<C: PgClient>(
    client: &C,
    said: &Registrations,
    row: &PartitionRow,
    offsets: Option<&[u64]>,
) -> Result<Option<Lost>, String> {
    let stated = History::parse(&row.history);
    if said.history(row.partition, &row.name, stated) != Some(History::Full) {
        return Ok(None);
    }
    match offsets {
        Some(offsets) => reads::lost_among(client, row.partition, offsets).await,
        None => reads::lost(client, row.partition).await,
    }
    .map_err(|e| e.to_string())
}

/// What is lost of the partitions that `holds` names among `rows`, which are the whole
/// instance's or all of one tenant's (01 §8.3; 0006 A82, A83): the records lost from each,
/// and those partitions that a `config` among `rows` registers and that are gone whole.
///
/// # Errors
///
/// A database failure, or a hash function this release does not compute.
pub async fn lost_from<C: PgClient>(
    client: &C,
    rows: &[PartitionRow],
    holds: Holds<'_>,
) -> Result<Vec<Lost>, String> {
    let said = registrations(client, rows).await?;
    let mut out = said.missing(|partition| rows.iter().any(|r| r.partition == partition));
    out.retain(|gone| {
        let registered = gone.partition.map_or(&[][..], |p| said.of(p));
        let export = registered.first().map_or("", |(_, g)| g.export.as_str());
        holds(&gone.name, export)
    });
    for row in rows.iter().filter(|r| holds(&r.name, &r.export)) {
        out.extend(lost_of(client, &said, row, None).await?);
    }
    Ok(out)
}

/// The records a document is written from, by partition: their offsets, or `None` where it
/// may be written from any of the partition's.
pub type Sources = BTreeMap<u64, Option<Vec<u64>>>;

/// Those of `sources` that are lost, each partition being what the `config` of whoever it is
/// registers it as.
///
/// # Errors
///
/// As [`lost_from`].
pub async fn lost_among<C: PgClient>(client: &C, sources: &Sources) -> Result<Vec<Lost>, String> {
    let mut rows = Vec::new();
    for partition in sources.keys() {
        rows.extend(partition_row(client, *partition).await?);
    }
    let owners: BTreeSet<&str> = rows.iter().map(|r| r.tenant.as_str()).collect();
    let mut configs = Vec::new();
    for owner in owners {
        let config = scatter_log_postgres::registry::find(client, tenant_of(owner), "config")
            .await
            .map_err(|e| format!("reading the partition registry: {e}"))?;
        configs.extend(config.map(PartitionRow::from));
    }
    let said = registrations(client, &configs).await?;
    let mut out = Vec::new();
    for row in &rows {
        let offsets = sources.get(&row.partition).and_then(Option::as_deref);
        out.extend(lost_of(client, &said, row, offsets).await?);
    }
    Ok(out)
}

/// Writes a bundle from one snapshot, with the key chain that signs its partitions (the
/// tenant's own, or the instance's; 01 §4.3) and its extract (01 §8.5). Gives what the log
/// has lost of what the bundle is to hold ([`lost_from`]) and of what its extract carries: a
/// record of which it holds the leaf alone, or a partition it lacks. The bundle is written
/// all the same, with everything there is, and is not to be passed off as whole (01 §8.2;
/// 0103 A24). It says that it is not finished, until whoever writes the last of it says so
/// ([`scatter_integrity::bundle::finish`]).
///
/// # Errors
///
/// A database or file system failure, or a log the bundle cannot be written from.
#[must_use = "a bundle that lacks records is not whole"]
pub async fn write(tx: &Transaction<'_>, plan: &Plan<'_>) -> Result<Vec<Lost>, String> {
    let s = |e: &dyn std::fmt::Display| e.to_string();
    let rows = partition_rows(tx, plan.tenant).await?;
    let mut lost = lost_from(tx, &rows, plan.holds).await?;
    let keys = key_records(tx, plan.tenant).await?;
    let needs = export_scoped(
        &log::PgLog::new(tx),
        &checkpoints::PgCheckpoints::new(tx),
        plan.partitions,
        &keys,
        plan.created,
        plan.dest,
        plan.scope,
        plan.withhold,
    )
    .await
    .map_err(|e| s(&e))?;
    // Under a chain that does not verify nothing can be proved, and the bundle says so.
    let Ok(chain) = KeyChain::from_records(&keys) else {
        return Ok(lost);
    };
    let extract = extract(tx, plan, &needs, &chain).await?;
    if !extract.is_empty() {
        add_extract(plan.dest, &extract).map_err(|e| s(&e))?;
    }
    let carried = extract.iter().map(|p| {
        let offsets = p.entries.iter().map(|e| e.offset);
        let offsets = offsets.chain(p.pending.iter().copied());
        (p.partition, Some(offsets.collect()))
    });
    lost.extend(lost_among(tx, &carried.collect()).await?);
    Ok(lost)
}

/// The records a bundle's own rest on that it does not hold (01 §8.5; 08 §6.2), each
/// proved against its partition's latest checkpoint.
///
/// - **The authorities** its attestations cite, from the instance's partitions, never
///   another tenant's. The operator who acted does not leave the instance: the attestation
///   is always withheld. An export is public and the instance `log` is not, so there an
///   authority of a partition that is not `public` keeps its header and its parts' leaves,
///   which is all a citation is checked against.
/// - **The key records** its client signatures are checked against (01 §2.4), where it does
///   not hold the tenant's `actors`: every record of a key that signs in it, whoever
///   registered it, with nothing but the key itself, and that as its reader may read it.
async fn extract(
    tx: &Transaction<'_>,
    plan: &Plan<'_>,
    needs: &Needs,
    chain: &KeyChain,
) -> Result<Vec<RecordsPartition>, String> {
    // implements 0006 §9.5 (A76)
    let mut out = Vec::new();
    for (&partition, offsets) in &needs.authorities {
        let Some(row) = partition_row(tx, partition).await? else {
            continue;
        };
        if !row.tenant.is_empty() && Some(row.tenant.as_str()) != plan.tenant {
            continue;
        }
        let shown = if plan.scope == "export" && row.export != "public" {
            Withhold::AllParts
        } else {
            Withhold::Parts(vec![ATTESTATION])
        };
        let offsets: Vec<u64> = offsets.iter().copied().collect();
        let withhold = offsets
            .iter()
            .map(|&o| ((partition, o), shown.clone()))
            .collect();
        out.push(prove(tx, &row, plan.farm_host, offsets, &withhold, Some(chain)).await?);
    }
    if let Some(tenant) = plan.tenant
        && !needs.keys.is_empty()
        && !plan.partitions.iter().any(|p| p.name == "actors")
        && let Some(row) = partition_rows(tx, Some(tenant))
            .await?
            .into_iter()
            .find(|r| r.name == "actors")
    {
        let offsets = signing_key_records(tx, tenant, row.partition, needs).await?;
        let mut withhold: BTreeMap<_, _> = offsets
            .iter()
            .map(|&o| {
                (
                    (row.partition, o),
                    Withhold::Parts(vec![COMMENT, ATTESTATION]),
                )
            })
            .collect();
        if let Some(reader) = plan.reader {
            let ids = [scatter_log_postgres::ids::partition_to_db(row.partition)];
            let hidden = reader
                .decide(tx, tenant, &ids, Offsets::At(&offsets))
                .await?;
            for (at, w) in hidden {
                match (withhold.get_mut(&at), w) {
                    (Some(Withhold::Parts(parts)), Withhold::Parts(more)) => parts.extend(more),
                    (Some(shown), w) => *shown = w,
                    (None, _) => {}
                }
            }
        }
        if !offsets.is_empty() {
            out.push(prove(tx, &row, plan.farm_host, offsets, &withhold, Some(chain)).await?);
        }
    }
    Ok(out)
}

/// The offsets in a tenant's `actors` of the records of the keys `needs` names that their
/// owners wrote. A key signs for the actor that registered it first (0024 A32), the one
/// `view.signing_key` holds it for (0129 §1, A5), so a later registrant's records of the
/// same key, which sign for nobody, are not carried.
async fn signing_key_records(
    tx: &Transaction<'_>,
    tenant: &str,
    actors: u64,
    needs: &Needs,
) -> Result<Vec<u64>, String> {
    // A signature names its key as text; text that is no key ID is no key's (0129 §2).
    let keys: Vec<scatter_actors::KeyId> = needs
        .keys
        .iter()
        .filter_map(|key| scatter_actors::KeyId::parse(key).ok())
        .collect();
    let holders = triplespace_projections::queries::actors::signing_key_holders(tx, tenant, &keys)
        .await
        .map_err(|e| format!("reading view.signing_key: {e}"))?;
    let mut offsets = Vec::new();
    for actor in holders {
        let records = log::read_by_key(tx, actors, &actor)
            .await
            .map_err(|e| e.to_string())?;
        offsets.extend(
            records
                .iter()
                .filter(|(_, r)| {
                    signing_key(r).is_some_and(|(_, key)| needs.keys.contains(&key.key_id))
                })
                .map(|(offset, _)| *offset),
        );
    }
    offsets.sort_unstable();
    Ok(offsets)
}

/// The actor a `scatter:v0/key` record is keyed by and the key it says, where it is one
/// whose content is there and reads.
#[must_use]
pub fn signing_key(record: &Record) -> Option<(&str, KeyRecord)> {
    let h = record.header();
    if h.payload_type != payload::KEY {
        return None;
    }
    let content = record.body().content().value().ok()??;
    Some((
        h.key.as_deref()?,
        scatter_log::cbor::from_value(content).ok()?,
    ))
}

/// The records of a partition at `offsets`, ascending, each as `withhold` leaves it and
/// with its inclusion proof against the partition's latest checkpoint. One past that
/// checkpoint is left out and listed as pending; and where `chain` is given and none of its
/// keys signed the checkpoint, every one is, until the partition is signed again.
///
/// # Errors
///
/// A database failure, or a part index a body does not have.
pub(crate) async fn prove<C: PgClient + GenericClient>(
    client: &C,
    row: &PartitionRow,
    farm_host: &str,
    offsets: Vec<u64>,
    withhold: &BTreeMap<(u64, u64), Withhold>,
    chain: Option<&KeyChain>,
) -> Result<RecordsPartition, String> {
    let s = |e: &dyn std::fmt::Display| e.to_string();
    // The recorded origin (01 §4.2; 0006 A29), which the checkpoint, if any, carries.
    let origin = origin_of(client, row, farm_host).await?;
    let checkpoint = checkpoints::latest(client, row.partition)
        .await
        .map_err(|e| s(&e))?
        .filter(|cp| chain.is_none_or(|c| cp.verify(&origin, &c.verifiers(&origin)).is_ok()));
    let size = checkpoint.as_ref().map_or(0, |c| c.checkpoint.size);
    let (covered, pending): (Vec<u64>, Vec<u64>) = offsets.into_iter().partition(|&o| o < size);
    let (nodes, paths) = if covered.is_empty() {
        (Vec::new(), Vec::new())
    } else {
        merkle::proofs(client, row.partition, &covered, size)
            .await
            .map_err(|e| s(&e))?
    };
    let mut entries = Vec::with_capacity(covered.len());
    for (&offset, path) in covered.iter().zip(paths) {
        let slot = log::read(client, row.partition, offset)
            .await
            .map_err(|e| s(&e))?;
        entries.push(Entry {
            offset,
            shown: redact(slot, withhold.get(&(row.partition, offset)))?,
            path: path.into_iter().map(|i| i as u64).collect(),
        });
    }
    Ok(RecordsPartition {
        partition: row.partition,
        name: row.name.clone(),
        origin,
        checkpoint,
        nodes: nodes.into_iter().map(|(_, _, h)| h).collect(),
        entries,
        pending,
    })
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
