-- Where the talk page of a page stands that was erased whole (09 §6.6; 0126 A85). Its title
-- is the page's, so it goes with the page; the threads begun there stay. A rebuild left the
-- talk page without a row, and nothing said where it had stood: a restriction on its
-- namespace, on a talk page above it or on the user whose page it was no longer hid the
-- threads from whoever could not read them. A row of `view.gone` says it now, for each talk
-- page that has no title; the `erase` record names it, and for an older one it is derived.
--
-- `deleted` is what the page's own row said, for what the page is home to (09 §4.4), and
-- `waits` the page that has the title which one waits for that never got it.
--
-- An installation that was not rebuilt since such an erasure still has the talk page's row,
-- with the erased page's title. Its namespace is taken from it, and the row goes. One that
-- was rebuilt has only what its `erase` records say: where the page stood, for those
-- written since 0107, and for an older one nothing. Of such a talk page the place is not
-- known, and it is held to be in every namespace it can have been in (`gone::beside`). In one
-- that has subpages, Query talk and Scope talk (125, 313), none of these rows says what was
-- above it or below it, which the read model asks (`gone::unplaced`): a rebuild would not
-- know it, and a row for each that listed every talk page there would grow with both.
--
-- The talk page of an entity keeps its title, the entity's ID, and gets it back where a
-- rebuild had lost it. What was given before is taken back as 0107 does. In a restore this
-- runs before the log is loaded and finds nothing: the rebuild writes the rows. Idempotent.
-- As for every migration, no server runs.

ALTER TABLE view.gone ADD COLUMN IF NOT EXISTS deleted boolean NOT NULL DEFAULT false;
ALTER TABLE view.gone ADD COLUMN IF NOT EXISTS waits bigint;
CREATE INDEX IF NOT EXISTS gone_waits ON view.gone (tenant, waits) WHERE waits IS NOT NULL;

-- The talk pages of entities that have no title: a rebuild had lost it, or the entity's type
-- was one whose talk pages were given none (a form, a `mediainfo`, a domain). Each stands in
-- the talk namespace of the namespace its entity is in, as `acl_read::Held::talk` has it: by
-- the type its row says, where that has a namespace; else by the one its `erase` record gave
-- it or its source declares (a row that says the source's name waits for 0113); else by its
-- ID. Which entity it is, its row says; of one that is gone, its records do: in the graph a
-- takedown took it from, or else in the tenant's own graph and those of its sources, one of
-- which may have deleted it. These have no index by page and are read whole, for a tenant that
-- has such a talk page and no other. One that a shared mirror's upstream deleted is not looked
-- for, since that mirror may be all of Wikidata: a rebuild gives its talk page the title.
CREATE TEMPORARY TABLE talk_of (type text PRIMARY KEY, ns integer, keyed boolean) ON COMMIT DROP;
INSERT INTO talk_of VALUES
  ('item', 121, false), ('property', 123, false), ('lexeme', 147, false), ('form', 147, false),
  ('sense', 147, false), ('domain', 211, true), ('keyword', 213, true), ('notation', 217, true),
  ('remote', 315, true);

CREATE TEMPORARY TABLE talk_named ON COMMIT DROP AS
SELECT k.tenant, k.page_id AS talk, k.target_id::bigint AS subject, e.tenant AS owner, e.id, e.type
  FROM view.talk_page k
  LEFT JOIN view.entity e ON e.tenant IN (k.tenant, '')
   AND e.page_id = CASE WHEN k.target_kind = 1 THEN k.target_id::bigint END
 WHERE k.target_kind = 1 AND k.target_id <> k.page_id::text
   AND NOT EXISTS (SELECT 1 FROM view.page p
                    WHERE p.tenant = k.tenant AND p.page_id = k.page_id)
   AND NOT EXISTS (SELECT 1 FROM view.page p
                    WHERE p.tenant = k.tenant
                      AND p.page_id = CASE WHEN k.target_kind = 1 THEN k.target_id::bigint END)
   AND NOT EXISTS (SELECT 1 FROM view.gone g
                    WHERE g.tenant = k.tenant AND g.kind = 2 AND g.id = k.target_id);
ANALYZE talk_named;

UPDATE talk_named n SET owner = o.owner, id = o.id
  FROM (SELECT DISTINCT ON (k.tenant, k.talk) k.tenant, k.talk, g.tenant AS owner, g.id
          FROM view.gone g
          JOIN log.partition p ON coalesce(p.tenant, '') = g.tenant AND p.name = ANY(g.graphs)
         CROSS JOIN LATERAL (SELECT r.page_id FROM log.record r
                              WHERE r.partition = p.partition AND r.key = g.id
                                AND r.page_id IS NOT NULL LIMIT 1) r
          JOIN talk_named k ON k.subject = r.page_id AND g.tenant IN (k.tenant, '')
         WHERE g.kind = 1 AND k.id IS NULL
         ORDER BY k.tenant, k.talk, g.tenant DESC) o
 WHERE n.tenant = o.tenant AND n.talk = o.talk;

-- A keyed entity's key is its type and its number there (`domain#1`).
UPDATE talk_named n
   SET owner = n.tenant,
       id = CASE WHEN o.key LIKE '%#%'
                 THEN (SELECT s.keyed_type || ':' || s.key FROM view.keyed_surrogate s
                        WHERE s.tenant = '' AND s.keyed_type = split_part(o.key, '#', 1)
                          AND s.surrogate::text = split_part(o.key, '#', 2))
                 ELSE o.key END
  FROM (SELECT p.tenant, r.page_id, r.key
          FROM log.partition p
         CROSS JOIN LATERAL (SELECT r.page_id, min(r.key) AS key FROM log.record r
                              WHERE r.partition = p.partition
                                AND r.payload_type = 'scatter:v0/changeset'
                                AND r.page_id IN (SELECT k.subject FROM talk_named k
                                                   WHERE k.tenant = p.tenant AND k.id IS NULL)
                              GROUP BY r.page_id) r
         WHERE (p.name = 'local' OR p.name LIKE 'source/%')
           AND p.tenant IN (SELECT k.tenant FROM talk_named k WHERE k.id IS NULL)) o
 WHERE n.id IS NULL AND n.tenant = o.tenant AND n.subject = o.page_id;

CREATE TEMPORARY TABLE talk_entity ON COMMIT DROP AS
SELECT DISTINCT ON (n.tenant, n.talk)
       n.tenant, n.talk, n.subject,
       coalesce((SELECT o.ns FROM talk_of o WHERE o.type = n.type),
                (SELECT o.ns FROM talk_of o WHERE o.type = coalesce(
                   (SELECT g.entity_type FROM view.gone g
                     WHERE g.tenant IN (n.tenant, '') AND g.kind = 1 AND g.id = n.id
                       AND g.entity_type IS NOT NULL ORDER BY g.tenant DESC LIMIT 1),
                   (SELECT t.v->>'entity_type'
                      FROM view.registry s
                     CROSS JOIN LATERAL jsonb_array_elements(
                             CASE WHEN jsonb_typeof(s.config->'types') = 'array'
                                  THEN s.config->'types' ELSE '[]' END) AS t(v)
                     WHERE s.tenant = n.tenant AND s.kind = 'entity-source' AND n.id LIKE '%:%'
                       AND s.code = split_part(n.id, ':', 1)
                       AND starts_with(upper(split_part(n.id, ':', 2)),
                                       upper(t.v->>'upstream_prefix'))
                     ORDER BY length(t.v->>'upstream_prefix') DESC LIMIT 1))),
                o.ns,
                CASE WHEN i.stem LIKE '%P' THEN 123 WHEN i.stem LIKE '%L' THEN 147 ELSE 121 END
               ) AS ns,
       CASE WHEN o.ns IS NULL THEN n.id ELSE i.own END AS title
  FROM talk_named n
 CROSS JOIN LATERAL (SELECT x.own, rtrim(split_part(x.own, '-', 1), '0123456789') AS stem
                       FROM (SELECT substr(n.id, strpos(n.id, ':') + 1) AS own) x) i
  LEFT JOIN talk_of o ON o.keyed AND n.id LIKE '%:%' AND o.type = split_part(n.id, ':', 1)
 WHERE n.id IS NOT NULL
 ORDER BY n.tenant, n.talk, n.owner DESC, n.type NULLS LAST;

INSERT INTO view.page (tenant, page_id, ns, title, content_model, latest_offset, latest_revid,
                       latest_at, revisions, reserved, deleted)
SELECT e.tenant, e.talk, e.ns, e.title, 'triplespace-talk', l.latest_offset, l.latest_revid,
       l.latest_at, 0, false,
       EXISTS (SELECT 1 FROM view.acl a
                WHERE a.tenant = e.tenant AND a.target = 'acl:page:' || e.talk
                  AND a.restrictions ? 'read' AND a.read_kind = 'moderation')
  FROM talk_entity e
 CROSS JOIN LATERAL (SELECT t.latest_offset, t.latest_revid, t.latest_at
                       FROM view.talk_page_thread t
                      WHERE t.tenant = e.tenant AND t.talk_page_id = e.talk
                      ORDER BY t.latest_offset DESC LIMIT 1) l
ON CONFLICT DO NOTHING;

-- A talk page whose place is known by a title: its own, where its page was erased and it has
-- kept the row; or the one it waits for, which another page had when it was begun. That is
-- its page's or its user's as long as neither got another since: a talk page does not follow
-- its page to one. A board or a thread is its own talk page and is none of these.
ANALYZE talk_entity;
CREATE TEMPORARY TABLE talk_at ON COMMIT DROP AS
SELECT k.tenant, k.page_id AS talk, p.ns, p.title, true AS named
  FROM view.talk_page k
  JOIN view.gone s ON s.tenant = k.tenant AND s.kind = 2 AND s.id = k.target_id
  JOIN view.page p ON p.tenant = k.tenant AND p.page_id = k.page_id
 WHERE k.target_kind = 1 AND k.target_id <> k.page_id::text
   AND p.content_model = 'triplespace-talk' AND NOT p.reserved
   AND NOT EXISTS (SELECT 1 FROM view.page o
                    WHERE o.tenant = k.tenant AND NOT o.reserved
                      AND o.page_id = CASE WHEN k.target_kind = 1 THEN k.target_id::bigint END)
UNION ALL
SELECT k.tenant, k.page_id, x.ns, x.title, false
  FROM view.talk_page k
 CROSS JOIN LATERAL (
        SELECT s.ns + 1 AS ns, s.title FROM view.page s
         WHERE k.target_kind = 1 AND s.tenant = k.tenant AND NOT s.reserved
           AND s.page_id = CASE WHEN k.target_kind = 1 THEN k.target_id::bigint END
           AND s.ns >= 0 AND s.ns % 2 = 0
           AND NOT EXISTS (
                 SELECT 1 FROM view.entity_revision m
                  WHERE m.tenant = k.tenant AND m.entity_id = k.target_id
                    AND m.text_offset IS NOT NULL
                    AND m.revid > coalesce((
                          SELECT min(o.revid) FROM view.talk_page_thread h
                            JOIN view.post o ON o.tenant = h.tenant AND o.thread_id = h.thread_id
                           WHERE h.tenant = k.tenant AND h.talk_page_id = k.page_id), 0))
        UNION ALL
        SELECT 3, a.name FROM view.actor a
         WHERE k.target_kind = 2 AND a.tenant = k.tenant AND a.actor_key = k.target_id
           AND a.name IS NOT NULL
           AND NOT EXISTS (SELECT 1 FROM view.activity r
                            WHERE r.tenant = k.tenant AND r.target_kind = 3
                              AND r.target_id = k.target_id AND r.log_type = 'renameuser')
        UNION ALL
        SELECT e.ns, e.title FROM talk_entity e WHERE e.tenant = k.tenant AND e.talk = k.page_id) x
 WHERE k.target_id <> k.page_id::text
   AND NOT EXISTS (SELECT 1 FROM view.page p
                    WHERE p.tenant = k.tenant AND p.page_id = k.page_id);
ANALYZE talk_at;

INSERT INTO view.gone (tenant, kind, id, namespaces, subjects, actors)
SELECT t.tenant, 2, t.talk::text, ARRAY[t.ns],
       CASE WHEN k.target_kind = 1 THEN ARRAY[k.target_id::bigint] ELSE '{}' END,
       ARRAY(SELECT a.actor_key FROM view.actor a
              WHERE a.tenant = t.tenant AND t.ns = 3 AND a.name = split_part(t.title, '/', 1)
                AND (a.local OR NOT EXISTS (SELECT 1 FROM view.actor o
                                             WHERE o.tenant = a.tenant AND o.name = a.name
                                               AND o.local))
             UNION
             SELECT k.target_id WHERE k.target_kind = 2 ORDER BY 1)
  FROM talk_at t
  JOIN view.talk_page k ON k.tenant = t.tenant AND k.page_id = t.talk
ON CONFLICT (tenant, kind, id) DO NOTHING;

WITH dropped AS (
  DELETE FROM view.page p USING talk_at t
   WHERE t.named AND p.tenant = t.tenant AND p.page_id = t.talk
  RETURNING p.tenant, p.page_id)
UPDATE view.redirect r SET target_page_id = NULL
  FROM dropped d WHERE r.tenant = d.tenant AND r.target_page_id = d.page_id;

-- The talk page of a user who has no name, or had another when it was begun.
INSERT INTO view.gone (tenant, kind, id, namespaces, actors)
SELECT k.tenant, 2, k.page_id::text, ARRAY[3], ARRAY[k.target_id]
  FROM view.talk_page k
 WHERE k.target_kind = 2
   AND NOT EXISTS (SELECT 1 FROM view.page p
                    WHERE p.tenant = k.tenant AND p.page_id = k.page_id)
ON CONFLICT (tenant, kind, id) DO NOTHING;

-- A page that was its own talk page and no thread was a board.
UPDATE view.gone g SET namespaces = ARRAY[310]
  FROM view.talk_page k
 WHERE g.kind = 2 AND g.namespaces = '{}' AND k.tenant = g.tenant
   AND k.target_kind = 1 AND k.target_id = g.id AND k.page_id::text = g.id;

-- A talk page that had lost its row, of a page that is gone. Where the `erase` record says
-- where that stood, it was in the talk namespace of it. A talk page does not follow a page
-- that is moved, so this says nothing of one that was: a move's record has no text, so it has
-- lost none (the bit 3 of `erased`). Nor is the title known that one waits for whose page
-- was moved since and still stands.
CREATE TEMPORARY TABLE talk_lost ON COMMIT DROP AS
SELECT k.tenant, k.page_id AS talk, k.target_id::bigint AS subject,
       coalesce(s.actors, '{}') AS actors, x.namespaces,
       x.namespaces <> '{}' AND NOT EXISTS (
         SELECT 1 FROM view.activity a
          CROSS JOIN LATERAL jsonb_array_elements_text(a.params->'offsets') o
           JOIN log.record r ON r.partition = a.partition AND r."offset" = o::bigint
          WHERE a.tenant = s.tenant AND a.target_kind = 2 AND a.target_id = s.id
            AND a.kind = 'log' AND a.log_type = 'erase' AND a.log_action = 'erase'
            AND a.params->'parts' ? 'content'
            AND r.payload_type = 'scatter:v0/page' AND r.erased & 8 = 0) AS known
  FROM view.talk_page k
  LEFT JOIN view.gone s ON s.tenant = k.tenant AND s.kind = 2 AND s.id = k.target_id
 CROSS JOIN LATERAL (SELECT ARRAY(SELECT n + 1 FROM unnest(s.namespaces) n
                                   WHERE n >= 0 AND n % 2 = 0 ORDER BY n) AS namespaces) x
 WHERE k.target_kind = 1 AND k.target_id <> k.page_id::text
   AND (s.id IS NOT NULL
        OR EXISTS (SELECT 1 FROM view.page o
                    WHERE o.tenant = k.tenant AND NOT o.reserved AND o.ns >= 0 AND o.ns % 2 = 0
                      AND o.page_id = CASE WHEN k.target_kind = 1 THEN k.target_id::bigint END))
   AND NOT EXISTS (SELECT 1 FROM view.page p
                    WHERE p.tenant = k.tenant AND p.page_id = k.page_id)
   AND NOT EXISTS (SELECT 1 FROM view.gone g
                    WHERE g.tenant = k.tenant AND g.kind = 2 AND g.id = k.page_id::text);
ANALYZE talk_lost;

-- Where the place is not known it is held to be in every talk namespace of pages, the
-- tenant's own among them.
INSERT INTO view.gone (tenant, kind, id, namespaces, subjects, actors)
WITH everywhere AS MATERIALIZED (
  SELECT t.tenant, ARRAY(
           SELECT n FROM unnest(ARRAY[1,3,5,7,9,11,13,15,125,219,313,641,829]) n
           UNION
           SELECT o.id + 1
             FROM (SELECT CASE WHEN n.id ~ '^[0-9]{1,9}$' THEN n.id::int END AS id, r.config
                     FROM view.registry r
                    CROSS JOIN LATERAL (SELECT coalesce(r.config->>'id', r.code) AS id) n
                    WHERE r.tenant = t.tenant AND r.kind = 'namespace') o
            WHERE (o.id >= 3000 OR o.id BETWEEN 100 AND 199) AND o.id % 2 = 0
              AND o.id NOT IN (120, 122, 124, 146)
              AND coalesce(o.config->>'namespace_kind', 'pages') = 'pages') AS namespaces
    FROM (SELECT DISTINCT tenant FROM talk_lost WHERE NOT known) t)
SELECT t.tenant, 2, t.talk::text,
       ARRAY(SELECT n FROM unnest(t.namespaces || CASE WHEN NOT t.known THEN e.namespaces END) n
              GROUP BY n ORDER BY n),
       ARRAY[t.subject], t.actors
  FROM talk_lost t
  LEFT JOIN everywhere e ON e.tenant = t.tenant;

-- Deleted by its own ACL, or a talk page by its subject's where that took it (`talk`).
UPDATE view.gone g SET deleted = true
 WHERE g.kind = 2 AND NOT g.deleted
   AND (EXISTS (SELECT 1 FROM view.acl a
                 WHERE a.tenant = g.tenant AND a.target = 'acl:page:' || g.id
                   AND a.restrictions ? 'read' AND a.read_kind = 'moderation')
        OR EXISTS (SELECT 1 FROM view.talk_page k
                     JOIN view.acl a ON a.tenant = k.tenant AND a.target = 'acl:page:' || k.target_id
                    WHERE k.tenant = g.tenant AND k.target_kind = 1 AND k.target_id <> g.id
                      AND k.page_id = CASE WHEN g.kind = 2 THEN g.id::bigint END
                      AND a.restrictions ? 'read'
                      AND a.read_kind = 'moderation' AND a.extra->'talk' = 'true'));

-- A title that is free now goes to the first talk page that waits for it, as a rebuild gives
-- it: that of a page that came to the title, or of a user whose user page it was. A user's may
-- have been begun when they had no name, and gets the title only from one that has just lost it.
INSERT INTO view.page (tenant, page_id, ns, title, content_model, latest_offset, latest_revid,
                       latest_at, revisions, reserved, deleted)
SELECT DISTINCT ON (t.tenant, t.ns, t.title)
       t.tenant, t.talk, t.ns, t.title, 'triplespace-talk', l.latest_offset, l.latest_revid,
       l.latest_at, 0, false, g.deleted
  FROM talk_at t
  JOIN view.gone g ON g.tenant = t.tenant AND g.kind = 2 AND g.id = t.talk::text
 CROSS JOIN LATERAL (SELECT l.latest_offset, l.latest_revid, l.latest_at
                       FROM view.talk_page_thread l
                      WHERE l.tenant = t.tenant AND l.talk_page_id = t.talk
                      ORDER BY l.latest_offset DESC LIMIT 1) l
 WHERE NOT t.named
   AND (g.subjects <> '{}'
        OR EXISTS (SELECT 1 FROM talk_at f
                    WHERE f.named AND f.tenant = t.tenant AND f.ns = t.ns AND f.title = t.title))
 ORDER BY t.tenant, t.ns, t.title, t.talk
ON CONFLICT DO NOTHING;

DELETE FROM view.gone g USING view.page p
 WHERE g.kind = 2 AND p.tenant = g.tenant
   AND p.page_id = CASE WHEN g.kind = 2 THEN g.id::bigint END
   AND p.content_model = 'triplespace-talk' AND NOT p.reserved;

-- The others wait for the page that has the title, under the talk pages that are above it:
-- by their titles, and those of which it is not known.
UPDATE view.gone g SET waits = p.page_id
  FROM talk_at t
  JOIN view.page p ON p.tenant = t.tenant AND p.ns = t.ns AND p.title = t.title AND NOT p.deleted
 WHERE NOT t.named AND g.tenant = t.tenant AND g.kind = 2 AND g.id = t.talk::text
   AND g.waits IS NULL AND g.erase_offset IS NULL;

WITH unplaced AS MATERIALIZED (
  SELECT t.tenant, t.ns, array_agg(k.page_id) AS ids, array_agg(k.target_id::bigint) AS subjects
    FROM (SELECT DISTINCT tenant, ns FROM talk_at WHERE NOT named AND ns IN (125, 313)) t
    JOIN view.gone o ON o.tenant = t.tenant AND o.kind = 2 AND t.ns = ANY(o.namespaces)
     AND o.erase_offset IS NULL AND o.waits IS NULL AND o.home IS NULL
    JOIN view.talk_page k ON k.tenant = o.tenant AND k.target_kind = 1
     AND k.page_id = CASE WHEN o.kind = 2 THEN o.id::bigint END
   GROUP BY t.tenant, t.ns)
UPDATE view.gone g
   SET pages = ARRAY(SELECT x FROM unnest(up.ids || u.ids) x ORDER BY x),
       subjects = ARRAY(SELECT x FROM unnest(g.subjects || up.subjects || u.subjects) x
                         GROUP BY x ORDER BY x)
  FROM talk_at t
  LEFT JOIN unplaced u ON u.tenant = t.tenant AND u.ns = t.ns AND t.title LIKE '_%/%'
 CROSS JOIN LATERAL (
        SELECT array_agg(p.page_id) AS ids,
               array_agg(k.target_id::bigint) FILTER (WHERE k.target_id IS NOT NULL) AS subjects
          FROM generate_series(1, cardinality(string_to_array(t.title, '/')) - 1) i
          JOIN view.page p ON p.tenant = t.tenant AND p.ns = t.ns
           AND p.title = array_to_string((string_to_array(t.title, '/'))[1:i], '/')
          LEFT JOIN view.talk_page k ON k.tenant = p.tenant AND k.page_id = p.page_id
           AND k.target_kind = 1) up
 WHERE NOT t.named AND t.ns IN (125, 313) AND (up.ids IS NOT NULL OR u.ids IS NOT NULL)
   AND g.tenant = t.tenant AND g.kind = 2 AND g.id = t.talk::text
   AND g.waits IS NOT NULL AND g.pages = '{}';

-- What was given of a thread there before this: the kept exports, what a cache in front
-- holds, L1, and the stored reports that counted its links.
CREATE TEMPORARY TABLE talk_shown ON COMMIT DROP AS
SELECT DISTINCT k.tenant
  FROM view.talk_page k
  JOIN view.gone g ON g.tenant = k.tenant AND g.kind = 2 AND g.id = k.page_id::text
UNION
SELECT tenant FROM talk_entity;

INSERT INTO ops.export_epoch (tenant, epoch)
SELECT tenant, 1 FROM talk_shown
ON CONFLICT (tenant) DO UPDATE SET epoch = ops.export_epoch.epoch + 1;

INSERT INTO ops.purge (tenant, tag, reason)
SELECT tenant, 'tenant:' || tenant, 'erase' FROM talk_shown;

INSERT INTO ops.projection_work (projection, tenant, partition, "offset", key, restricts)
SELECT 'report', t.tenant, 0, 0, 'tenant', true FROM talk_shown t
 WHERE EXISTS (SELECT 1 FROM view.report_state s WHERE s.tenant = t.tenant)
   AND NOT EXISTS (SELECT 1 FROM ops.projection_work w
                    WHERE w.projection = 'report' AND w.tenant = t.tenant AND w.key = 'tenant'
                      AND w.restricts);

UPDATE ops.cache_epoch SET epoch = epoch + 1
 WHERE EXISTS (SELECT 1 FROM talk_shown);
