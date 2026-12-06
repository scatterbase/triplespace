-- Autoblocks (09 §3.5; 0016 A49): the addresses a blocked account wrote from while its
-- block says `autoblock`, each blocked with it for a while. An address is never written
-- to the log, so these live in `private` and are reached through functions in `ops`,
-- which run as their owner: the public API's role notes one, asks whether an address is
-- under one, lists them without their addresses and lifts one, and still cannot read the
-- table. An autoblock holds only while its account's block does, so an unblock ends it
-- with no write here.

ALTER TABLE view.block ADD COLUMN IF NOT EXISTS autoblock boolean NOT NULL DEFAULT false;

CREATE TABLE IF NOT EXISTS private.autoblock (
  id        bigint      NOT NULL PRIMARY KEY,     -- random (no sequence in `private`)
  tenant    text        NOT NULL,
  address   text        NOT NULL,                 -- an address key: an IPv4 address or an IPv6 /64
  actor_key text        NOT NULL,                 -- the blocked account it follows
  created   timestamptz NOT NULL DEFAULT now(),
  expires   timestamptz NOT NULL,
  UNIQUE (tenant, address, actor_key)
);
CREATE INDEX IF NOT EXISTS autoblock_expires ON private.autoblock (expires);
COMMENT ON TABLE private.autoblock IS 'portability: never-leaves';

-- Notes that a blocked account wrote from an address: where its block in force says
-- `autoblock`, the address is blocked for `p_ttl` seconds from now, or until the block
-- lapses if that is sooner. Lapsed rows are swept.
CREATE OR REPLACE FUNCTION ops.autoblock_note(p_tenant text, p_actor text, p_address text, p_ttl integer)
RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
  b_expires bigint;
  until timestamptz;
BEGIN
  SELECT b.expires INTO b_expires FROM view.block b
   WHERE b.tenant = p_tenant AND b.actor_key = p_actor AND b.layer = 'tenant' AND b.autoblock
     AND (b.expires IS NULL OR b.expires > (extract(epoch FROM clock_timestamp()) * 1000000)::bigint);
  IF NOT FOUND THEN
    RETURN;
  END IF;
  until := now() + make_interval(secs => p_ttl);
  IF b_expires IS NOT NULL THEN
    until := least(until, to_timestamp(b_expires / 1000000.0));
  END IF;
  DELETE FROM private.autoblock a WHERE a.expires < now();
  INSERT INTO private.autoblock (id, tenant, address, actor_key, expires)
  VALUES (floor(random() * 9007199254740991)::bigint, p_tenant, p_address, p_actor, until)
  ON CONFLICT (tenant, address, actor_key) DO UPDATE SET expires = EXCLUDED.expires;
END $$;

-- The autoblocks an address is under for anyone but the account itself: what each
-- removes (NULL is everything but `read`) and when it lapses.
CREATE OR REPLACE FUNCTION ops.autoblock_for(p_tenant text, p_address text, p_actor text)
RETURNS TABLE (id bigint, removes text[], expires timestamptz)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
  SELECT a.id, b.removes, a.expires
    FROM private.autoblock a
    JOIN view.block b ON b.tenant = a.tenant AND b.actor_key = a.actor_key AND b.layer = 'tenant'
   WHERE a.tenant = p_tenant AND a.address = p_address AND a.expires > now()
     AND a.actor_key IS DISTINCT FROM p_actor
     AND b.autoblock
     AND (b.expires IS NULL OR b.expires > (extract(epoch FROM clock_timestamp()) * 1000000)::bigint)
$$;

-- The autoblocks in force on a tenant, newest first, without their addresses.
CREATE OR REPLACE FUNCTION ops.autoblock_list(p_tenant text)
RETURNS TABLE (id bigint, actor_key text, created timestamptz, expires timestamptz)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
  SELECT a.id, a.actor_key, a.created, a.expires
    FROM private.autoblock a
    JOIN view.block b ON b.tenant = a.tenant AND b.actor_key = a.actor_key AND b.layer = 'tenant'
   WHERE a.tenant = p_tenant AND a.expires > now()
     AND b.autoblock
     AND (b.expires IS NULL OR b.expires > (extract(epoch FROM clock_timestamp()) * 1000000)::bigint)
   ORDER BY a.created DESC, a.id
   LIMIT 500
$$;

-- Lifts one autoblock; whether there was one.
CREATE OR REPLACE FUNCTION ops.autoblock_lift(p_tenant text, p_id bigint)
RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
  DELETE FROM private.autoblock a WHERE a.tenant = p_tenant AND a.id = p_id;
  RETURN FOUND;
END $$;

REVOKE ALL ON FUNCTION ops.autoblock_note(text, text, text, integer), ops.autoblock_for(text, text, text), ops.autoblock_list(text), ops.autoblock_lift(text, bigint) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION ops.autoblock_note(text, text, text, integer), ops.autoblock_for(text, text, text), ops.autoblock_list(text), ops.autoblock_lift(text, bigint) TO ts_server, ts_accounts;
