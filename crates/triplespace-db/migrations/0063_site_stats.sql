-- Site statistics (0047 §9, §13; 03 §4.10): MediaWiki's `site_stats`, one row a tenant.
-- View-derived: the row is a scan of the `view` tables it counts, never a log replay,
-- and `computed_at` says when that scan ran. `files` stays 0 until files are projected.

CREATE TABLE IF NOT EXISTS view.site_stats (
  tenant       text   NOT NULL DEFAULT '' PRIMARY KEY,
  pages        bigint NOT NULL DEFAULT 0,
  articles     bigint NOT NULL DEFAULT 0,
  edits        bigint NOT NULL DEFAULT 0,
  files        bigint NOT NULL DEFAULT 0,
  users        bigint NOT NULL DEFAULT 0,
  active_users bigint NOT NULL DEFAULT 0,
  entities     bigint NOT NULL DEFAULT 0,
  admins       bigint NOT NULL DEFAULT 0,
  computed_at  timestamptz NOT NULL DEFAULT now()
);
