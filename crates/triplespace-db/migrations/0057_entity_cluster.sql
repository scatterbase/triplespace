-- A cluster's members, found by its number (03 §4.2; 0004 §4). Prefix search ranks each
-- candidate by the references to every member of its cluster (03 §11), and the REST label
-- lookup falls back to a member's label; both asked `view.entity` for the rows with a
-- `cluster_id`, which no index served, so each candidate read the whole table. Partial,
-- since an entity in no cluster has none and is never looked up by it.

CREATE INDEX IF NOT EXISTS entity_cluster
  ON view.entity (cluster_id, tenant) WHERE cluster_id IS NOT NULL;
