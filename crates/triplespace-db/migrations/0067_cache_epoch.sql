-- The cache epoch (03 §9.4; 0119 §6): an instance-wide counter that every projection
-- rebuild bumps, written at the front of every L1 key, so a key written before a rebuild
-- never matches a body after it. One row. Idempotent.

CREATE TABLE IF NOT EXISTS ops.cache_epoch (
  id    boolean PRIMARY KEY DEFAULT true CHECK (id),
  epoch bigint  NOT NULL DEFAULT 0
);
INSERT INTO ops.cache_epoch (id, epoch) VALUES (true, 0) ON CONFLICT (id) DO NOTHING;
COMMENT ON TABLE ops.cache_epoch IS 'backup: carried';
