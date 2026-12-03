-- The projection rules a tenant's statements were last projected under (03 §4.4; 06 §7.5;
-- 0116 §5, A2).
--
-- A row says that, on `tenant`, a statement with `property` projects one with `other`:
-- a pair of declared inverses is two rows, a symmetric property one. The rows are what
-- the composer last read from the declarations and the role binding, kept so that a
-- change to either is seen as a difference: the entities that use a property whose rows
-- changed are queued for composition. Nothing reads them to project.

CREATE TABLE view.projection_rule (
  tenant   text NOT NULL,
  kind     text NOT NULL,          -- inverse (subproperty and transitive to come)
  property text NOT NULL,          -- the asserted statement's property
  other    text NOT NULL,          -- the projected statement's property
  PRIMARY KEY (tenant, kind, property, other)
);
