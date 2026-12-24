-- A binding's row by the record it points at (ADR 0126 §2; 03 §9.10): the erasure of a
-- binding record deletes the row that points at it, whoever asked for the erasure, and
-- finds it by the record's partition and offset. Idempotent.

CREATE INDEX IF NOT EXISTS binding_record ON private.binding ("partition", "offset");
