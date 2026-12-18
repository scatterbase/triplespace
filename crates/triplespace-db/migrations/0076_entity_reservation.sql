-- Entity IDs reserved for a signed create (07 §5.4; 0024 A33, A34): minted from the
-- tenant's sequence and held for the account that asked, until a create under the ID
-- deletes the row in its own unit of work or the reservation lapses.
CREATE TABLE IF NOT EXISTS ops.entity_reservation (
  tenant    text        NOT NULL,
  entity_id text        NOT NULL,
  actor_key text        NOT NULL,
  created   timestamptz NOT NULL DEFAULT now(),
  expires   timestamptz NOT NULL,
  PRIMARY KEY (tenant, entity_id)
);
CREATE INDEX IF NOT EXISTS entity_reservation_actor ON ops.entity_reservation (tenant, actor_key);
CREATE INDEX IF NOT EXISTS entity_reservation_expires ON ops.entity_reservation (expires);
COMMENT ON TABLE ops.entity_reservation IS 'backup: left';
