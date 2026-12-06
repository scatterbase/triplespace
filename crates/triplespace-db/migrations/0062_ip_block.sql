-- Blocks on IP addresses and ranges, set by hand (09 §3.5; 0016 §3, A50, A51). An address
-- is never written to the log, so these live in `private` and are reached through
-- functions in `ops`, which run as their owner, as autoblocks are (0061). A block names an
-- address or a CIDR range. It applies to anonymous requests from it, and unless it is
-- `anon_only` to requests made logged in as well (MediaWiki's "hard" block). A block is a
-- tenant's, or the farm's: a row whose `tenant` is the empty string, which no tenant's
-- slug is, applies on every tenant (`blocks.global`; 0028 §4).

CREATE TABLE IF NOT EXISTS private.ip_block (
  id        bigint      NOT NULL PRIMARY KEY,     -- random (no sequence in `private`)
  tenant    text        NOT NULL,                 -- '' is the farm
  range     cidr        NOT NULL,                 -- one address is a /32 or a /128
  removes   text[],                               -- the permissions removed; NULL is all-but-read
  by_actor  text        NOT NULL,                 -- who set it
  reason    text        NOT NULL DEFAULT '',
  created   timestamptz NOT NULL DEFAULT now(),
  expires   timestamptz,                          -- NULL is indefinite
  anon_only boolean     NOT NULL DEFAULT true,    -- leaves requests made logged in alone
  UNIQUE (tenant, range)
);
COMMENT ON TABLE private.ip_block IS 'portability: never-leaves';

-- Sets a block on a range, or with `p_replace` replaces the one in force: the block's
-- ID, or NULL where the range is blocked already and `p_replace` is false. Lapsed rows
-- are swept. `p_tenant` is a tenant, or '' for the farm.
CREATE OR REPLACE FUNCTION ops.ip_block_set(p_tenant text, p_range text, p_removes text[], p_by text,
                                            p_reason text, p_expires timestamptz, p_replace boolean,
                                            p_anon_only boolean)
RETURNS bigint
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
  r cidr := network(p_range::inet);
  out_id bigint;
BEGIN
  DELETE FROM private.ip_block b WHERE b.expires IS NOT NULL AND b.expires < now();
  IF NOT p_replace AND EXISTS (SELECT 1 FROM private.ip_block b WHERE b.tenant = p_tenant AND b.range = r) THEN
    RETURN NULL;
  END IF;
  INSERT INTO private.ip_block AS b (id, tenant, range, removes, by_actor, reason, expires, anon_only)
  VALUES (floor(random() * 9007199254740991)::bigint, p_tenant, r, p_removes, p_by, p_reason, p_expires, p_anon_only)
  ON CONFLICT (tenant, range) DO UPDATE
    SET removes = EXCLUDED.removes, by_actor = EXCLUDED.by_actor, reason = EXCLUDED.reason,
        expires = EXCLUDED.expires, anon_only = EXCLUDED.anon_only, created = now()
  RETURNING b.id INTO out_id;
  RETURN out_id;
END $$;

-- The blocks in force that hold an address, the tenant's own and the farm's: the
-- tenant's before the farm's, and of each the narrowest range first.
CREATE OR REPLACE FUNCTION ops.ip_block_for(p_tenant text, p_address text)
RETURNS TABLE (id bigint, removes text[], expires timestamptz, reason text, anon_only boolean, farm boolean)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
  SELECT b.id, b.removes, b.expires, b.reason, b.anon_only, b.tenant = ''
    FROM private.ip_block b
   WHERE b.tenant IN (p_tenant, '') AND b.range >>= p_address::inet
     AND (b.expires IS NULL OR b.expires > now())
   ORDER BY b.tenant = '', masklen(b.range) DESC
$$;

-- The blocks in force on a tenant (or, for '', the farm's), newest first; with
-- `p_holding`, only those whose range holds that address or range.
CREATE OR REPLACE FUNCTION ops.ip_block_list(p_tenant text, p_holding text)
RETURNS TABLE (id bigint, range text, removes text[], by_actor text, reason text,
               created timestamptz, expires timestamptz, anon_only boolean)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
  SELECT b.id, b.range::text, b.removes, b.by_actor, b.reason, b.created, b.expires, b.anon_only
    FROM private.ip_block b
   WHERE b.tenant = p_tenant AND (b.expires IS NULL OR b.expires > now())
     AND (p_holding IS NULL OR b.range >>= p_holding::inet)
   ORDER BY b.created DESC, b.id
   LIMIT 500
$$;

-- Lifts the block on a range, or with `p_id` the block of that ID; whether there was one.
CREATE OR REPLACE FUNCTION ops.ip_block_lift(p_tenant text, p_range text, p_id bigint)
RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
  IF p_id IS NOT NULL THEN
    DELETE FROM private.ip_block b WHERE b.tenant = p_tenant AND b.id = p_id;
  ELSE
    DELETE FROM private.ip_block b WHERE b.tenant = p_tenant AND b.range = network(p_range::inet);
  END IF;
  RETURN FOUND;
END $$;

REVOKE ALL ON FUNCTION ops.ip_block_set(text, text, text[], text, text, timestamptz, boolean, boolean), ops.ip_block_for(text, text), ops.ip_block_list(text, text), ops.ip_block_lift(text, text, bigint) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION ops.ip_block_set(text, text, text[], text, text, timestamptz, boolean, boolean), ops.ip_block_for(text, text), ops.ip_block_list(text, text), ops.ip_block_lift(text, text, bigint) TO ts_server, ts_accounts;
