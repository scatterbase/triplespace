-- What a delta takes out of a graph without naming its triples (ADR 0032 A20; 02 §6.3;
-- 03 §4.11): the triple patterns of one `DELETE WHERE` to a line. The delta that hides
-- an entity holds these and no deleted lines, and so does every earlier delta of the
-- entity once it is hidden. Idempotent.

ALTER TABLE view.rdf_delta
  ADD COLUMN IF NOT EXISTS retracted bytea NOT NULL DEFAULT ''::bytea;
