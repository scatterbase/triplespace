-- The keys of a mirror partition that are held (01 §5.4; 0006 A66): an operator's takedown
-- erased the entity's records there, and no sync writes the key until it is released.
-- A row is a `hold` operation's; the same operation with `release` removes it.
CREATE TABLE IF NOT EXISTS view.mirror_hold (
  partition bigint NOT NULL,
  entity_id text NOT NULL,
  "offset" bigint NOT NULL,          -- the `hold` record
  held_at timestamptz NOT NULL,
  PRIMARY KEY (partition, entity_id)
);
