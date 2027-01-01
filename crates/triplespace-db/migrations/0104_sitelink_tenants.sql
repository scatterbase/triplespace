-- The tenants' own rows of `view.sitelink` by URL (06 §4.5; 0026 §4, A16): a sync that
-- changes a mirrored entity's links asks which tenants hold one of the pages, and the key
-- begins with the tenant. The shared rows, which are nearly all of them, are left out.

CREATE INDEX IF NOT EXISTS sitelink_tenants ON view.sitelink (url_key) WHERE tenant <> '';
