-- The provider's display name on an external identity (ADR 0122 §3; 07 §2.7).
--
-- The name the provider's profile gives for the person, kept beside `username` and learnt
-- the same way, each time the identity authenticates. It is private like the binding until
-- the holder links that account, when the link carries it; a credential registry shows it
-- on an award, naming the issuer it came from (25 §3). NULL where the profile has none, and
-- for an identity that has not authenticated since this column existed. Idempotent.

ALTER TABLE private.binding ADD COLUMN IF NOT EXISTS name text;
