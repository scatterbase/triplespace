//! `view.graph_state` and `view.entity_revision` (0083 §4, A1): the tier-1 state of the
//! local graph, written in the appending transaction beside the record.
//!
//! For every change-set record of a tenant's `local` partition about an entity, the
//! projection reads the graph's current state for the key from `view.graph_state`,
//! applies the record's operation, writes the new state back (`version` bumped, the
//! record's offset as the graph's latest) and inserts the state after the revision into
//! `view.entity_revision` under the record's revision ID. A past state is then one row,
//! never a replay; [`crate::revisions`] reads it and keeps the fold only for rows the
//! table does not have (a database migrated before a rebuild).
//!
//! An erased record, whose content part is gone, leaves the state as it was: the fold
//! skips it too. A key with no row yet is seeded from its earlier records, so a database
//! that gains the table after the key had records (0083 A1) writes a whole state on the
//! next edit rather than one that starts at that edit; a rebuild fills the rest. The `pages` partition joins when the pages stack writes to it; the
//! `derived/*` and `source/*` graphs join with their writers (0083 §4).
//!
//! The stored form is `LocalState::to_storage_json`, as bytes. It is a serving table's
//! cell, not a record: nothing hashes it, and a rebuild re-derives it from the log.

use scatter_log::header::{CONFIG_PARTITION, Header};
use scatter_log::record::Record;
use scatter_projection::{Applied, Backend, BoxFuture, Projection, Step};
use scatter_wikibase_changeset::apply::LocalState;

use crate::backend::PgCx;
use crate::common::{PAYLOAD_CHANGESET, operation, partition_info};
use crate::sources::entity_subject;
use scatter_log_postgres::PgClient;

fn sql(e: &tokio_postgres::Error) -> String {
    crate::common::describe(e)
}

/// The graph a partition's records are deltas of, for the state tables: `local` for the
/// tenant's local partition; nothing else yet.
fn delta_graph(name: &str) -> Option<&'static str> {
    match name {
        "local" => Some("local"),
        _ => None,
    }
}

/// `view.graph_state` and `view.entity_revision`.
#[derive(Debug, Default, Clone, Copy)]
pub struct RevisionStateProjection;

/// Gives the state of a source's entity the type the tenant declares for it (05 §6.2). The
/// fold is the model's, which knows no declaration, and a state folded before the source's
/// entities had a type of their own says the source's name; so the type is settled where a
/// state is read, and no stored state is rewritten for it. One indexed read for an ID with a
/// colon, and none for any other.
///
/// # Errors
///
/// The database's.
pub async fn typed<C: PgClient>(
    client: &C,
    tenant: &str,
    mut state: LocalState,
) -> Result<LocalState, String> {
    if let Some(entity) = &mut state.entity
        && let Some(declared) = crate::entity_sources::type_of(client, tenant, &entity.id).await?
    {
        entity.entity_type = declared;
    }
    Ok(state)
}

/// Reads a graph's current state for a key, where it has a stored row.
pub async fn graph_state<C: PgClient>(
    client: &C,
    tenant: &str,
    entity_id: &str,
    graph: &str,
) -> Result<Option<(LocalState, u64, i64)>, String> {
    match stored_graph_state(client, tenant, entity_id, graph).await? {
        Some((state, offset, version)) => {
            Ok(Some((typed(client, tenant, state).await?, offset, version)))
        }
        None => Ok(None),
    }
}

/// [`graph_state`] as it is stored: what the next record is folded onto.
async fn stored_graph_state<C: PgClient>(
    client: &C,
    tenant: &str,
    entity_id: &str,
    graph: &str,
) -> Result<Option<(LocalState, u64, i64)>, String> {
    let row = client
        .query_opt(
            "SELECT state, \"offset\", version FROM view.graph_state
             WHERE tenant = $1 AND entity_id = $2 AND graph = $3",
            &[&tenant, &entity_id, &graph],
        )
        .await
        .map_err(|e| sql(&e))?;
    row.map(|r| {
        let bytes: Vec<u8> = r.get(0);
        let state = decode(&bytes)?;
        let offset = u64::try_from(r.get::<_, i64>(1)).unwrap_or(0);
        Ok((state, offset, r.get::<_, i64>(2)))
    })
    .transpose()
}

/// Reads the local-graph state after a revision, by revision ID.
pub async fn revision_state<C: PgClient>(
    client: &C,
    tenant: &str,
    revid: u64,
) -> Result<Option<(LocalState, u64, u64)>, String> {
    let row = client
        .query_opt(
            "SELECT state, partition, \"offset\" FROM view.entity_revision
             WHERE tenant = $1 AND revid = $2 AND state IS NOT NULL",
            &[&tenant, &i64::try_from(revid).unwrap_or(i64::MAX)],
        )
        .await
        .map_err(|e| sql(&e))?;
    let Some(r) = row else { return Ok(None) };
    let bytes: Vec<u8> = r.get(0);
    Ok(Some((
        typed(client, tenant, decode(&bytes)?).await?,
        scatter_log_postgres::ids::partition_from_db(r.get(1)),
        u64::try_from(r.get::<_, i64>(2)).unwrap_or(0),
    )))
}

/// Reads the local-graph state after the record at an offset.
pub async fn state_at_record<C: PgClient>(
    client: &C,
    partition: u64,
    offset: u64,
) -> Result<Option<(LocalState, u64)>, String> {
    let row = client
        .query_opt(
            "SELECT state, revid, tenant FROM view.entity_revision
             WHERE partition = $1 AND \"offset\" = $2 AND state IS NOT NULL",
            &[
                &scatter_log_postgres::ids::partition_to_db(partition),
                &i64::try_from(offset).unwrap_or(i64::MAX),
            ],
        )
        .await
        .map_err(|e| sql(&e))?;
    let Some(r) = row else { return Ok(None) };
    let bytes: Vec<u8> = r.get(0);
    Ok(Some((
        typed(client, r.get(2), decode(&bytes)?).await?,
        u64::try_from(r.get::<_, i64>(1)).unwrap_or(0),
    )))
}

/// The stored form.
#[must_use]
pub fn encode(state: &LocalState) -> Vec<u8> {
    state.to_storage_json().to_string().into_bytes()
}

/// From the stored form. A state written before the log refused U+0000 may hold one, escaped,
/// where a rebuild, which reads it from the records, now writes U+FFFD: it is read as that
/// (01 §3.5), so a state says the same whichever wrote it.
pub fn decode(bytes: &[u8]) -> Result<LocalState, String> {
    let bad = |e: &dyn std::fmt::Display| format!("stored state: {e}");
    let text = std::str::from_utf8(bytes).map_err(|e| bad(&e))?;
    let mut v: serde_json::Value = serde_json::from_str(text).map_err(|e| bad(&e))?;
    if text.contains("\\u0000") {
        let read = scatter_log::cbor::Value::from_json_owned(v).without_null();
        v = read.to_json().map_err(|e| bad(&e))?;
    }
    LocalState::from_storage_json(&v)
}

/// Applies one record: the key's state after it, and the revision's row.
async fn apply_record(cx: &PgCx, record: &Record) -> Result<Applied, String> {
    let h = record.header();
    let info = partition_info(cx, h.partition).await?;
    let Some(graph) = delta_graph(&info.name) else {
        return Ok(Applied::default());
    };
    let Some(op) = operation(record)? else {
        return Ok(Applied::default());
    };
    let Some(id) = entity_subject(&op) else {
        return Ok(Applied::default());
    };
    let entity_id = id.as_str().to_string();
    let (mut state, version) =
        if let Some((s, _, v)) = stored_graph_state(cx, &info.tenant, &entity_id, graph).await? {
            (s, v)
        } else {
            // No row yet: either the key's first local record, or a database that
            // gained the table after the key had records (0083 A1). Seed from the
            // records before this one, so the state is whole without a rebuild.
            let earlier = crate::revisions::local_revisions(cx, &info.tenant, &id).await?;
            let mut seed = LocalState::new();
            for r in earlier.iter().filter(|r| r.offset() < h.offset) {
                seed.apply(&r.operation, Some(r.offset()));
            }
            (seed, 0)
        };
    state.apply(&op, Some(h.offset));
    let bytes = encode(&state);
    let offset = i64::try_from(h.offset).map_err(|e| e.to_string())?;
    let mut rows = cx
        .execute(
            "INSERT INTO view.graph_state (tenant, entity_id, graph, state, \"offset\", version)
             VALUES ($1, $2, $3, $4, $5, $6)
             ON CONFLICT (tenant, entity_id, graph) DO UPDATE SET
               state = EXCLUDED.state, \"offset\" = EXCLUDED.\"offset\", version = EXCLUDED.version",
            &[&info.tenant, &entity_id, &graph, &bytes, &offset, &(version + 1)],
        )
        .await
        .map_err(|e| sql(&e))?;
    if let Some(revid) = h.revid {
        rows += cx
            .execute(
                "INSERT INTO view.entity_revision (tenant, revid, entity_id, partition, \"offset\", state)
                 VALUES ($1, $2, $3, $4, $5, $6)
                 ON CONFLICT (tenant, revid) DO UPDATE SET
                   entity_id = EXCLUDED.entity_id, partition = EXCLUDED.partition,
                   \"offset\" = EXCLUDED.\"offset\", state = EXCLUDED.state",
                &[
                    &info.tenant,
                    &i64::try_from(revid).map_err(|e| e.to_string())?,
                    &entity_id,
                    &scatter_log_postgres::ids::partition_to_db(h.partition),
                    &offset,
                    &bytes,
                ],
            )
            .await
            .map_err(|e| sql(&e))?;
    }
    Ok(Applied::rows(usize::try_from(rows).unwrap_or(0)))
}

/// Folds an entity's local states again from the records that remain (01 §5.3; 0006
/// A16): after an erasure removes a change set's content, every state after it is the
/// fold without it, as a rebuild would write them. Rewrites the entity's rows of
/// `view.entity_revision` in the partition and its `view.graph_state` row, which goes
/// when no record remains. Returns the rows written.
///
/// # Errors
///
/// The database's, or a record that does not decode.
pub async fn refold(
    cx: &PgCx,
    tenant: &str,
    partition: u64,
    id: &scatter_wikibase_model::id::EntityId,
) -> Result<u64, String> {
    let info = partition_info(cx, partition).await?;
    let Some(graph) = delta_graph(&info.name) else {
        return Ok(0);
    };
    let entity_id = id.as_str().to_string();
    let p = scatter_log_postgres::ids::partition_to_db(partition);
    let mut rows = cx
        .execute(
            "DELETE FROM view.entity_revision WHERE tenant = $1 AND entity_id = $2 AND partition = $3",
            &[&tenant, &entity_id, &p],
        )
        .await
        .map_err(|e| sql(&e))?;
    let mut state = LocalState::new();
    let mut last = None;
    for r in crate::revisions::local_revisions(cx, tenant, id).await? {
        state.apply(&r.operation, Some(r.offset()));
        last = Some(r.offset());
        if let Some(revid) = r.header.revid {
            rows += cx
                .execute(
                    "INSERT INTO view.entity_revision (tenant, revid, entity_id, partition, \"offset\", state)
                     VALUES ($1, $2, $3, $4, $5, $6)
                     ON CONFLICT (tenant, revid) DO UPDATE SET
                       entity_id = EXCLUDED.entity_id, partition = EXCLUDED.partition,
                       \"offset\" = EXCLUDED.\"offset\", state = EXCLUDED.state",
                    &[
                        &tenant,
                        &i64::try_from(revid).map_err(|e| e.to_string())?,
                        &entity_id,
                        &p,
                        &i64::try_from(r.offset()).map_err(|e| e.to_string())?,
                        &encode(&state),
                    ],
                )
                .await
                .map_err(|e| sql(&e))?;
        }
    }
    rows += match last {
        Some(offset) => cx
            .execute(
                "INSERT INTO view.graph_state (tenant, entity_id, graph, state, \"offset\", version)
                 VALUES ($1, $2, $3, $4, $5, 1)
                 ON CONFLICT (tenant, entity_id, graph) DO UPDATE SET
                   state = EXCLUDED.state, \"offset\" = EXCLUDED.\"offset\",
                   version = view.graph_state.version + 1",
                &[
                    &tenant,
                    &entity_id,
                    &graph,
                    &encode(&state),
                    &i64::try_from(offset).map_err(|e| e.to_string())?,
                ],
            )
            .await
            .map_err(|e| sql(&e))?,
        None => cx
            .execute(
                "DELETE FROM view.graph_state WHERE tenant = $1 AND entity_id = $2 AND graph = $3",
                &[&tenant, &entity_id, &graph],
            )
            .await
            .map_err(|e| sql(&e))?,
    };
    Ok(rows)
}

/// [`apply_record`] for a block (0013 A95): the keys' states read in one statement, each
/// key's records folded onto its state in order, and the states and the revisions' rows
/// written in one statement a table. A key with no state yet is seeded from its earlier
/// records as [`apply_record`] seeds it, which one statement finds the need for: none,
/// for a key the block is the first to write. `None` when the block names a revision ID
/// twice, which one statement cannot write.
#[allow(clippy::too_many_lines)]
async fn apply_block(cx: &PgCx, records: &[Record]) -> Result<Option<Applied>, String> {
    let Some(first) = records.first() else {
        return Ok(Some(Applied::default()));
    };
    let info = partition_info(cx, first.header().partition).await?;
    let Some(graph) = delta_graph(&info.name) else {
        return Ok(Some(Applied::default()));
    };
    // The records that say something about an entity, each with its operation.
    let mut entries = Vec::with_capacity(records.len());
    let mut named = std::collections::BTreeSet::new();
    for record in records {
        let Some(op) = operation(record)? else {
            continue;
        };
        let Some(id) = entity_subject(&op) else {
            continue;
        };
        if let Some(revid) = record.header().revid
            && !named.insert(revid)
        {
            return Ok(None);
        }
        entries.push((record, op, id));
    }
    if entries.is_empty() {
        return Ok(Some(Applied::default()));
    }
    let mut ids: Vec<&str> = entries.iter().map(|(_, _, id)| id.as_str()).collect();
    ids.sort_unstable();
    ids.dedup();
    let mut states: std::collections::BTreeMap<String, (LocalState, i64)> = cx
        .query(
            "SELECT entity_id, state, version FROM view.graph_state
             WHERE tenant = $1 AND graph = $2 AND entity_id = ANY($3)",
            &[&info.tenant, &graph, &ids],
        )
        .await
        .map_err(|e| sql(&e))?
        .iter()
        .map(|r| {
            let bytes: Vec<u8> = r.get(1);
            Ok((r.get::<_, String>(0), (decode(&bytes)?, r.get::<_, i64>(2))))
        })
        .collect::<Result<_, String>>()?;
    // A key with no row: its first record here, and whether records came before it.
    let mut unseeded: Vec<(&Record, &scatter_wikibase_model::id::EntityId)> = Vec::new();
    for (record, _, id) in &entries {
        if !states.contains_key(id.as_str()) && !unseeded.iter().any(|(_, u)| *u == id) {
            unseeded.push((record, id));
        }
    }
    if !unseeded.is_empty() {
        let keys: Vec<&str> = unseeded
            .iter()
            .filter_map(|(r, _)| r.header().key.as_deref())
            .collect();
        let earlier = scatter_log_postgres::reads::keys_before(
            cx,
            first.header().partition,
            &keys,
            first.header().offset,
        )
        .await
        .map_err(|e| e.to_string())?;
        for (record, id) in unseeded {
            let mut seed = LocalState::new();
            let has_earlier = record
                .header()
                .key
                .as_deref()
                .is_none_or(|k| earlier.contains(k));
            if has_earlier {
                // A database that gained the table after the key had records (0083 A1).
                let before = crate::revisions::local_revisions(cx, &info.tenant, id).await?;
                for r in before
                    .iter()
                    .filter(|r| r.offset() < record.header().offset)
                {
                    seed.apply(&r.operation, Some(r.offset()));
                }
            }
            states.insert(id.as_str().to_string(), (seed, 0));
        }
    }
    // Each record onto its key's state, in order: the state after it is its revision's.
    let partition = scatter_log_postgres::ids::partition_to_db(first.header().partition);
    let (mut rev_ids, mut rev_entities, mut rev_offsets, mut rev_states) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut latest: std::collections::BTreeMap<&str, (Vec<u8>, i64)> =
        std::collections::BTreeMap::new();
    for (record, op, id) in &entries {
        let h = record.header();
        let (state, version) = states
            .get_mut(id.as_str())
            .ok_or("every key of the block has a state")?;
        state.apply(op, Some(h.offset));
        *version += 1;
        let bytes = encode(state);
        let offset = i64::try_from(h.offset).map_err(|e| e.to_string())?;
        if let Some(revid) = h.revid {
            rev_ids.push(i64::try_from(revid).map_err(|e| e.to_string())?);
            rev_entities.push(id.as_str());
            rev_offsets.push(offset);
            rev_states.push(bytes.clone());
        }
        latest.insert(id.as_str(), (bytes, offset));
    }
    let (mut g_ids, mut g_states, mut g_offsets, mut g_versions) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for (id, (bytes, offset)) in latest {
        g_versions.push(states[id].1);
        g_ids.push(id);
        g_states.push(bytes);
        g_offsets.push(offset);
    }
    let graph_rows = async {
        cx.execute(
        "INSERT INTO view.graph_state (tenant, entity_id, graph, state, \"offset\", version)
         SELECT $1, t.entity_id, $2, t.state, t.o, t.version
         FROM unnest($3::text[], $4::bytea[], $5::bigint[], $6::bigint[]) AS t(entity_id, state, o, version)
         ON CONFLICT (tenant, entity_id, graph) DO UPDATE SET
           state = EXCLUDED.state, \"offset\" = EXCLUDED.\"offset\", version = EXCLUDED.version",
        &[&info.tenant, &graph, &g_ids, &g_states, &g_offsets, &g_versions],
    )
        .await
    };
    let revision_rows = async {
        if rev_ids.is_empty() {
            return Ok(0);
        }
        cx.execute(
            "INSERT INTO view.entity_revision (tenant, revid, entity_id, partition, \"offset\", state)
             SELECT $1, t.revid, t.entity_id, $2, t.o, t.state
             FROM unnest($3::bigint[], $4::text[], $5::bigint[], $6::bytea[]) AS t(revid, entity_id, o, state)
             ON CONFLICT (tenant, revid) DO UPDATE SET
               entity_id = EXCLUDED.entity_id, partition = EXCLUDED.partition,
               \"offset\" = EXCLUDED.\"offset\", state = EXCLUDED.state",
            &[&info.tenant, &partition, &rev_ids, &rev_entities, &rev_offsets, &rev_states],
        )
        .await
    };
    let (a, b) = match tokio::join!(graph_rows, revision_rows) {
        (Ok(a), Ok(b)) => (a, b),
        (a, b) => {
            return Err(crate::common::cause([
                a.err().map(|e| sql(&e)),
                b.err().map(|e| sql(&e)),
            ]));
        }
    };
    Ok(Some(Applied::rows(usize::try_from(a + b).unwrap_or(0))))
}

impl<B: Backend<Cx = PgCx>> Projection<B> for RevisionStateProjection {
    fn name(&self) -> &'static str {
        "revision_state"
    }

    fn step(&self) -> Step {
        Step::Registry
    }

    fn accepts(&self, header: &Header) -> bool {
        header.partition != CONFIG_PARTITION && header.payload_type == PAYLOAD_CHANGESET
    }

    /// Reads no other projection's rows (0013 A89): the key's state is folded from its own
    /// table and the log, record by record, in a block as one at a time.
    fn repeats_in_block(&self, _earlier: &[&Record], _later: &Record) -> bool {
        true
    }

    fn apply<'a>(
        &'a self,
        cx: &'a mut PgCx,
        record: &'a Record,
    ) -> BoxFuture<'a, Result<Applied, String>> {
        Box::pin(async move { apply_record(cx, record).await })
    }

    /// A block's states are read in one statement, folded in memory and written in one
    /// statement a table (`apply_block`; 0013 A95); a block that names a revision ID
    /// twice is applied a key at a time (`common::by_key`; A93).
    fn apply_many<'a>(
        &'a self,
        cx: &'a mut PgCx,
        records: &'a [Record],
    ) -> BoxFuture<'a, Result<Applied, String>> {
        Box::pin(async move {
            let cx: &PgCx = cx;
            if let Some(applied) = apply_block(cx, records).await? {
                return Ok(applied);
            }
            crate::common::by_key(records, &|record| Box::pin(apply_record(cx, record))).await
        })
    }

    fn reset<'a>(&'a self, cx: &'a mut PgCx, partition: u64) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let info = partition_info(cx, partition).await?;
            let Some(graph) = delta_graph(&info.name) else {
                return Ok(());
            };
            cx.execute(
                "DELETE FROM view.graph_state WHERE tenant = $1 AND graph = $2",
                &[&info.tenant, &graph],
            )
            .await
            .map_err(|e| sql(&e))?;
            cx.execute(
                "DELETE FROM view.entity_revision WHERE partition = $1",
                &[&scatter_log_postgres::ids::partition_to_db(partition)],
            )
            .await
            .map(|_| ())
            .map_err(|e| sql(&e))
        })
    }
}

/// The stored state of a row of `view.entity_revision`, named by the alias given, for a
/// reader's SQL: the row's own, or for a page's move that of the record it names, which
/// holds the text the page kept (0006 A78). `NULL` where that text is not held. A literal,
/// so that a statement written as one can hold it.
#[macro_export]
macro_rules! stored_state {
    ($alias:literal) => {
        concat!(
            "COALESCE(",
            $alias,
            ".state, (SELECT text_r.state FROM view.entity_revision text_r ",
            "WHERE text_r.partition = ",
            $alias,
            ".partition AND text_r.\"offset\" = ",
            $alias,
            ".text_offset))"
        )
    };
}

/// The SQL that is true of a page's row of `view.entity_revision`, named by the alias
/// given, whose text is hidden (the content bit of `view.activity.visibility`; 0023 §5):
/// on the revision itself, or for a move on the record that holds its text (0006 A78).
/// Each is asked by the whole key of its row, tenant first: every index of
/// `view.activity` begins with the tenant.
#[macro_export]
macro_rules! stored_text_hidden {
    ($alias:literal) => {
        concat!(
            "(EXISTS (SELECT 1 FROM view.activity text_a WHERE text_a.tenant = ",
            $alias,
            ".tenant AND text_a.partition = ",
            $alias,
            ".partition AND text_a.\"offset\" = ",
            $alias,
            ".\"offset\" AND text_a.visibility & 1 <> 0)",
            " OR EXISTS (SELECT 1 FROM view.activity text_a WHERE text_a.tenant = ",
            $alias,
            ".tenant AND text_a.partition = ",
            $alias,
            ".partition AND text_a.\"offset\" = ",
            $alias,
            ".text_offset AND text_a.visibility & 1 <> 0))"
        )
    };
}

/// A page's revisions as [`put_texts`] writes them: their IDs, their offsets and their
/// texts, in step.
pub(crate) type Texts<'a> = (&'a [i64], &'a [i64], &'a [Option<&'a [u8]>]);

/// Writes the text of a page's revisions as their states, for [`crate::pages`]: a page's
/// revision is kept where an entity's is, under the page's ID (10 §3). A revision whose
/// text the record does not hold, erased or withheld by its source, has a row with no
/// state, so that no reader takes the text before it for the page's (0006 A78).
///
/// # Errors
///
/// The database's.
pub(crate) async fn put_texts(
    cx: &PgCx,
    tenant: &str,
    entity_id: &str,
    partition: i64,
    revisions: Texts<'_>,
) -> Result<u64, String> {
    let (revids, offsets, texts) = revisions;
    cx.execute(
        "INSERT INTO view.entity_revision (tenant, revid, entity_id, partition, \"offset\", state)
         SELECT $1, t.revid, $2, $3, t.o, t.state
         FROM unnest($4::bigint[], $5::bigint[], $6::bytea[]) AS t(revid, o, state)
         ON CONFLICT (tenant, revid) DO NOTHING",
        &[&tenant, &entity_id, &partition, &revids, &offsets, &texts],
    )
    .await
    .map_err(|e| sql(&e))
}

/// Writes the revision of a page's move, for [`crate::pages`]: a move keeps the page's
/// text, and its row names the record that holds it instead of storing it again (01 §5.3;
/// 0006 A78). What that record then loses, or has hidden, the move does too. The row
/// before it names the record itself where it is a move's. A page with no row before the
/// move gets none.
///
/// # Errors
///
/// The database's.
pub(crate) async fn put_moved(
    cx: &PgCx,
    tenant: &str,
    entity_id: &str,
    partition: i64,
    (revid, offset): (i64, i64),
) -> Result<u64, String> {
    cx.execute(
        "INSERT INTO view.entity_revision (tenant, revid, entity_id, partition, \"offset\", text_offset)
         SELECT $1, $2, $3, $4, $5, COALESCE(r.text_offset, r.\"offset\")
         FROM view.entity_revision r
         WHERE r.tenant = $1 AND r.entity_id = $3 AND r.partition = $4 AND r.\"offset\" < $5
         ORDER BY r.\"offset\" DESC LIMIT 1
         ON CONFLICT (tenant, revid) DO NOTHING",
        &[&tenant, &revid, &entity_id, &partition, &offset],
    )
    .await
    .map_err(|e| sql(&e))
}

/// Forgets the text one record wrote, when an erasure takes it: the row stays, with no
/// state, as a rebuild writes it from the erased record ([`put_texts`]), and every move
/// that kept the text names this row.
///
/// # Errors
///
/// The database's.
pub(crate) async fn forget_at(cx: &PgCx, partition: i64, offset: i64) -> Result<u64, String> {
    cx.execute(
        "UPDATE view.entity_revision SET state = NULL
         WHERE partition = $1 AND \"offset\" = $2 AND state IS NOT NULL",
        &[&partition, &offset],
    )
    .await
    .map_err(|e| sql(&e))
}

/// Where the tenant's revisions with these IDs are, an entity's or a page's: for each that
/// has a row, its key, its partition and its offset. An adoption's read of what is here
/// (05 §7.3); it answers no principal.
///
/// # Errors
///
/// The database's.
pub async fn places_of<C: scatter_log_postgres::PgClient>(
    client: &C,
    tenant: &str,
    revids: &[i64],
) -> Result<Vec<(i64, String, i64, i64)>, tokio_postgres::Error> {
    Ok(client
        .query(
            "SELECT revid, entity_id, partition, \"offset\" FROM view.entity_revision
             WHERE tenant = $1 AND revid = ANY($2)",
            &[&tenant, &revids],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
        .collect())
}

/// Deletes the states a partition's records wrote for a tenant, for a reset of the page
/// projection.
///
/// # Errors
///
/// The database's.
pub(crate) async fn forget_partition(
    cx: &PgCx,
    tenant: &str,
    partition: i64,
) -> Result<u64, String> {
    cx.execute(
        "DELETE FROM view.entity_revision e WHERE e.tenant = $1 AND e.partition = $2",
        &[&tenant, &partition],
    )
    .await
    .map_err(|e| sql(&e))
}

/// Deletes every state kept under one ID, a page's or an entity's.
///
/// # Errors
///
/// The database's.
pub(crate) async fn forget_entity(cx: &PgCx, tenant: &str, entity_id: &str) -> Result<u64, String> {
    cx.execute(
        "DELETE FROM view.entity_revision WHERE tenant = $1 AND entity_id = $2",
        &[&tenant, &entity_id],
    )
    .await
    .map_err(|e| sql(&e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stored_form_round_trips() {
        let mut s = LocalState::new();
        let op: scatter_wikibase_changeset::Operation = serde_json::from_value(serde_json::json!({
            "op": "add", "id": "Q6", "labels": {"fr": "Six"}
        }))
        .unwrap();
        s.apply(&op, Some(3));
        let back = decode(&encode(&s)).unwrap();
        assert_eq!(back, s);
        assert_eq!(back.offsets, vec![3]);
        assert!(decode(b"nope").is_err());
    }

    #[test]
    fn only_the_local_graph_for_now() {
        assert_eq!(delta_graph("local"), Some("local"));
        assert_eq!(delta_graph("mirror/wikidata"), None);
        assert_eq!(delta_graph("pages"), None);
    }
}
