-- A host's sitelinks, and those of every host beneath it, in an order a listing is paged by
-- (18 §3.2, `GET /sitelinks`; 0026 §7). The host is indexed backwards, so that the hosts
-- beneath `wikipedia.org` are one range of the index; it answers what the index of hosts it
-- replaces did. The entity ends the key, and with it a page of a listing ends.

CREATE INDEX IF NOT EXISTS sitelink_host_back
  ON view.sitelink (tenant, (reverse(host) COLLATE "C"), entity_id);
DROP INDEX IF EXISTS view.sitelink_host;
