-- The partition registry with the instance spelt as the `view` tables spell it (03 §4.1;
-- 0018 A41). `log.partition.tenant` is NULL for an instance partition (0018 §2), and every
-- `view` table writes the instance as '': a join between the two on `tenant` found nothing
-- for instance rows and reported no error. A query that joins a `view` table to its
-- partitions joins this view with a plain `p.tenant = v.tenant`.
--
-- Read-only: the `OFFSET 0` keeps Postgres from treating it as an updatable view, so no
-- statement written against it (a tenant's rows deleted by its `tenant` column, say) can
-- reach the registry. The registry is small, so the fence costs nothing.

CREATE OR REPLACE VIEW view.partition AS
SELECT partition, coalesce(tenant, '') AS tenant, name
  FROM log.partition
OFFSET 0;
COMMENT ON VIEW view.partition IS 'log.partition with the instance tenant as the empty string';
