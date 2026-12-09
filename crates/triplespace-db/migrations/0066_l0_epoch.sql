-- The tenant's L0 epoch (ADR 0014 A39; 03 §12.2): bumped by the projection that changes
-- an ACL or a set's members, in the same transaction, and read once by each request, which
-- keys the ACLs and set memberships it keeps in the process by it. Beside the visibility
-- epoch, so that a backup carries it and a restore moves it as it moves that one.
-- Idempotent.

ALTER TABLE ops.visibility_epoch
  ADD COLUMN IF NOT EXISTS l0_epoch bigint NOT NULL DEFAULT 0;
