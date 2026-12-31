-- An append moves the time of its partition's newest record with `next_offset` (ADR 0013
-- §2, A137; 03 §2.1; scatter-log-postgres `0006_newest_at`), so the roles that append may
-- update both. triplespace_db::grants repeats it.

GRANT UPDATE (newest_at) ON log.partition TO ts_server, ts_accounts;
