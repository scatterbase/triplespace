-- The talk page of an entity that was deleted with it (09 §4.4; 0023 A35). `deletetalk` was
-- kept with the deletion of an entity (`talk`), and the read model looked for its talk page
-- among those of pages: the talk page and the threads on it stayed readable, live and after a
-- rebuild. What the record asked for holds now, as a rebuild has it: each talk page that such
-- a deletion took, and that stands or was erased, is marked as deleted.
--
-- An entity without a row, having been erased whole, is found by the page ID its records
-- keep, which its talk page is kept under. The log's index by key finds those.
--
-- A confidential restriction with `talk` had not reached the talk page of an entity either.
-- Nothing of it is stored: the read model asks the restriction itself.
--
-- Idempotent. In a restore this runs before the log is loaded and finds nothing: the rebuild
-- marks them. As for every migration, no server runs.

CREATE TEMPORARY TABLE entity_talk ON COMMIT DROP AS
SELECT k.tenant, k.page_id AS talk,
       t.read_kind = 'moderation' AND t.extra->'talk' = 'true' AS deleted
  FROM (SELECT a.tenant, substr(a.target, 12) AS id, a.read_kind, a.extra
          FROM view.acl a
         WHERE a.target LIKE 'acl:entity:%' AND a.restrictions ? 'read'
           AND (a.extra->'talk' = 'true' OR a.extra->'confidential_talk' = 'true')) t
 CROSS JOIN LATERAL (
        SELECT e.page_id FROM view.entity e
         WHERE e.tenant IN (t.tenant, '') AND e.id = t.id
         UNION
        SELECT r.page_id
          FROM log.partition p
         CROSS JOIN LATERAL (SELECT r.page_id FROM log.record r
                              WHERE r.partition = p.partition AND r.key = t.id
                                AND r.page_id IS NOT NULL
                              ORDER BY r."offset" LIMIT 1) r
         WHERE (p.tenant = t.tenant OR p.tenant IS NULL)
           AND NOT EXISTS (SELECT 1 FROM view.entity e
                            WHERE e.tenant IN (t.tenant, '') AND e.id = t.id)) s
  JOIN view.talk_page k ON k.tenant = t.tenant AND k.target_kind = 1
   AND k.target_id = s.page_id::text AND k.target_id <> k.page_id::text;
ANALYZE entity_talk;

UPDATE view.page p SET deleted = true
  FROM entity_talk t
 WHERE t.deleted AND p.tenant = t.tenant AND p.page_id = t.talk AND NOT p.deleted;

UPDATE view.gone g SET deleted = true
  FROM entity_talk t
 WHERE t.deleted AND g.tenant = t.tenant AND g.kind = 2 AND g.id = t.talk::text
   AND NOT g.deleted;

-- What was given of a thread there before this: the kept exports, what a cache in front
-- holds, L1, and the stored reports that counted its links.
INSERT INTO ops.export_epoch (tenant, epoch)
SELECT DISTINCT tenant, 1 FROM entity_talk
ON CONFLICT (tenant) DO UPDATE SET epoch = ops.export_epoch.epoch + 1;

INSERT INTO ops.purge (tenant, tag, reason)
SELECT DISTINCT tenant, 'tenant:' || tenant, 'acl' FROM entity_talk;

INSERT INTO ops.projection_work (projection, tenant, partition, "offset", key, restricts)
SELECT 'report', t.tenant, 0, 0, 'tenant', true FROM (SELECT DISTINCT tenant FROM entity_talk) t
 WHERE EXISTS (SELECT 1 FROM view.report_state s WHERE s.tenant = t.tenant)
   AND NOT EXISTS (SELECT 1 FROM ops.projection_work w
                    WHERE w.projection = 'report' AND w.tenant = t.tenant AND w.key = 'tenant'
                      AND w.restricts);

UPDATE ops.cache_epoch SET epoch = epoch + 1 WHERE EXISTS (SELECT 1 FROM entity_talk);
