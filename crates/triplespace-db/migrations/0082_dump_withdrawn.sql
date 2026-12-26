-- The dumps whose withdrawal has been queued for the proxy (09 §9.7; 0118 A28). A dump is
-- withdrawn by what the log holds that it did not see, which is worked out when it is
-- asked for; the server's dump worker queues the tag of each dump it finds withdrawn
-- (`dump:{tenant}:{name}`), once, and this is its record of which it has. Idempotent.

CREATE TABLE IF NOT EXISTS ops.dump_withdrawn (
  tenant text        NOT NULL,
  name   text        NOT NULL,                    -- the dump's name, as its directory is named
  queued timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant, name)
);
-- Left: without its rows each withdrawn dump's tag is queued once more, which purges
-- what is already gone.
COMMENT ON TABLE ops.dump_withdrawn IS 'backup: left';
