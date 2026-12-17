-- Files (0039 §20; 03 §4.9): the current version of each file page, every version, and
-- the reference count of each blob; the upload stash and the queue of objects to delete.
-- `view.file_link` and `view.file_block` come with their writers.
--
-- Hashes are lowercase hexadecimal text, as the upload record and the blob store's keys
-- hold them (0039 A18; 03 §8).

CREATE TABLE IF NOT EXISTS view.file_version (
  tenant     text     NOT NULL DEFAULT '',
  page_id    bigint   NOT NULL,
  partition  bigint   NOT NULL,
  "offset"   bigint   NOT NULL,
  revid      bigint,
  time       timestamptz,                         -- the record's `appended_at`
  actor_key  text,                                -- NULL when the attestation is erased
  comment    text,                                -- NULL when the comment is erased or absent
  action     text,                                -- NULL with the rest when the content part is erased
  sha256     text,
  sha1       text,
  size       bigint,
  mime       text,
  media_type text,
  width      integer,
  height     integer,
  pages      integer,
  duration   bigint,                              -- milliseconds
  metadata   jsonb,                               -- extracted behind the projection (0039 §6)
  visibility smallint NOT NULL DEFAULT 0,         -- MediaWiki's bits, from `record` ACLs (0023 §10)
  PRIMARY KEY (partition, "offset")
);
CREATE INDEX IF NOT EXISTS file_version_page ON view.file_version (tenant, page_id, "offset" DESC);
CREATE INDEX IF NOT EXISTS file_version_sha256 ON view.file_version (sha256) WHERE sha256 IS NOT NULL;
CREATE INDEX IF NOT EXISTS file_version_sha1 ON view.file_version (sha1) WHERE sha1 IS NOT NULL;

CREATE TABLE IF NOT EXISTS view.file (
  tenant            text   NOT NULL DEFAULT '',
  page_id           bigint NOT NULL,
  current_partition bigint NOT NULL,
  current_offset    bigint NOT NULL,
  sha256            text,                         -- NULL when the current version's content is erased
  mime              text,
  media_type        text,
  size              bigint,
  width             integer,
  height            integer,
  PRIMARY KEY (tenant, page_id)
);

-- A pure count (0039 §9): the upload records naming the hash whose content part stands.
-- Nothing here destroys bytes; that is an `ops` job's (0083 §6).
CREATE TABLE IF NOT EXISTS view.blob (
  scope            text    NOT NULL,
  sha256           text    NOT NULL,
  size             bigint  NOT NULL,
  refs             integer NOT NULL,
  readable_refs    integer NOT NULL,
  unreadable_since timestamptz,                   -- when the last readable reference went
  state            text    NOT NULL DEFAULT 'present',   -- 'present' or 'gone'
  PRIMARY KEY (scope, sha256)
);

CREATE TABLE IF NOT EXISTS ops.upload_stash (     -- 0039 §5
  key       text        NOT NULL PRIMARY KEY,
  tenant    text        NOT NULL,
  actor_key text        NOT NULL,
  sha256    text        NOT NULL,
  sha1      text        NOT NULL,
  size      bigint      NOT NULL,
  mime      text        NOT NULL,
  warnings  jsonb       NOT NULL DEFAULT '[]',
  created   timestamptz NOT NULL DEFAULT now(),
  expires   timestamptz NOT NULL
);
CREATE INDEX IF NOT EXISTS upload_stash_expires ON ops.upload_stash (expires);
CREATE INDEX IF NOT EXISTS upload_stash_actor ON ops.upload_stash (tenant, actor_key);

-- Objects to delete, by erasure, expunge and the orphan sweep: a store outage delays a
-- deletion and never forgets it. Keyed by the object, so that a repeat is a no-op.
CREATE TABLE IF NOT EXISTS ops.blob_delete (
  scope    text        NOT NULL,
  sha256   text        NOT NULL,
  reason   text        NOT NULL,
  attempts integer     NOT NULL DEFAULT 0,
  queued   timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (scope, sha256)
);

COMMENT ON TABLE ops.upload_stash IS 'backup: left';
COMMENT ON TABLE ops.blob_delete IS 'backup: carried';
