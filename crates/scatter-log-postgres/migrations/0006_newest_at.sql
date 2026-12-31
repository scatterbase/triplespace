-- The time of a partition's newest record (ADR 0013 §2, A136, A137; 03 §2.1), in the unit
-- of `log.record.appended_at`: the latest of them, which the order of the offsets need not
-- end with in a log older than this migration, and 0 for a partition without one. An append
-- dates its records after the latest of every partition's, and moves this in the statement
-- that moves `next_offset`; the table has a row per partition, so the latest is read from
-- it, not from the records, which no index orders by time. No index here either: an update
-- of a column an index holds is written to every index of the table, and this one changes
-- with every append.
--
-- Filling it reads each partition's records once, in full. The new column locks the table
-- until the migration commits, so every append waits for that, and every read that asks for
-- a partition: stop the server and its workers first. Idempotent: a partition that has its
-- time is left alone.

ALTER TABLE log.partition ADD COLUMN IF NOT EXISTS newest_at bigint NOT NULL DEFAULT 0;

UPDATE log.partition p
   SET newest_at = coalesce((SELECT max(r.appended_at) FROM log.record r WHERE r.partition = p.partition), 0)
 WHERE p.newest_at = 0 AND p.next_offset > 0;

-- `0005_append_only`'s, with the new column: it moves forward, as `next_offset` does.
CREATE OR REPLACE TRIGGER append_only_update BEFORE UPDATE ON log.partition FOR EACH ROW
WHEN (NEW.next_offset < OLD.next_offset
   OR NEW.newest_at < OLD.newest_at
   OR (OLD.origin IS NOT NULL AND NEW.origin IS DISTINCT FROM OLD.origin)
   OR (OLD.partition, OLD.tenant, OLD.name, OLD.graph_iri, OLD.history, OLD.integrity,
       OLD.export, OLD.segment_k, OLD.hash)
        IS DISTINCT FROM
      (NEW.partition, NEW.tenant, NEW.name, NEW.graph_iri, NEW.history, NEW.integrity,
       NEW.export, NEW.segment_k, NEW.hash))
EXECUTE FUNCTION log.refuse_rewrite('a partition is fixed when it is created, and its size and its newest time only grow');

-- A process of an earlier release that was left running moves `next_offset` alone. The column
-- is then moved here, by the records it wrote, so that what this release appends is dated
-- after them as well. A writer that settled its transaction's time (`log::time`) has moved
-- the column itself, and the condition spares its appends the function.
CREATE OR REPLACE FUNCTION log.follow_newest() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  NEW.newest_at := greatest(NEW.newest_at,
    (SELECT max(r.appended_at) FROM log.record r
      WHERE r.partition = NEW.partition
        AND r."offset" >= OLD.next_offset AND r."offset" < NEW.next_offset));
  RETURN NEW;
END $$;

CREATE OR REPLACE TRIGGER newest_at_follows BEFORE UPDATE ON log.partition FOR EACH ROW
WHEN (NEW.next_offset > OLD.next_offset AND NEW.newest_at = OLD.newest_at
  AND coalesce(current_setting('scatter_log.appended_at', true), '') = '')
EXECUTE FUNCTION log.follow_newest();
