-- The update stream's fill, switched off by a load and done in batches (ADR 0032 A18,
-- A19; 02 §6.2; 03 §4.11).
--
-- `loading` is set while a bulk or bootstrap load runs on the tenant: no work is queued
-- for the delta consumer and it stores nothing, and the load's end clears it and queues a
-- fill. A fill is done a batch of entities at a time, each batch committed: `fill_at` is
-- the last entity ID recorded, NULL when no fill is under way, and `fill_start` the `seq`
-- at which the fill began, which becomes the stream's horizon when it ends. Idempotent.

ALTER TABLE ops.tenant_epoch ADD COLUMN IF NOT EXISTS loading boolean NOT NULL DEFAULT false;
ALTER TABLE ops.tenant_epoch ADD COLUMN IF NOT EXISTS fill_at text;
ALTER TABLE ops.tenant_epoch ADD COLUMN IF NOT EXISTS fill_start bigint;
