-- An entity's sitelinks by the URL each names (03 §4.3; 0026 §6, A11).
--
-- Composition writes a row for each sitelink of an entity that names a URL, with its terms
-- and identifiers. The key is the normalized URL and the entity, not the URL alone: two
-- entities can hold one URL for a time (a sync brings the item a link moved to before the
-- one it left), and composition must not fail on it. Which of them has the page is decided
-- where the table is read: the local graph's link first, then the provider order.
--
-- Filled as entities are composed; an instance that holds entities already fills it with
-- `triplespace rebuild`.

CREATE TABLE IF NOT EXISTS view.sitelink (
  tenant    text   NOT NULL DEFAULT '',
  url_key   text   NOT NULL,                    -- the key of the `url` data type: the normalized URL
  entity_id text   NOT NULL,
  host      text   NOT NULL,                    -- a Domain key
  site_id   text,                               -- the host's alias (enwiki), where it has one
  title     text   NOT NULL,                    -- in MediaWiki form under an alias, else path, query and fragment
  badges    text[] NOT NULL DEFAULT '{}',
  graph     text   NOT NULL,                    -- the graph whose link it is
  PRIMARY KEY (tenant, url_key, entity_id)
);

-- An entity's rows, replaced whenever it is composed.
CREATE INDEX IF NOT EXISTS sitelink_entity ON view.sitelink (tenant, entity_id);
-- What links to a host.
CREATE INDEX IF NOT EXISTS sitelink_host ON view.sitelink (tenant, host);

-- It grows with the mirror, as `identifier` and `term` do (0040; 0013 A104).
ALTER TABLE view.sitelink SET (
  autovacuum_vacuum_scale_factor = 0.01,
  autovacuum_vacuum_insert_scale_factor = 0.01,
  autovacuum_analyze_scale_factor = 0.005,
  autovacuum_vacuum_cost_limit = 2000
);
