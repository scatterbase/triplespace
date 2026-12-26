-- The export epoch per tenant, '' for every tenant (03 §9.9; 0126 A20, A25): an erasure
-- moves it in its own unit of work, and an export job's kept file is served only while
-- the epoch is the one the job read before it read anything else. So an erasure takes a
-- tenant's kept export files with it, whatever the blob store still holds of them.
-- A tenant with no row is at 0. Idempotent.

CREATE TABLE IF NOT EXISTS ops.export_epoch (
  tenant text   PRIMARY KEY,
  epoch  bigint NOT NULL DEFAULT 0
);
-- Carried: starting again from 0 would let a file kept from before an erasure pass as
-- current after a restore.
COMMENT ON TABLE ops.export_epoch IS 'backup: carried';
