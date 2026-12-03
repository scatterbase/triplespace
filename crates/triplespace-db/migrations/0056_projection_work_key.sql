-- A key's queued work, found together (03 §6.2; 0116 A5): the worker that claims an item
-- claims every other waiting item for the same key with it and applies the key once, so
-- an entity queued by each of many sources is composed once.

CREATE INDEX IF NOT EXISTS projection_work_key
  ON ops.projection_work (projection, tenant, key);
