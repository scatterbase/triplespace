-- What the followed wiki last said when it refused a request for lag (ADR 0092 A17;
-- 03 §4.12): the kind of lag, the host, the lag as `maxlag` counts it, the service's own
-- in seconds where given, the wait asked for, when, and whether the follower reads on
-- past it, for `GET /provider/{code}/mirror` to report. Written with each position saved,
-- and NULL once a request that asked for `maxlag` has been answered. Idempotent.

ALTER TABLE ops.repo_cursor ADD COLUMN IF NOT EXISTS upstream_lag jsonb;
