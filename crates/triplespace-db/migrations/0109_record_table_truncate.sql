-- The record table of a new partition, as `0105_private_partitions` made it, with the trigger
-- that refuses a `TRUNCATE` of it, which attaching it does not give it: as
-- `scatter_log_postgres::log::create_partition` makes one (ADR 0013 §2, A140; 03 §2.4). It is
-- put on before the table is attached, so it locks nothing another session can see.
CREATE OR REPLACE FUNCTION log.create_record_table(p bigint) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
  e text;
  t text;
BEGIN
  SELECT export INTO e FROM log.partition WHERE partition = p;
  IF NOT FOUND THEN
    RAISE EXCEPTION 'partition % is not registered', p;
  END IF;
  -- `scatter_log_postgres::ids::record_table`: the partition as 16 hex digits.
  t := 'record_' || lpad(to_hex(p), 16, '0');
  IF to_regclass('log.' || t) IS NOT NULL THEN
    RAISE EXCEPTION 'the record table of partition % exists', p;
  END IF;
  EXECUTE format(
    'CREATE TABLE log.%I (LIKE log.record INCLUDING ALL) WITH (autovacuum_vacuum_scale_factor = 0.01, autovacuum_vacuum_insert_scale_factor = 0.01, autovacuum_analyze_scale_factor = 0.005, autovacuum_vacuum_cost_limit = 2000)',
    t);
  EXECUTE format('CREATE INDEX ON log.%I (key, "offset" DESC)', t);
  EXECUTE format(
    'CREATE TRIGGER append_only_truncate BEFORE TRUNCATE ON log.%I EXECUTE FUNCTION log.refuse_rewrite(''the log is not emptied'')',
    t);
  EXECUTE format('ALTER TABLE log.record ATTACH PARTITION log.%I FOR VALUES IN (%s)', t, p);
  IF e = 'private' THEN
    EXECUTE format('REVOKE ALL ON log.%I FROM ts_server, ts_notify, ts_federation, ts_verify', t);
    EXECUTE format('GRANT SELECT, INSERT ON log.%I TO ts_accounts', t);
    -- It may be vacuumed after an erasure by the role that reads no row of it (03 §1.2), as
    -- `migrate` has it for every partition: taking all from the role took this too.
    EXECUTE format('GRANT MAINTAIN ON log.%I TO ts_server', t);
  ELSE
    EXECUTE format('GRANT SELECT, INSERT ON log.%I TO ts_server, ts_accounts', t);
    EXECUTE format('GRANT SELECT ON log.%I TO ts_notify, ts_federation, ts_verify', t);
  END IF;
END $$;

-- `scatter-log-postgres/0008_partition_truncate` gave the trigger to every table there was. One
-- that a running server made since, with the function as it was, gets it here; there is mostly
-- none, and then nothing is locked. Idempotent.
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
