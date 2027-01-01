-- Where a thing stood that an erasure took whole (09 §6.6, §9.2; 0126 A83): a page, a thread
-- or an entity. Its own rows are gone, so a restriction on its namespace, on a page above it
-- or on its type would no longer hide its records, the `erase` records about it and their
-- events from whoever could not read it. The `erase` record says in its basis what it was
-- under, and a row here holds that, by numbers and keys and never a title.
--
-- Written as the `erase` record is appended, and by a rebuild (`gone`). The records before
-- this one say nothing of it, and the rows below are what a rebuild derives of them: that
-- the thing is gone, the graph an entity was in, and that a thread was in namespace 214.
-- The namespace of any other page is in no record that is left, so its row names none and
-- nothing is guessed: its own ACL and a set hide it still, and an ACL can be set on its ID.
--
-- An erasure by offset named the record alone, and its event was shown to whoever could not
-- read what the record was about. Its event says that now, in `of`, as a revision
-- deletion's does; so does the deletion of a file's version, which has no row of its own.
--
-- What was given before is taken back where the instance still holds it, as 0100 does, for
-- each tenant that has an `erase` record in a partition it publishes: the kept exports, by
-- their epoch (0084), the answers a cache in front holds, by the tenant's tag, and L1, by
-- the cache epoch (0067). A dump on disk and a copy somebody has fetched are not reached.
--
-- In a restore this runs before the log is loaded and finds nothing: the rebuild writes the
-- rows. Idempotent: run again, it writes nothing new and takes the same back again. As for
-- every migration, no server runs.

CREATE TABLE IF NOT EXISTS view.gone (
  tenant      text     NOT NULL DEFAULT '',
  kind        smallint NOT NULL,                -- as view.activity.target_kind: 1 entity, 2 page
  id          text     NOT NULL,                -- the entity ID or the page ID
  entity_type text,                             -- an entity's type, where it is known
  namespaces  int[]    NOT NULL DEFAULT '{}',   -- a page's namespace; a thread's and its home's
  home        bigint,                           -- a thread's talk page or board
  pages       bigint[] NOT NULL DEFAULT '{}',   -- the pages it was a subpage of
  subjects    bigint[] NOT NULL DEFAULT '{}',   -- the pages whose talk page it was, or was under
  actors      text[]   NOT NULL DEFAULT '{}',   -- the users whose page it was
  encloses    bigint[] NOT NULL DEFAULT '{}',   -- the pages that were its subpages, each until it is moved
  graphs      text[]   NOT NULL DEFAULT '{}',   -- the graphs an entity was taken from
  erase_offset bigint,                          -- a page's erase record that says it, in `pages`
  enclosed    boolean  GENERATED ALWAYS AS (
                home IS NOT NULL OR pages <> '{}' OR subjects <> '{}' OR actors <> '{}'
              ) STORED,
  PRIMARY KEY (tenant, kind, id)
);

-- What is hidden with a page, a subject or a user.
CREATE INDEX IF NOT EXISTS gone_enclosed ON view.gone (tenant) WHERE enclosed;
-- What encloses a page that stands and is gone itself.
CREATE INDEX IF NOT EXISTS gone_encloses ON view.gone USING gin (encloses);

-- A page, a thread or a local entity, by the event of its erasure: 1 is an entity, 2 a page
-- or a thread, and an erasure that left the thing standing took no content.
-- A local entity has one letter: another's local records are not the graph it is in.
INSERT INTO view.gone (tenant, kind, id, namespaces, graphs)
SELECT a.tenant, a.target_kind, a.target_id,
       CASE WHEN a.target_kind = 2 AND EXISTS (
              SELECT 1 FROM log.record r
               WHERE r.partition = a.partition
                 AND r."offset" = (a.params->'offsets'->>0)::bigint
                 AND r.payload_type = 'scatter:v0/thread')
            THEN ARRAY[214] ELSE '{}'::int[] END,
       CASE WHEN a.target_kind = 1 AND a.target_id ~ '^[A-Z][0-9]+$'
            THEN ARRAY['local'] ELSE '{}'::text[] END
  FROM view.activity a
 WHERE a.kind = 'log' AND a.log_type = 'erase' AND a.log_action = 'erase'
   AND a.target_kind IN (1, 2) AND a.target_id IS NOT NULL
   AND a.params->'parts' ? 'content'
ON CONFLICT (tenant, kind, id) DO NOTHING;

-- An entity of a mirror or a source whose records a takedown erased, which has no event.
INSERT INTO view.gone AS g (tenant, kind, id, graphs)
SELECT coalesce(p.tenant, ''), 1, h.entity_id, ARRAY[p.name]
  FROM view.mirror_hold h
  JOIN log.partition p ON p.partition = h.partition
 WHERE EXISTS (SELECT 1 FROM log.record r
                WHERE r.partition = h.partition AND r.key = h.entity_id
                  AND r.erased_by IS NOT NULL)
ON CONFLICT (tenant, kind, id) DO UPDATE SET
  graphs = ARRAY(SELECT x FROM unnest(g.graphs || EXCLUDED.graphs) x GROUP BY x ORDER BY x);

-- 5 is a record, named `partition:offset`, the partition unsigned (0096). What it is about
-- is its own event's target, or for an uploaded version, which has none, its page.
UPDATE view.activity a
   SET params = coalesce(a.params, '{}') || jsonb_build_object(
                  'of', jsonb_build_object('kind', x.kind, 'id', x.id))
  FROM (SELECT e.tenant, e.partition, e."offset",
               coalesce(t.target_kind, 2) AS kind,
               coalesce(t.target_id, r.page_id::text) AS id
          FROM (SELECT e.tenant, e.partition, e."offset",
                       (CASE WHEN n.at >= 9223372036854775808 THEN n.at - 18446744073709551616
                             ELSE n.at END)::bigint AS at,
                       split_part(e.target_id, ':', 2)::bigint AS about
                  FROM view.activity e
                 CROSS JOIN LATERAL (SELECT CASE WHEN e.target_id ~ '^[0-9]+:[0-9]+$'
                                                 THEN split_part(e.target_id, ':', 1)::numeric
                                            END AS at) n
                 WHERE e.kind = 'log' AND e.target_kind = 5 AND n.at IS NOT NULL
                   AND e.log_type IN ('erase', 'delete', 'suppress')
                   AND NOT coalesce(e.params, '{}') ? 'of') e
          JOIN log.record r ON r.partition = e.at AND r."offset" = e.about
          LEFT JOIN view.activity t
            ON t.partition = e.at AND t."offset" = e.about
           AND t.target_kind IS NOT NULL AND t.target_id IS NOT NULL
         WHERE t.target_id IS NOT NULL OR r.page_id IS NOT NULL) x
 WHERE a.tenant = x.tenant AND a.partition = x.partition AND a."offset" = x."offset";

-- Each partition is asked on its own, and until its first such record.
CREATE TEMPORARY TABLE gone_shown ON COMMIT DROP AS
SELECT DISTINCT p.tenant
  FROM log.partition p
 CROSS JOIN LATERAL (SELECT 1 FROM log.record r
                      WHERE r.partition = p.partition AND r.payload_type = 'scatter:v0/erase'
                      LIMIT 1) e
 WHERE p.tenant IS NOT NULL AND p.export = 'public';

INSERT INTO ops.export_epoch (tenant, epoch)
SELECT tenant, 1 FROM gone_shown
ON CONFLICT (tenant) DO UPDATE SET epoch = ops.export_epoch.epoch + 1;

INSERT INTO ops.purge (tenant, tag, reason)
SELECT tenant, 'tenant:' || tenant, 'erase' FROM gone_shown;

UPDATE ops.cache_epoch SET epoch = epoch + 1
 WHERE EXISTS (SELECT 1 FROM gone_shown);
