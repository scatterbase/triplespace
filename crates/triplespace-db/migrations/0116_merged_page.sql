-- The page of an entity merged into another (04 §4.1; 03 §4.4). A merge takes the
-- entity's row out of `view.entity`, and its page ID with it, so that `pageids=` found no
-- page where `titles=` found the redirect. The row that says what the ID is an alias of
-- keeps it now, as the redirect's record has it.
--
-- A tenant's own redirects alone: an ID merged upstream has no page here. A record with no
-- page ID leaves it out, as the projection does, so a rebuild writes the same.
--
-- Idempotent. In a restore this runs before the log is loaded and finds nothing: the
-- rebuild writes it. As for every migration, no server runs.

ALTER TABLE view.retired ADD COLUMN IF NOT EXISTS page_id bigint;

UPDATE view.retired t SET page_id = r.page_id
  FROM log.record r
 WHERE t.tenant <> '' AND t.target IS NOT NULL AND t.page_id IS NULL
   AND r.partition = t."partition" AND r."offset" = t."offset" AND r.page_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS retired_page ON view.retired (tenant, page_id)
  WHERE page_id IS NOT NULL;
