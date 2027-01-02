-- An entity of an entity source has the type its source declares (05 §6.2; 0078 A13). One
-- that was edited here had the source's name for its type (`mhc:Q1` was an `mhc`): in the
-- local graph, and in its row too where it was not mirrored or linked, so that no
-- restriction on a namespace reached it (09 §4.4). The type is now settled where the local
-- graph's state is read, so no stored state changes: what was composed from one is composed
-- again by the worker, on its first pass. A reader does not wait for it: a type with no
-- namespace is none, and the source's declaration is asked.
--
-- Idempotent: run again, it has the same composed again, to the same, and takes the same
-- back again. Where no tenant has a source it does nothing. In a restore this runs before
-- the log is loaded and finds nothing: the rebuild composes each entity from its records.
-- As for every migration, no server runs.

-- Every entity of a source that has a local record, whatever its row says: a mirrored or
-- linked one's row has the right type, while what follows from its local graph, its inverse
-- statements and its triples, was made without. A source's name holds letters, digits and
-- hyphens only (05 §6.1).
CREATE TEMPORARY TABLE source_edited ON COMMIT DROP AS
SELECT e.tenant, e.entity_id AS id
  FROM view.registry s
  JOIN view.entity_source e ON e.tenant = s.tenant AND e.graph = 'local'
   AND e.entity_id LIKE s.code || ':%'
 WHERE s.kind = 'entity-source';

-- The work the worker had given up, or failed at, on a tenant that has a source is tried
-- again: a statement about a source's property was refused for its type, and the refusal is
-- written on whatever was in the same batch.
UPDATE ops.projection_work w SET attempts = 0, last_error = NULL, failed_at = NULL
 WHERE w.last_error IS NOT NULL
   AND EXISTS (SELECT 1 FROM view.registry s
                WHERE s.tenant = w.tenant AND s.kind = 'entity-source');

-- The queue is read once: Postgres may hold it to be empty, and would read it for each.
WITH queued AS MATERIALIZED (
  SELECT w.tenant, w.key FROM ops.projection_work w WHERE w.projection = 'entity')
INSERT INTO ops.projection_work (projection, tenant, partition, "offset", key)
SELECT 'entity', n.tenant, 0, 0, n.id
  FROM source_edited n
 WHERE NOT EXISTS (SELECT 1 FROM queued w WHERE w.tenant = n.tenant AND w.key = n.id);

-- A deleted entity whose row had gone with its mirror, and came again with an edit, was not
-- marked as deleted. A search for items did not find a source's as long as it was of no type.
UPDATE view.entity e SET deleted = true
  FROM view.acl a
 WHERE a.target LIKE 'acl:entity:%' AND a.restrictions ? 'read' AND a.read_kind = 'moderation'
   AND e.tenant = a.tenant AND e.id = substr(a.target, 12) AND NOT e.deleted;

-- What a restriction on Item, Property or Lexeme did not hold back, on a tenant that has a
-- source, was given to whoever may not read it: in the exports kept, in the answers a cache
-- in front holds, in L1 and in the update stream. Each is taken back where the instance
-- still holds it, as 0092 and 0107 do. An entity that was erased whole has no row that says
-- it was there, so a tenant is asked for its source and not for what it edited. A dump on
-- disk and a copy somebody has fetched are not reached.
CREATE TEMPORARY TABLE typed_restricted ON COMMIT DROP AS
SELECT DISTINCT a.tenant FROM view.acl a
 WHERE a.target IN ('acl:namespace:120', 'acl:namespace:122', 'acl:namespace:146')
   AND a.restrictions ? 'read'
   AND EXISTS (SELECT 1 FROM view.registry s
                WHERE s.tenant = a.tenant AND s.kind = 'entity-source');

INSERT INTO ops.export_epoch (tenant, epoch)
SELECT tenant, 1 FROM typed_restricted
ON CONFLICT (tenant) DO UPDATE SET epoch = ops.export_epoch.epoch + 1;

WITH begun AS (
  UPDATE ops.tenant_epoch t
     SET filled = false, fill_at = NULL, fill_start = NULL
   WHERE t.enabled AND t.filled AND NOT t.loading
     AND EXISTS (SELECT 1 FROM typed_restricted r WHERE r.tenant = t.tenant)
  RETURNING t.tenant)
INSERT INTO ops.projection_work (projection, tenant, partition, "offset", key)
SELECT 'rdf_delta', tenant, 0, 0, '0:*' FROM begun;

INSERT INTO ops.purge (tenant, tag, reason)
SELECT tenant, 'tenant:' || tenant, 'acl' FROM typed_restricted
 UNION
SELECT tenant, 'tenant:' || tenant, 'acl' FROM source_edited;

UPDATE ops.cache_epoch SET epoch = epoch + 1
 WHERE EXISTS (SELECT 1 FROM typed_restricted) OR EXISTS (SELECT 1 FROM source_edited);
