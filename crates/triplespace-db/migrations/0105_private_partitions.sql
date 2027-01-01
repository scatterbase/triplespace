-- Every private partition is hidden from the public roles, not the tenants' `accounts` alone
-- (ADR 0013 §4, A139; 03 §1.2). `0034_record_policies` and `log.create_record_table` knew a
-- private partition by the name `accounts`, so the instance's `logins` (ADR 0089 §2), which
-- holds the login names and the external identities, was every role's to read. A partition
-- is private where its row says so: `log.partition.export`, which is the registry's for its
-- graph and is fixed when it is created.
--
-- The subquery stays uncorrelated, so that Postgres hashes it once a query (A98). The grants
-- on the record tables that exist are given again by triplespace_db::grants::ensure, which
-- ends every run of the migrations and repeats these policies.

DROP POLICY IF EXISTS ts_public_skips_accounts ON log.record;
CREATE POLICY ts_public_skips_private ON log.record TO ts_server, ts_notify, ts_federation, ts_verify USING (partition NOT IN (SELECT p.partition FROM log.partition p WHERE p.export = 'private')) WITH CHECK (partition NOT IN (SELECT p.partition FROM log.partition p WHERE p.export = 'private'));

-- As `0102_record_table_attached` made it, but for which partitions it hides.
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
