-- The update streams an earlier restore left off (ADR 0103 A25; 0032 A29; 03 §4.11).
--
-- A restore marked every stream that was on to be filled again, and queued no fill, so such
-- a stream was not served until its setting was turned off and on. Each stream that is on,
-- not filled, and has neither a load under way nor a fill queued is given its fill, which
-- begins a new epoch of it. A fill queued for a stream that is filled does nothing.
-- Idempotent.

INSERT INTO ops.projection_work (projection, tenant, partition, "offset", key)
SELECT 'rdf_delta', e.tenant, 0, 0, '0:*'
  FROM ops.tenant_epoch e
 WHERE e.enabled AND NOT e.filled AND NOT e.loading
   AND NOT EXISTS (SELECT 1 FROM ops.projection_work w
                    WHERE w.projection = 'rdf_delta' AND w.tenant = e.tenant AND w.key = '0:*');
