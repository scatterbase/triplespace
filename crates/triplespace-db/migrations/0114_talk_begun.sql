-- Where a talk page stands that was begun by a thread an erasure has taken since (14 §1.3; 01
-- §5.3; 0126 A86). A talk page has the title its page had when the first thread there was
-- begun, and does not follow the page to another. A rebuild did not find that first thread in
-- the log once it was erased, and began the talk page with the next one: where the page had
-- been moved in between, in the talk namespace of another title, where a restriction on the
-- first no longer hid the threads that were left. An installation that was rebuilt or
-- restored since such an erasure has the talk page there, and this puts it back; one that was
-- not has it where it was, and a rebuild finds that now.
--
-- The `erase` records so far do not say which talk pages a thread's records named, so it is
-- told from the rest, as `talk_begun` does: talk pages and threads take their IDs from one
-- sequence in the order of the log, so a talk page was begun after the thread with the next
-- lower ID, and before the one with the next higher and the first record that names it
-- still. Where the page had one title at each erased record there, that is the talk page's.
-- Where it had more, nothing says which, and the talk page has none: it is held to be in
-- the talk namespace of each, as a rebuild has it (`gone::somewhere`).
--
-- What was given before is taken back as 0112 does. In a restore this runs before the log is
-- loaded and finds nothing: the rebuild writes the rows. Idempotent. As for every migration,
-- no server runs.

CREATE TEMPORARY TABLE thread_gone ON COMMIT DROP AS
SELECT g.tenant, l.partition, g.thread, r.created, e.erased
  FROM (SELECT tenant, CASE WHEN kind = 2 THEN id::bigint END AS thread FROM view.gone
         WHERE kind = 2 AND 214 = ANY(namespaces)) g
  JOIN log.partition l ON l.tenant = g.tenant AND l.name = 'pages'
 CROSS JOIN LATERAL (SELECT min(r."offset") AS created FROM log.record r
                      WHERE r.partition = l.partition AND r.key = g.thread::text
                        AND r.payload_type = 'scatter:v0/thread') r
  LEFT JOIN LATERAL (SELECT min(a."offset") AS erased FROM view.activity a
                      WHERE a.tenant = g.tenant AND a.partition = l.partition
                        AND a.target_kind = 2 AND a.target_id = g.thread::text
                        AND a.kind = 'log' AND a.log_type = 'erase' AND a.log_action = 'erase'
                        AND a.params->'parts' ? 'content') e ON true
 WHERE r.created IS NOT NULL;
CREATE UNIQUE INDEX ON thread_gone (tenant, thread);
ANALYZE thread_gone;

-- The talk pages of pages that were moved, with the first record that names each still, the
-- first records of the threads with the next lower ID and the next higher, and the page's own
-- where that is later than the lower one.
CREATE TEMPORARY TABLE talk_named ON COMMIT DROP AS
SELECT k.tenant, l.partition, k.talk, k.page, n.first,
       (SELECT coalesce(greatest(min(r."offset") FILTER (WHERE r.key = w.lower::text),
                                 min(r."offset") FILTER (WHERE r.key = k.page::text)), 0)
          FROM log.record r
         WHERE r.partition = l.partition AND r.key IN (w.lower::text, k.page::text)) AS after,
       (SELECT min(r."offset") FROM log.record r
         WHERE r.partition = l.partition AND r.key = w.higher::text
           AND r.payload_type = 'scatter:v0/thread') AS before
  FROM (SELECT tenant, page_id AS talk, CASE WHEN target_kind = 1 THEN target_id::bigint END AS page
          FROM view.talk_page
         WHERE target_kind = 1 AND target_id <> page_id::text
           AND tenant IN (SELECT tenant FROM thread_gone)) k
  JOIN log.partition l ON l.tenant = k.tenant AND l.name = 'pages'
  JOIN view.page p ON p.tenant = k.tenant AND p.page_id = k.page AND NOT p.reserved
 CROSS JOIN LATERAL (
        SELECT min(a."offset") AS first
          FROM view.talk_page_thread t
          JOIN view.activity a ON a.tenant = t.tenant AND a.partition = l.partition
           AND a.target_kind = 2 AND a.target_id = t.thread_id::text
         WHERE t.tenant = k.tenant AND t.talk_page_id = k.talk
           AND a.log_action IN ('create', 'move', 'attach')
           AND (a.params->'talk' = to_jsonb(k.talk) OR a.params->'also_talk' @> to_jsonb(k.talk))) n
 CROSS JOIN LATERAL (
        SELECT (SELECT max(x) FROM (SELECT (SELECT max(page_id) FROM view.thread
                                             WHERE tenant = k.tenant AND page_id < k.talk) AS x
                                    UNION ALL
                                    SELECT max(thread) FROM thread_gone
                                     WHERE tenant = k.tenant AND thread < k.talk) a) AS lower,
               (SELECT min(x) FROM (SELECT (SELECT min(page_id) FROM view.thread
                                             WHERE tenant = k.tenant AND page_id > k.talk) AS x
                                    UNION ALL
                                    SELECT min(thread) FROM thread_gone
                                     WHERE tenant = k.tenant AND thread > k.talk) b) AS higher) w
 WHERE n.first IS NOT NULL
   AND EXISTS (SELECT 1 FROM view.activity m
                WHERE m.tenant = k.tenant AND m.partition = l.partition AND m.target_kind = 2
                  AND m.target_id = k.page::text AND m.kind = 'edit' AND m.log_type = 'move');

-- The records that can have begun each: those of erased threads, and the first record that
-- names the talk page still, where that is not too late. If it is not, and none of those
-- threads was erased after it, that record began the talk page: one that had begun it earlier
-- would have had to be there until then.
CREATE TEMPORARY TABLE talk_by ON COMMIT DROP AS
SELECT n.tenant, n.partition, n.talk, n.page, r."offset", g.erased
  FROM talk_named n
  JOIN log.record r ON r.partition = n.partition AND r.payload_type = 'scatter:v0/thread'
   AND r."offset" >= n.after AND r."offset" < least(n.first, n.before)
   AND r.erased & 1 = 1 AND r.logid IS NOT NULL
  JOIN thread_gone g ON g.tenant = n.tenant AND g.thread = r.page_id
 WHERE n.first > n.after;

DELETE FROM talk_by b USING talk_named n
 WHERE n.tenant = b.tenant AND n.talk = b.talk AND (n.before IS NULL OR n.first < n.before)
   AND NOT EXISTS (SELECT 1 FROM talk_by o
                    WHERE o.tenant = b.tenant AND o.talk = b.talk
                      AND coalesce(o.erased > n.first, true));

INSERT INTO talk_by
SELECT n.tenant, n.partition, n.talk, n.page, n.first, NULL FROM talk_named n
 WHERE (n.before IS NULL OR n.first < n.before)
   AND EXISTS (SELECT 1 FROM talk_by b WHERE b.tenant = n.tenant AND b.talk = n.talk);

-- What the page was called at each: what its next move took it from, or what it is called. The
-- title in the event has the namespace's name before it.
CREATE TEMPORARY TABLE talk_place ON COMMIT DROP AS
SELECT b.tenant, b.talk, b.page, x.ns + 1 AS ns, x.title
  FROM talk_by b
  JOIN view.page p ON p.tenant = b.tenant AND p.page_id = b.page
  LEFT JOIN LATERAL (
        SELECT (a.params->>'ts-from-ns')::int AS ns, a.params->>'ts-from-title' AS title
          FROM view.activity a
         WHERE a.tenant = b.tenant AND a.partition = b.partition AND a.target_kind = 2
           AND a.target_id = b.page::text AND a.kind = 'edit' AND a.log_type = 'move'
           AND a.params ? 'ts-from-ns' AND a."offset" > b."offset"
         ORDER BY a."offset" LIMIT 1) m ON true
 CROSS JOIN LATERAL (
        SELECT coalesce(m.ns, p.ns) AS ns,
               CASE WHEN m.ns IS NULL THEN p.title WHEN m.ns = 0 THEN m.title
                    ELSE substr(m.title, strpos(m.title, ':') + 1) END AS title) x
 WHERE x.ns >= 0 AND x.ns % 2 = 0
 GROUP BY b.tenant, b.talk, b.page, x.ns, x.title;

CREATE TEMPORARY TABLE talk_moved (tenant text, talk bigint, PRIMARY KEY (tenant, talk))
  ON COMMIT DROP;

-- The users whose page a title in User talk is under.
CREATE FUNCTION pg_temp.users_at(t text, n integer, title text) RETURNS text[] LANGUAGE sql AS $$
  SELECT ARRAY(SELECT a.actor_key FROM view.actor a
                WHERE a.tenant = t AND n = 3 AND a.name = split_part(title, '/', 1)
                  AND (a.local OR NOT EXISTS (SELECT 1 FROM view.actor o
                                               WHERE o.tenant = t AND o.name = a.name AND o.local))
                ORDER BY 1)
$$;

-- Whether a talk page is deleted, by its own ACL or by its page's where that took it.
CREATE FUNCTION pg_temp.talk_deleted(t text, k bigint) RETURNS boolean LANGUAGE sql AS $$
  SELECT EXISTS (SELECT 1 FROM view.acl a
                  WHERE a.tenant = t AND a.restrictions ? 'read' AND a.read_kind = 'moderation'
                    AND (a.target = 'acl:page:' || k
                         OR a.extra->'talk' = 'true'
                            AND a.target = (SELECT 'acl:page:' || p.target_id FROM view.talk_page p
                                             WHERE p.tenant = t AND p.page_id = k
                                               AND p.target_kind = 1)))
$$;

-- When a page was deleted, by either ACL. NULL for one that is not.
CREATE FUNCTION pg_temp.deleted_at(t text, k bigint) RETURNS bigint LANGUAGE sql AS $$
  SELECT min(r.appended_at)
    FROM view.acl a
    JOIN log.partition l ON l.tenant = t AND l.name = 'log'
    JOIN log.record r ON r.partition = l.partition AND r."offset" = a."offset"
   WHERE a.tenant = t AND a.restrictions ? 'read' AND a.read_kind = 'moderation'
     AND (a.target = 'acl:page:' || k
          OR a.extra->'talk' = 'true'
             AND a.target = (SELECT 'acl:page:' || p.target_id FROM view.talk_page p
                              WHERE p.tenant = t AND p.page_id = k AND p.target_kind = 1))
$$;

-- When a talk page was begun: by the first record that can have. Those of one that is not in
-- `talk_by`, since its title does not depend on it, are found by the same rule.
CREATE FUNCTION pg_temp.begun_at(t text, k bigint) RETURNS bigint LANGUAGE sql AS $$
  WITH named AS MATERIALIZED (
    SELECT l.partition, n.first,
           (SELECT coalesce(min(o."offset"), 0) FROM log.record o
             WHERE o.partition = l.partition AND o.payload_type = 'scatter:v0/thread'
               AND o.key = (SELECT max(x)::text
                              FROM (SELECT max(page_id) AS x FROM view.thread
                                     WHERE tenant = t AND page_id < k
                                    UNION ALL
                                    SELECT max(thread) FROM thread_gone
                                     WHERE tenant = t AND thread < k) y)) AS after,
           (SELECT min(o."offset") FROM log.record o
             WHERE o.partition = l.partition AND o.payload_type = 'scatter:v0/thread'
               AND o.key = (SELECT min(x)::text
                              FROM (SELECT min(page_id) AS x FROM view.thread
                                     WHERE tenant = t AND page_id > k
                                    UNION ALL
                                    SELECT min(thread) FROM thread_gone
                                     WHERE tenant = t AND thread > k) y)) AS before
      FROM log.partition l
     CROSS JOIN LATERAL (
            SELECT min(a."offset") AS first
              FROM view.talk_page_thread h
              JOIN view.activity a ON a.tenant = t AND a.partition = l.partition
               AND a.target_kind = 2 AND a.target_id = h.thread_id::text
             WHERE h.tenant = t AND h.talk_page_id = k
               AND a.log_action IN ('create', 'move', 'attach')
               AND (a.params->'talk' = to_jsonb(k) OR a.params->'also_talk' @> to_jsonb(k))) n
     WHERE l.tenant = t AND l.name = 'pages'
  ), erased AS MATERIALIZED (
    SELECT r.appended_at,
           n.first >= n.before OR coalesce(g.erased > n.first, true) AS held
      FROM named n
      JOIN log.record r ON r.partition = n.partition AND r.payload_type = 'scatter:v0/thread'
       AND r."offset" >= n.after AND r."offset" < least(n.first, n.before)
       AND r.erased & 1 = 1 AND r.logid IS NOT NULL
      JOIN thread_gone g ON g.tenant = t AND g.thread = r.page_id
     WHERE n.first > n.after
  )
  SELECT coalesce(
    (SELECT min(r.appended_at) FROM talk_by b
       JOIN log.record r ON r.partition = b.partition AND r."offset" = b."offset"
      WHERE b.tenant = t AND b.talk = k),
    (SELECT min(e.appended_at) FROM erased e WHERE EXISTS (SELECT 1 FROM erased h WHERE h.held)),
    (SELECT r.appended_at FROM named n
       JOIN log.record r ON r.partition = n.partition AND r."offset" = n.first))
$$;

-- The page that had a title when a talk page was begun there: one that has it still, which
-- may have been deleted since.
CREATE FUNCTION pg_temp.title_holder(t text, k bigint, n integer, called text)
RETURNS bigint LANGUAGE sql AS $$
  SELECT p.page_id FROM view.page p
   WHERE p.tenant = t AND p.ns = n AND p.title = called AND p.page_id <> k
     AND (NOT p.deleted OR pg_temp.deleted_at(t, p.page_id) > pg_temp.begun_at(t, k))
   ORDER BY p.deleted, p.page_id LIMIT 1
$$;

-- Gives a talk page a title that no other page has.
CREATE FUNCTION pg_temp.give_title(t text, k bigint, n integer, called text)
RETURNS void LANGUAGE plpgsql AS $$
BEGIN
  INSERT INTO view.page (tenant, page_id, ns, title, content_model, latest_offset, latest_revid,
                         latest_at, revisions, reserved, deleted)
  SELECT t, k, n, called, 'triplespace-talk', l.latest_offset, l.latest_revid, l.latest_at, 0,
         false, pg_temp.talk_deleted(t, k)
    FROM view.talk_page_thread l WHERE l.tenant = t AND l.talk_page_id = k
   ORDER BY l.latest_offset DESC LIMIT 1;
  DELETE FROM view.gone g WHERE g.tenant = t AND g.kind = 2 AND g.id = k::text;
  INSERT INTO talk_moved VALUES (t, k) ON CONFLICT DO NOTHING;
END $$;

-- Takes the title of a talk page away.
CREATE FUNCTION pg_temp.take_title(t text, k bigint) RETURNS void LANGUAGE plpgsql AS $$
BEGIN
  DELETE FROM view.page p WHERE p.tenant = t AND p.page_id = k;
  UPDATE view.redirect r SET target_page_id = NULL WHERE r.tenant = t AND r.target_page_id = k;
  INSERT INTO talk_moved VALUES (t, k) ON CONFLICT DO NOTHING;
END $$;

-- Writes that a talk page waits for a title that another page has. Where that is a user's talk
-- page, the title was that user's, who may have another name now. What is above it is written
-- below.
CREATE FUNCTION pg_temp.wait_title(t text, k bigint, n integer, called text, holder bigint)
RETURNS void LANGUAGE sql AS $$
  INSERT INTO view.gone (tenant, kind, id, namespaces, subjects, actors, deleted, waits)
  SELECT t, 2, k::text, ARRAY[n],
         CASE WHEN p.target_kind = 1 THEN ARRAY[p.target_id::bigint] ELSE '{}' END,
         ARRAY(SELECT x FROM unnest(pg_temp.users_at(t, n, called)
                                    || CASE WHEN p.target_kind = 2 THEN ARRAY[p.target_id] END
                                    || ARRAY(SELECT h.target_id FROM view.talk_page h
                                              WHERE h.tenant = t AND h.page_id = holder
                                                AND h.target_kind = 2)) x
                GROUP BY x ORDER BY x),
         pg_temp.talk_deleted(t, k), holder
    FROM view.talk_page p WHERE p.tenant = t AND p.page_id = k;
$$;

DO $$
DECLARE
  t record;
  had record;
  holder record;
  next bigint;
  titled boolean;
BEGIN
  FOR t IN
    SELECT x.tenant, x.talk, x.page, count(*) AS places, min(x.ns) AS ns, min(x.title) AS title,
           array_agg(DISTINCT x.ns) AS namespaces
      FROM talk_place x GROUP BY x.tenant, x.talk, x.page ORDER BY x.tenant, x.talk
  LOOP
    SELECT p.ns, p.title INTO had FROM view.page p
     WHERE p.tenant = t.tenant AND p.page_id = t.talk AND NOT p.reserved;
    titled := FOUND;
    CONTINUE WHEN t.places = 1 AND titled AND had.ns = t.ns AND had.title = t.title;
    CONTINUE WHEN NOT titled AND EXISTS (
      SELECT 1 FROM view.gone g LEFT JOIN view.page p ON p.tenant = g.tenant AND p.page_id = g.waits
       WHERE g.tenant = t.tenant AND g.kind = 2 AND g.id = t.talk::text
         AND (t.places = 1 AND p.ns = t.ns AND p.title = t.title
                 AND NOT (p.page_id > t.talk
                          AND (p.reserved OR p.content_model = 'triplespace-talk'))
              OR t.places > 1 AND g.waits IS NULL));
    -- The title it has now goes to the first that waits for it, and the others wait for that.
    IF titled THEN
      PERFORM pg_temp.take_title(t.tenant, t.talk);
      SELECT min(CASE WHEN g.kind = 2 THEN g.id::bigint END) INTO next FROM view.gone g
       WHERE g.tenant = t.tenant AND g.waits = t.talk;
      IF next IS NOT NULL THEN
        PERFORM pg_temp.give_title(t.tenant, next, had.ns, had.title);
        UPDATE view.gone g SET waits = next WHERE g.tenant = t.tenant AND g.waits = t.talk;
      END IF;
    END IF;
    DELETE FROM view.gone g WHERE g.tenant = t.tenant AND g.kind = 2 AND g.id = t.talk::text;
    IF t.places > 1 THEN
      INSERT INTO view.gone (tenant, kind, id, namespaces, subjects, actors, deleted)
      SELECT t.tenant, 2, t.talk::text, t.namespaces, ARRAY[t.page],
             ARRAY(SELECT DISTINCT u FROM talk_place x
                    CROSS JOIN LATERAL unnest(pg_temp.users_at(x.tenant, x.ns, x.title)) u
                    WHERE x.tenant = t.tenant AND x.talk = t.talk ORDER BY u),
             pg_temp.talk_deleted(t.tenant, t.talk);
      INSERT INTO talk_moved VALUES (t.tenant, t.talk) ON CONFLICT DO NOTHING;
      CONTINUE;
    END IF;
    SELECT p.page_id, p.reserved AND p.page_id > t.talk AS reserved,
           p.content_model = 'triplespace-talk' AND NOT p.reserved
           AND p.page_id > t.talk AS later INTO holder
      FROM view.page p
     WHERE p.tenant = t.tenant
       AND p.page_id = pg_temp.title_holder(t.tenant, t.talk, t.ns, t.title);
    -- A talk page that was begun later has to wait for it, unless it was deleted by then:
    -- both have the title. So it was where the title was reserved later.
    IF NOT FOUND
       OR pg_temp.talk_deleted(t.tenant, t.talk)
          AND (holder.reserved
               OR holder.later AND pg_temp.deleted_at(t.tenant, t.talk)
                                   <= pg_temp.begun_at(t.tenant, holder.page_id)) THEN
      PERFORM pg_temp.give_title(t.tenant, t.talk, t.ns, t.title);
    ELSIF holder.later THEN
      PERFORM pg_temp.take_title(t.tenant, holder.page_id);
      PERFORM pg_temp.give_title(t.tenant, t.talk, t.ns, t.title);
      UPDATE view.gone g SET waits = t.talk WHERE g.tenant = t.tenant AND g.waits = holder.page_id;
      PERFORM pg_temp.wait_title(t.tenant, holder.page_id, t.ns, t.title, t.talk);
    ELSE
      PERFORM pg_temp.wait_title(t.tenant, t.talk, t.ns, t.title, holder.page_id);
      INSERT INTO talk_moved VALUES (t.tenant, t.talk) ON CONFLICT DO NOTHING;
    END IF;
  END LOOP;
END $$;

-- A title that is reserved, which a talk page had that was not there.
INSERT INTO view.page (tenant, page_id, ns, title, content_model, reserved, random)
SELECT r.tenant, r.page, r.ns, r.title, '', true,
       (('x' || substr(md5(r.tenant || ':' || r.page::text), 1, 13))::bit(52)::bigint)::double precision / 4503599627370496.0
  FROM (SELECT a.tenant, substr(a.target, 10)::bigint AS page,
               (a.extra->'reserved'->>'namespace')::int AS ns, a.extra->'reserved'->>'title' AS title
          FROM view.acl a
         WHERE a.tenant IN (SELECT tenant FROM talk_moved) AND a.target ~ '^acl:page:[0-9]+$'
           AND a.extra ? 'reserved') r
  JOIN log.partition l ON l.tenant = r.tenant AND l.name = 'pages'
 WHERE NOT EXISTS (SELECT 1 FROM log.record x WHERE x.partition = l.partition AND x.key = r.page::text)
   AND NOT EXISTS (SELECT 1 FROM view.page p
                    WHERE p.tenant = r.tenant AND (p.page_id = r.page
                          OR p.ns = r.ns AND p.title = r.title AND NOT p.deleted))
ON CONFLICT DO NOTHING;

-- What is above one that waits for a title in a namespace that has subpages, Query talk and
-- Scope talk (125, 313): the talk pages that stand above that title now, and those of which it
-- is not known where they are, for the ones that stood above it.
UPDATE view.gone g
   SET pages = x.pages,
       subjects = ARRAY(SELECT s FROM unnest(g.subjects) s
                         WHERE s NOT IN (SELECT k.target_id::bigint FROM view.talk_page k
                                          WHERE k.tenant = g.tenant AND k.target_kind = 1
                                            AND k.page_id = ANY(g.pages) AND k.page_id <> ALL(x.pages)
                                            AND k.target_id <> x.own)
                        UNION
                        SELECT k.target_id::bigint FROM view.talk_page k
                         WHERE k.tenant = g.tenant AND k.target_kind = 1
                           AND k.page_id = ANY(x.pages) ORDER BY 1)
  FROM (SELECT w.tenant, w.id, k.target_id AS own,
               ARRAY(SELECT i FROM unnest(w.pages) i
                      WHERE NOT EXISTS (SELECT 1 FROM view.page p
                                         WHERE p.tenant = w.tenant AND p.page_id = i)
                        AND NOT EXISTS (SELECT 1 FROM talk_moved m
                                         WHERE m.tenant = w.tenant AND m.talk = i)
                     UNION
                     SELECT p.page_id FROM view.page p
                      WHERE p.tenant = w.tenant AND p.ns = h.ns AND starts_with(h.title, p.title || '/')
                     UNION
                     SELECT CASE WHEN o.kind = 2 THEN o.id::bigint END FROM view.gone o
                      WHERE o.tenant = w.tenant AND o.kind = 2 AND h.ns = ANY(o.namespaces)
                        AND o.erase_offset IS NULL AND o.waits IS NULL AND o.home IS NULL
                        AND h.title LIKE '_%/%'
                      ORDER BY 1) AS pages
          FROM view.gone w
          JOIN view.page h ON h.tenant = w.tenant AND h.page_id = w.waits AND h.ns IN (125, 313)
          JOIN view.talk_page k ON k.tenant = w.tenant
           AND k.page_id = CASE WHEN w.kind = 2 THEN w.id::bigint END
         WHERE w.tenant IN (SELECT tenant FROM talk_moved)) x
 WHERE g.tenant = x.tenant AND g.kind = 2 AND g.id = x.id AND g.pages <> x.pages;

-- A talk page that went with the last thread on it is deleted by its own ACL alone: no record
-- says any more which page it was about. Nothing is on it that this could show.
UPDATE view.gone g SET deleted = false
 WHERE g.kind = 2 AND g.deleted AND g.erase_offset IS NOT NULL AND NOT 214 = ANY(g.namespaces)
   AND NOT EXISTS (SELECT 1 FROM view.talk_page k
                    WHERE k.tenant = g.tenant
                      AND k.page_id = CASE WHEN g.kind = 2 THEN g.id::bigint END)
   AND NOT EXISTS (SELECT 1 FROM view.acl a
                    WHERE a.tenant = g.tenant AND a.target = 'acl:page:' || g.id
                      AND a.restrictions ? 'read' AND a.read_kind = 'moderation');

-- What was given of a thread there before this: the kept exports, what a cache in front
-- holds, L1, and the stored reports that counted its links.
INSERT INTO ops.export_epoch (tenant, epoch)
SELECT DISTINCT tenant, 1 FROM talk_moved
ON CONFLICT (tenant) DO UPDATE SET epoch = ops.export_epoch.epoch + 1;

INSERT INTO ops.purge (tenant, tag, reason)
SELECT DISTINCT tenant, 'tenant:' || tenant, 'erase' FROM talk_moved;

INSERT INTO ops.projection_work (projection, tenant, partition, "offset", key, restricts)
SELECT 'report', t.tenant, 0, 0, 'tenant', true FROM (SELECT DISTINCT tenant FROM talk_moved) t
 WHERE EXISTS (SELECT 1 FROM view.report_state s WHERE s.tenant = t.tenant)
   AND NOT EXISTS (SELECT 1 FROM ops.projection_work w
                    WHERE w.projection = 'report' AND w.tenant = t.tenant AND w.key = 'tenant'
                      AND w.restricts);

UPDATE ops.cache_epoch SET epoch = epoch + 1
 WHERE EXISTS (SELECT 1 FROM talk_moved);

DROP FUNCTION pg_temp.users_at(text, integer, text), pg_temp.talk_deleted(text, bigint),
  pg_temp.deleted_at(text, bigint), pg_temp.begun_at(text, bigint),
  pg_temp.title_holder(text, bigint, integer, text),
  pg_temp.give_title(text, bigint, integer, text), pg_temp.take_title(text, bigint),
  pg_temp.wait_title(text, bigint, integer, text, bigint);
