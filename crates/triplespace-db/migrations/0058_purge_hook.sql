-- Where the purge hook has read to in the purge queue (03 §9.6; 0056 A30, A32): one row a
-- hook URL, so a hook configured for the first time, or pointed somewhere new, starts at
-- the queue's end and sends nothing a cache at that address never held. The row's lock is
-- what makes several server processes take turns.

CREATE TABLE IF NOT EXISTS ops.purge_hook (
  url      text        PRIMARY KEY,
  position bigint      NOT NULL,                  -- the last ops.purge.id sent and answered 2xx
  updated  timestamptz NOT NULL DEFAULT now()
);
COMMENT ON TABLE ops.purge_hook IS 'backup: left';
