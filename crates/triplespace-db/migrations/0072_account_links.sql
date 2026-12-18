-- Account links to provider accounts (0122 §4, A5). A link names its account by its actor
-- key (`foreign_actor`), or, under an issuer whose subjects are never published, by the
-- issuer and the username; either carries the username and the display name the
-- provider's profile last gave. One live record stands for a link, so a row is found by
-- its record's offset and replaced when a later record names the same account.

ALTER TABLE view.account_link ADD COLUMN IF NOT EXISTS issuer text;
ALTER TABLE view.account_link ADD COLUMN IF NOT EXISTS username text;
ALTER TABLE view.account_link ADD COLUMN IF NOT EXISTS name text;
UPDATE view.account_link SET issuer = split_part(foreign_actor, ':', 1) WHERE issuer IS NULL;
ALTER TABLE view.account_link ALTER COLUMN issuer SET NOT NULL;

ALTER TABLE view.account_link DROP CONSTRAINT IF EXISTS account_link_pkey;
ALTER TABLE view.account_link DROP CONSTRAINT IF EXISTS account_link_tenant_foreign_actor_key;
ALTER TABLE view.account_link ALTER COLUMN foreign_actor DROP NOT NULL;

CREATE UNIQUE INDEX IF NOT EXISTS account_link_key
  ON view.account_link (tenant, foreign_actor) WHERE foreign_actor IS NOT NULL;
CREATE UNIQUE INDEX IF NOT EXISTS account_link_name
  ON view.account_link (tenant, issuer, username) WHERE foreign_actor IS NULL;
CREATE INDEX IF NOT EXISTS account_link_local ON view.account_link (tenant, local_actor);
CREATE INDEX IF NOT EXISTS account_link_offset ON view.account_link (tenant, "offset");

-- The flow that makes one: the provider's round trip, begun by `POST /account/links`.
ALTER TABLE private.oauth_flow DROP CONSTRAINT IF EXISTS oauth_flow_purpose_check;
ALTER TABLE private.oauth_flow ADD CONSTRAINT oauth_flow_purpose_check
  CHECK (purpose IN ('login', 'create', 'link', 'account-link'));
