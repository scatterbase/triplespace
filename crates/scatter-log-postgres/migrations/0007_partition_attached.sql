-- A partition is made while others read the log and append to it (ADR 0013 §2, A138; 03
-- §2.1): its record table is made on its own and attached to `log.record`, which locks out
-- no reader and no writer. The foreign key of a record's partition would: attaching a table
-- gives it the parent's, and Postgres then keeps every append from `log.partition` until the
-- creating transaction ends, and waits for every one that is open. What the key said holds
-- without it. A record goes to its partition's own table and to no other, a table is made
-- only for a partition with a row, and the row stays while the table is there
-- (`0005_append_only`). An append checks one key less.
--
-- Dropping it locks both tables until the migration commits: stop the server and its workers
-- first. Idempotent.

ALTER TABLE log.record DROP CONSTRAINT IF EXISTS record_partition_fkey;
