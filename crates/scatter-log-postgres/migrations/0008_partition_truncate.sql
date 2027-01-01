-- `TRUNCATE` of one partition's own record table is refused, as `0005_append_only` has it for
-- `log.record` (ADR 0013 §2, A140; 03 §2.4). Postgres copies a partitioned table's row
-- triggers to its partitions and its statement triggers to none, so each record table needs
-- its own. `scatter_log_postgres::log::create_partition` gives one to every table it makes;
-- here the tables already made get theirs.
--
-- No reader waits. Appends do, until the migration commits. An append locks its partition's
-- row of `log.partition` first, writes to the record table, and moves the row last, so the
-- mode here is the one that shuts out a locked row (`FOR UPDATE`) and not only a moved one:
-- the open appends then end before any record table is taken, and no new one begins. It takes
-- one lock a partition. A table that has the trigger is left alone. Idempotent.

LOCK TABLE log.partition IN EXCLUSIVE MODE;

DO $$
DECLARE
  t regclass;
BEGIN
  FOR t IN
    SELECT i.inhrelid::regclass FROM pg_inherits i
    WHERE i.inhparent = 'log.record'::regclass
      AND NOT EXISTS (SELECT 1 FROM pg_trigger g
                      WHERE g.tgrelid = i.inhrelid AND g.tgname = 'append_only_truncate')
  LOOP
    EXECUTE format(
      'CREATE TRIGGER append_only_truncate BEFORE TRUNCATE ON %s EXECUTE FUNCTION log.refuse_rewrite(''the log is not emptied'')',
      t);
  END LOOP;
END $$;
