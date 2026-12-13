-- The cache epoch starts from the clock (03 §9.4; 0119 A5): microseconds since 1970 when
-- the database is made, or when this migration first runs on one made before it. An L1
-- key names an entity's versions, and a new database draws them from 1 again, so a
-- database made afresh beside a Valkey that kept running would otherwise meet the keys
-- of the one before it. A rebuild still bumps the epoch by one. Idempotent: the epoch
-- never moves back.

UPDATE ops.cache_epoch
   SET epoch = GREATEST(epoch, (extract(epoch FROM clock_timestamp()) * 1000000)::bigint)
 WHERE epoch < 1000000000000000;
