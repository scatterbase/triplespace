-- A new wiki may be given the slug of an erased one where its request declares a new use of
-- the address (08 §1.1; 0111 A6), and waits until the erased wiki's files are gone, since its
-- own go to the same scope of the blob store. What it waits for is a row of `ops.blob_delete`
-- that stands for the whole scope: its `sha256` is empty. An erasure adds it where the wiki
-- may have left files, and the blob worker takes it away once the scope is empty.
--
-- A wiki erased before this left no row, and nothing in the database says whether it had
-- files. So each gets one: a running server's blob worker looks, and takes it away. A restore
-- of a backup from before this runs it again, once the log is back.
INSERT INTO ops.blob_delete (scope, sha256, reason)
SELECT code, '', 'tenant' FROM view.registry
 WHERE tenant = '' AND kind = 'tenant' AND config->>'status' = 'erased'
ON CONFLICT (scope, sha256) DO NOTHING;
