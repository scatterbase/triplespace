-- Which threads have been on each talk page, and each one's newest record while it was
-- there (03 §4.8; 0019 A44). A talk page stands while a thread's record names it, and its
-- latest revision is the newest of these; when a thread is erased whole (01 §5.1; 0006
-- A64) its rows go, and each talk page it was on is set back from the rows that are left,
-- or goes with it where none are, as a rebuild derives them.

CREATE TABLE IF NOT EXISTS view.talk_page_thread (
  tenant        text   NOT NULL DEFAULT '',
  talk_page_id  bigint NOT NULL,
  thread_id     bigint NOT NULL,
  latest_offset bigint NOT NULL,                  -- the thread's newest record while attached here
  latest_revid  bigint NOT NULL,
  latest_at     timestamptz NOT NULL,
  PRIMARY KEY (tenant, talk_page_id, thread_id)
);
CREATE INDEX IF NOT EXISTS talk_page_thread_thread ON view.talk_page_thread (tenant, thread_id);

-- The threads attached now, each at its newest record. A thread that was on a talk page
-- and has left it gets its row at the next rebuild of the thread projection.
INSERT INTO view.talk_page_thread (tenant, talk_page_id, thread_id, latest_offset, latest_revid, latest_at)
SELECT a.tenant, a.talk_page_id, a.thread_id, p.latest_offset, p.latest_revid, p.latest_at
  FROM view.thread_attachment a
  JOIN view.page p ON p.tenant = a.tenant AND p.page_id = a.thread_id
 WHERE p.latest_offset IS NOT NULL AND p.latest_revid IS NOT NULL AND p.latest_at IS NOT NULL
ON CONFLICT DO NOTHING;
