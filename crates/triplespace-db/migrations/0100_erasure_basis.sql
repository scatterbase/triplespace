-- Why something was erased, the reason class and the authority of an `erase` record, is given
-- to a holder of `ts-viewerasures` alone (09 §6.6; 0006 A80; 0016 A58). A record written
-- before that has them in its content, and was published whole: by its route, in a `records`
-- export, in a dump's bundle and in the bundle of `triplespace export`. The log is left as it
-- is, and what is given of such a record is decided as it is read. This takes back what the
-- instance keeps of what it gave before, for each tenant that has an `erase` record in a
-- partition it publishes, and does nothing where none has:
--
-- - the export epoch moves, so a kept export file is served to nobody and its bytes are
--   deleted (0084);
-- - the tenant's tag is purged, which every answer with one of its records carries;
-- - the cache epoch moves, so nothing kept in L1 before is asked for (0067).
--
-- It does not reach a dump on disk. A dump is withdrawn by what the log holds that the dump
-- did not see (09 §9.7), and here there is nothing new in the log. So a dump written before
-- is served, with the bundle in it, until enough newer ones have pushed it out
-- (`dumps.keep`) or the operator deletes its directory. Nor does it reach a copy somebody
-- has fetched, of an answer, an export, a dump or a bundle: none can be called back.
--
-- It also gives the activity row of an erased record of a thread the thread it is about,
-- which its header still names and the row did not. A page's has it. With it, a restriction
-- of the thread itself withholds the record from an answer, a feed and an export, erased or
-- not. A deletion or suppression event of a revision names the record, and in `of` what
-- that record is about; one that a rebuild wrote after the thread was erased lacks it, and
-- is given it too. The purge above covers what was answered without.
--
-- In a restore this runs before the log is loaded and finds nothing: the restore moves the
-- export epoch itself, and its rebuild writes the rows.
--
-- Idempotent: run again, it takes the same back again. As for every migration, no server
-- runs.

-- Each partition is asked on its own, and until its first such record.
CREATE TEMPORARY TABLE basis_shown ON COMMIT DROP AS
SELECT DISTINCT p.tenant
  FROM log.partition p
 CROSS JOIN LATERAL (SELECT 1 FROM log.record r
                      WHERE r.partition = p.partition AND r.payload_type = 'scatter:v0/erase'
                      LIMIT 1) e
 WHERE p.tenant IS NOT NULL AND p.export = 'public';

INSERT INTO ops.export_epoch (tenant, epoch)
SELECT tenant, 1 FROM basis_shown
ON CONFLICT (tenant) DO UPDATE SET epoch = ops.export_epoch.epoch + 1;

INSERT INTO ops.purge (tenant, tag, reason)
SELECT tenant, 'tenant:' || tenant, 'erase' FROM basis_shown;

UPDATE ops.cache_epoch SET epoch = epoch + 1
 WHERE EXISTS (SELECT 1 FROM basis_shown);

-- 2 is a page, which a thread is (03 §4.6).
UPDATE view.activity a
   SET target_kind = 2, target_id = r.page_id::text
  FROM log.record r
 WHERE a.kind = 'erased'
   AND a.target_kind IS NULL
   AND r.partition = a.partition
   AND r."offset" = a."offset"
   AND r.payload_type = 'scatter:v0/thread'
   AND r.page_id IS NOT NULL;

-- 5 is a record, named `partition:offset`, the partition unsigned (0096).
UPDATE view.activity a
   SET params = coalesce(a.params, '{}') || jsonb_build_object(
                  'of', jsonb_build_object('kind', t.target_kind, 'id', t.target_id))
  FROM (SELECT e.tenant, e.partition, e."offset",
               split_part(e.target_id, ':', 1)::numeric AS at,
               split_part(e.target_id, ':', 2)::bigint AS about
          FROM view.activity e
         WHERE e.kind = 'log' AND e.target_kind = 5
           AND e.log_type IN ('delete', 'suppress')
           AND e.target_id ~ '^[0-9]+:[0-9]+$'
           AND NOT coalesce(e.params, '{}') ? 'of') e
  JOIN view.activity t
    ON t.tenant = e.tenant AND t."offset" = e.about
   AND t.partition = (CASE WHEN e.at >= 9223372036854775808 THEN e.at - 18446744073709551616
                           ELSE e.at END)::bigint
   AND t.kind = 'erased' AND t.target_kind = 2 AND t.target_id IS NOT NULL
 WHERE a.tenant = e.tenant AND a.partition = e.partition AND a."offset" = e."offset";
