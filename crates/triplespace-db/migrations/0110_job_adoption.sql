-- A tenant's adoption jobs (03 §4.6; 05 §7.4; 0035 §4, A21).
--
-- The write of every entity made here compares the number it drew with the floors the
-- tenant's adoptions set, and a tenant can have any number of other jobs.
CREATE INDEX IF NOT EXISTS job_adoption ON view.job (tenant) WHERE mode = 'adopt';
