-- A purge a reader asks for (`action=purge`; 11 §4.6; 0057 §14, A11) has no record that
-- caused it, so a row of the purge queue may name none: its reason is `purge`.

ALTER TABLE ops.purge ALTER COLUMN partition DROP NOT NULL;
ALTER TABLE ops.purge ALTER COLUMN "offset" DROP NOT NULL;
