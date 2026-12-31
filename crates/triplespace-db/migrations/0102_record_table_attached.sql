-- The record table of a new partition, as `0080_append_only_grants` made it, but made on its
-- own and then attached, as `scatter_log_postgres::log::create_partition` makes one (ADR 0013
-- §2, A138; 03 §2.1): a tenant is created while others read the log and append to it.
CREATE OR REPLACE FUNCTION log.create_record_table(p bigint) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
  n text;
  t text;
BEGIN
  SELECT name INTO n FROM log.partition WHERE partition = p;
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
  EXECUTE format('ALTER TABLE log.record ATTACH PARTITION log.%I FOR VALUES IN (%s)', t, p);
  IF n = 'accounts' THEN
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

-- An erased tenant's storage, as `0043_tenant_lifecycle` dropped it, with the tables last:
-- dropping one shuts every reader and writer out of the whole log until the transaction
-- ends, and the rows of a large tenant's trees take a second a million to delete. Those rows
-- stay for as long as the partition's record table is there by its name
-- (`scatter-log-postgres/0005_append_only`), so it gives the name up first (0111 A5; 08 §6.6).
CREATE OR REPLACE FUNCTION log.drop_tenant_storage(tenant text) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
  p bigint;
  s text;
  hex text;
  gone text[] := '{}';
BEGIN
  IF tenant IS NULL OR tenant = '' OR tenant = 'instance' OR tenant !~ '^[a-z0-9_-]+$' THEN
    RAISE EXCEPTION '`%` is not a tenant', tenant;
  END IF;
  FOR p IN SELECT lp.partition FROM log.partition lp WHERE lp.tenant = drop_tenant_storage.tenant LOOP
    hex := lpad(to_hex(p), 16, '0');
    IF to_regclass('log.record_' || hex) IS NOT NULL THEN
      EXECUTE format('ALTER TABLE log.%I RENAME TO %I', 'record_' || hex, 'erased_' || hex);
      gone := gone || ('erased_' || hex);
    END IF;
    DELETE FROM log.merkle_node WHERE partition = p;
    DELETE FROM log.checkpoint WHERE partition = p;
    DELETE FROM log.segment_manifest WHERE partition = p;
    DELETE FROM log.partition WHERE partition = p;
  END LOOP;
  FOR s IN
    SELECT c.relname FROM pg_class c
    WHERE c.relkind = 'S' AND c.relnamespace = 'log'::regnamespace
      AND starts_with(c.relname, drop_tenant_storage.tenant || '.')
  LOOP
    EXECUTE format('DROP SEQUENCE IF EXISTS log.%I', s);
  END LOOP;
  FOREACH s IN ARRAY gone LOOP
    EXECUTE format('DROP TABLE log.%I', s);
  END LOOP;
END $$;
