-- Signing keys (07 §5.4; 0024 §4; 0015 §1): the current state of each key an actor has
-- registered, from the `scatter:v0/key` records of the `actors` partition. The write path
-- reads it to verify a submitted signature inside the write's unit of work, and the
-- operator's key routes list from it. A revoked key keeps its row and its public key, so
-- that a signature made before the revocation stays checkable; times are microseconds
-- since the epoch, as the records give them.

CREATE TABLE IF NOT EXISTS view.signing_key (
  tenant      text   NOT NULL,
  actor_key   text   NOT NULL,                    -- the actor the key signs for
  key_id      text   NOT NULL,                    -- z-base-32 of SHA-256 of the public key
  alg         text   NOT NULL,                    -- ed25519
  public_key  bytea  NOT NULL,
  valid_from  bigint NOT NULL,
  valid_until bigint,                             -- NULL: no expiry
  revoked_at  bigint,                             -- the revoking record's time; NULL: current
  registered  bigint NOT NULL,                    -- the offset of the key's first record
  "offset"    bigint NOT NULL,                    -- the latest record for the key
  PRIMARY KEY (tenant, actor_key, key_id)
);
CREATE INDEX IF NOT EXISTS signing_key_by_id ON view.signing_key (tenant, key_id);
