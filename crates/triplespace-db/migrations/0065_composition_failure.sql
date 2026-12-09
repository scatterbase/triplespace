-- A partition whose composition failed (0083 A11; 03 §6.2): a write's records are
-- composed after it commits, and a projection that cannot apply one stops there, in log
-- order, until the cause is fixed. One row per partition, for the record composition
-- stopped at: what failed, how often, and when the server's sweep tries again, backing
-- off. The sweep deletes the row once composition has passed the record. `GET /version`
-- and `triplespace worker status` report these rows.
CREATE TABLE IF NOT EXISTS ops.composition_failure (
  partition    bigint      NOT NULL PRIMARY KEY,
  projection   text        NOT NULL,
  "offset"     bigint      NOT NULL,
  error        text        NOT NULL,
  attempts     integer     NOT NULL DEFAULT 1,
  first_failed timestamptz NOT NULL DEFAULT now(),
  last_failed  timestamptz NOT NULL DEFAULT now(),
  next_attempt timestamptz NOT NULL DEFAULT now()
);
COMMENT ON TABLE ops.composition_failure IS 'backup: left';
