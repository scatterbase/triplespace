-- One version sequence (03 §9.3; 0119 §5, settling 0014 Q10): every composition of an
-- entity, a tenant's row or the shared view's, draws its `resolved_version` from here, so
-- a version never repeats for an entity, even one that goes and comes back, and a label
-- batch can be versioned by the largest of its members'. It starts past every version
-- the per-row counter it replaces has given, so no row's version goes backwards.
-- Idempotent.

CREATE SEQUENCE IF NOT EXISTS view.resolved_version_seq AS bigint;
SELECT setval('view.resolved_version_seq',
              GREATEST((SELECT COALESCE(max(resolved_version), 0) FROM view.entity),
                       (SELECT last_value FROM view.resolved_version_seq)) + 1,
              false);
COMMENT ON COLUMN view.entity.resolved_version IS
  'drawn from view.resolved_version_seq on every composition (03 §9.3)';
