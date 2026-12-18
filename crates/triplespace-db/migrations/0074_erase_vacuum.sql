-- The erasure worker's queue (01 §5.2; 0013 §3, A121): the tables an erasure left old row
-- versions in, each with the transaction that left them. The erasure's own transaction
-- writes the rows, so a table is queued exactly when its erasure commits; the worker
-- vacuums a table once every transaction as old as its row has ended, and deletes the row.
CREATE TABLE IF NOT EXISTS ops.erase_vacuum (
  relation text        NOT NULL,                  -- schema-qualified and quoted, as format('%I.%I') writes it
  xid      xid8        NOT NULL,                  -- the erasing transaction
  queued   timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (relation, xid)
);
COMMENT ON TABLE ops.erase_vacuum IS 'backup: left';

-- VACUUM asks for the table's owner or MAINTAIN (Postgres 17). The public API's role,
-- which the worker connects as, already updates and deletes every row of these tables.
GRANT MAINTAIN ON ALL TABLES IN SCHEMA log, view TO ts_server;
ALTER DEFAULT PRIVILEGES IN SCHEMA log, view GRANT MAINTAIN ON TABLES TO ts_server;
