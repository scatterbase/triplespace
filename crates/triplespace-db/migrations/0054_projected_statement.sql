-- Statements projected between entities (03 §4.4; 06 §7; 0116 §6).
--
-- A row is one statement that a tenant's own statements imply about another entity: where
-- two properties are declared inverses, a statement with one, on `source_id`, projects a
-- statement with the other onto the entity it names, `target_id`. Every row is a tenant's;
-- the shared view carries none. Composing the source replaces the rows it is the source
-- of; composing the target reads the rows it is the target of. Both IDs are in source form.

CREATE TABLE view.projected_statement (
  tenant              text   NOT NULL,
  target_id           text   NOT NULL,          -- the entity the statement is projected onto
  statement_id        text   NOT NULL,          -- the projected statement's ID: name-based, stable
  kind                text   NOT NULL,          -- inverse (subproperty and transitive to come)
  source_id           text   NOT NULL,          -- the entity the asserted statement is on
  source_statement_id text   NOT NULL,
  source_property     text   NOT NULL,
  property            text   NOT NULL,          -- the projected statement's own property
  statement           jsonb  NOT NULL,          -- the projected statement whole, in the storage form
  source_version      bigint NOT NULL,          -- the offset of the source's local record that wrote the row
  PRIMARY KEY (tenant, target_id, statement_id)
);

-- A source's rows, replaced whenever it is composed.
CREATE INDEX projected_statement_source ON view.projected_statement (tenant, source_id);
