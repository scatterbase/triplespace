-- A released hold keeps its row (09 §9.7; 0118 A25; 0013 A125): a takedown withdraws the dumps taken
-- before it, and the dump routes read when it was from here, so the row of a hold that
-- was released stays, marked, and is no longer a hold. Idempotent.
ALTER TABLE view.mirror_hold ADD COLUMN IF NOT EXISTS released boolean NOT NULL DEFAULT false;
