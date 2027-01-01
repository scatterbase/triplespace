# 0039. Files, blob storage and foreign file repositories

- **Status:** Proposed
- **Date:** 2026-09-30
- **Updated:** 2027-01-01 (A30)
- **Author:** James Hare / Claude Opus
- **Uses:** [0002](0002-source-graphs-and-mass-ingest.md), [0003](0003-statement-ui.md), [0007](0007-actor-identity.md), [0019](0019-discussions.md), [0040](0040-instance-prerogatives.md), [0041](0041-content-models.md)

## Context

MediaWiki splits a file into two things. The **description page** is an ordinary wikitext page in the File namespace (6), with a revision history like any page. The **file** is a sequence of versions held in the `image`, `oldimage` and `filearchive` tables, whose bytes live in a file repository behind a `FileBackend`: a directory by default, OpenStack Swift on Wikimedia, S3 through an extension. The virtual Media namespace (−2) links straight to the bytes. Uploading creates the page if it does not exist and a log entry; uploading again adds a version. Thumbnails are generated on demand and cached on disk. A wiki can also draw files from **foreign repositories**: InstantCommons, which reads Wikimedia Commons over its API, or a shared database and directory on a farm, so that `[[File:Example.jpg]]` falls through to Commons when no local file has that name.

Triplespace already has most of this. [0008](0008-namespaces-and-document-pages.md) took Scatterbase's distinction between a **blob**, a sequence of bytes, and a **view**, which decides what the bytes mean. A description page is a blob of text in a document namespace. A file is a blob of binary. Pages are keyed by page ID, so a title is an attribute and a move touches nothing else ([0008](0008-namespaces-and-document-pages.md) §4). Pages carry statements ([0038](0038-page-metadata-and-categories.md) §1), which is Structured Data on Commons without MediaInfo entities. Deletion and hiding are `read` ACLs ([0023](0023-moderation.md)), and erasure destroys a record's parts with a verifiable gap ([0006](0006-log-integrity-and-erasure.md) §7, [0015](0015-record-format-and-partition-registry.md) §1). Mirror partitions, tombstones and compaction ([0002](0002-source-graphs-and-mass-ingest.md) §2, §5) and live upstream fetches ([0012](0012-api-requirements.md) §6) are the machinery for data that belongs to someone else. What is missing is a place for the bytes, and the rules that follow from keeping bytes outside the log.

MediaWiki's file storage has two habits worth not copying. Paths are derived from the **title** (`/a/ab/Example.jpg`), so a move renames objects, and the deleted zone renames them again by SHA-1. And MediaWiki has **no permanent deletion** short of maintenance scripts run behind the scenes: a deleted file sits in the deleted zone forever, restorable by any administrator, and removing it for good is an exceptional act outside the wiki.

James's direction, from the design discussion of 2026-09-30:

- A basic setup stores files in a **directory**, which can be a mounted volume in a container or a mounted remote filesystem, with the option of an **S3-compatible** store.
- **Storage is separated per tenant by default**, and that is a configured value, not a fixed rule.
- **Files always go through the binary's access check.** As a general principle, access to every Triplespace resource is through an access check.
- A tenant deleting a file and an operator taking a file down are different acts. Deletion by a tenant leads to the bytes being purged eventually, after enough attrition. A takedown is an **operator prerogative** that tenants cannot override, as global edit filters are.
- **Deletion is tombstoning** unless permanent deletion is requested in a later step, or by a command that does both at once. They are requested in different circumstances. Editorial deletion and a DMCA takedown only need a tombstone: copyright law concerns making material available, and an appeal may succeed. A GDPR erasure request or the removal of illegal material needs permanent deletion at once. This extends MediaWiki's deletion concepts with a permanent delete that MediaWiki does not have, and needs a vocabulary.
- **Foreign file repositories are in scope.**

## Decision

### 1. The File and Media namespaces (amends 0008 §2)

*Current text: [12](../architecture/12-files-and-media.md) §1.1, §1.2.*

### 2. Upload records (extends 0015 §1 and 0038 §1)

*Current text: [12](../architecture/12-files-and-media.md) §1.3.*

### 3. The blob store (uses 0033 §1)

*Current text: [03](../architecture/03-storage-caches-and-search.md) §8.*

### 4. Storage scopes: separate per tenant by default (extends 0018 §2)

*Current text: [12](../architecture/12-files-and-media.md) §2.*

### 5. Uploading: stash, validation and warnings (extends 0030 §2)

*Current text: [12](../architecture/12-files-and-media.md) §3.1, §3.2, §3.3.*

### 6. Derived data: metadata and thumbnails

*Current text: [12](../architecture/12-files-and-media.md) §3.4.*

### 7. Serving: every byte behind an access check (extends 0014 §6)

*Current text: [12](../architecture/12-files-and-media.md) §4.1, §4.2, §4.3, §4.4.*

### 8. Removing files: the vocabulary (extends 0023 §1)

*Current text: [12](../architecture/12-files-and-media.md) §5.1.*

### 9. Tenant removal: delete, hide, erase and reclaim

*Current text: [12](../architecture/12-files-and-media.md) §5.2, §5.3.*

### 10. Operator removal: take down, reinstate, expunge (extends 0023 §2; extends 0028 §8)

*Current text: [12](../architecture/12-files-and-media.md) §5.4, §5.5, §5.6.*

### 11. Foreign file repositories (uses 0002 §2, §5, 0012 §6 and 0028 §5)

*Current text: [12](../architecture/12-files-and-media.md) §6.1, §6.2, §6.3, §6.4, §6.5, §6.6.*

### 12. Media data types (uses 0003 §9 and 0038 §1)

*Current text: [12](../architecture/12-files-and-media.md) §7.1, §7.3.*

### 13. Wikitext and markdown (amends 0008 §8)

*Current text: [12](../architecture/12-files-and-media.md) §7.2, §7.3.*

### 14. Import, adoption, export and verification (extends 0008 §9, 0035 §2 and 0006 §9)

*Current text: [12](../architecture/12-files-and-media.md) §9.*

### 15. Rate limits (extends 0024 §5)

*Current text: [07](../architecture/07-actors-and-accounts.md) §6.2.*

### 16. Log events (amends 0011 §6.1)

*Current text: [16](../architecture/16-logs-feeds-and-notifications.md) §2.3.*

### 17. API (extends 0012 §4 and §5)

*Current text: [18](../architecture/18-api.md) §2.2, §2.3, §2.4, §3.1, §3.2.*

### 18. Site UI (extends 0010 §2 and §5)

*Current text: [19](../architecture/19-site-ui.md) §3.3, §6.6.*

### 19. Search (extends 0014 §7)

*Current text: [03](../architecture/03-storage-caches-and-search.md) §11.1.*

### 20. Storage (extends 0013 §5.6 and §7)

*Current text: [03](../architecture/03-storage-caches-and-search.md) §4.9, §5, §6.1, §9.6, §12.1, §12.2, §12.4.*

### 21. Permissions (extends 0016 §2)

*Current text: [09](../architecture/09-security-and-moderation.md) §2.2, §2.3, §8.5.*

### 22. Scatterbase

*Current text: [22](../architecture/22-crates-and-stack.md) §1.3.*

### 23. Crates (amends 0005 §2)

*Current text: [22](../architecture/22-crates-and-stack.md) §2.1.*

## Consequences

- **A file is a page with versions, and nothing new is needed to have one.** Description pages, statements, history, moves, deletion and hiding are the machinery that already exists; uploads add one payload type and a place for bytes.
- **The log stays small and verifiable.** It holds hashes, not bytes, and still commits to every version's exact contents, so `verify` can check the store against the log and the log without the store.
- **A small instance stays one binary and Postgres.** A directory is the default store, and it can be a volume or a network mount; S3 is a backend, not a dependency.
- **Moves and duplicates cost nothing.** Content addressing means a rename touches no object, a revert stores nothing and identical bytes are stored once per scope.
- **Every byte is checked**, including thumbnails and proxied foreign files; only `link`-mode repositories are outside the rule, by explicit choice. The cost is that the binary carries file traffic. A CDN in front of the media base keeps public files cheap, and purges keep it correct.
- **Deletion has a full vocabulary.** Tenants delete, hide and erase; the instance reclaims what has stayed deleted long enough; operators take down, reinstate and expunge across every tenant. Permanent removal exists, is always a separate and named act, and leaves a verifiable trace. MediaWiki's only equivalent is a maintenance script.
- **Tenant isolation is the default and can be traded away.** Separate scopes cost duplicate storage across tenants and buy privacy and clean moves; an instance that prefers deduplication can choose it and is told what it gives up.
- **Foreign files are first-class.** Commons, a farm's shared tenant and any MediaWiki work as InstantCommons does, with reader privacy by default, a mirror for those who want resilience, and local annotations on foreign files.
- **Expunge and reclamation are instance prerogatives** ([0040](0040-instance-prerogatives.md) §6): written into tenants' partitions on the instance's authority, attributed to the instance operator. **One earlier rule gains an exception,** stated where it is made: `link` mode serves no bytes through the binary (§11).

## Open questions

- **Q1. Delivery by presigned redirect.** For very large instances on S3, whether public versions may be served by a short-lived presigned redirect after the check, so that bytes skip the binary. The check would still run; a redirect stays valid for its lifetime after a takedown.
- **Q2. Location metadata.** Whether uploads should have GPS EXIF stripped, or the uploader warned, by default. Stripping changes the bytes, and therefore the hash, of what was uploaded.
- **Q3. Perceptual hashing and hash lists.** A takedown blocks exact bytes only. Matching re-encoded copies (PDQ, PhotoDNA) and importing industry hash lists for illegal material are operator tools this ADR does not specify.
- **Q4. More thumbnailers.** PDF and DjVu pages, video posters and transcoding (MediaWiki's TimedMediaHandler), audio waveforms, 3D models. Each needs a renderer that fits the licence and sandboxing rules.
- **Q5. `files.reclaim_after`.** Whether 365 days is the right default, and whether an instance should be able to set reclamation per namespace or per reason.
- **Q6. Mirroring at Wikidata scale.** *Settled by A12.*
- **Q7. MediaInfo.** *Settled by [0065](0065-mediainfo-captions-and-commons.md) §2.*
- **Q8. `geo-shape` and `tabular-data`**, which point at Commons' Data namespace rather than at files.
- **Q9. Two-person expunge.** Whether `ts-expunge` should need a second operator's confirmation, given that it cannot be undone.

## References

- [Manual:Image administration](https://www.mediawiki.org/wiki/Manual:Image_administration), [Manual:Image table](https://www.mediawiki.org/wiki/Manual:Image_table), [Manual:Oldimage table](https://www.mediawiki.org/wiki/Manual:Oldimage_table), [Manual:Filearchive table](https://www.mediawiki.org/wiki/Manual:Filearchive_table)
- [Manual:FileBackend](https://www.mediawiki.org/wiki/Manual:FileBackend), [Manual:$wgForeignFileRepos](https://www.mediawiki.org/wiki/Manual:$wgForeignFileRepos), [InstantCommons](https://www.mediawiki.org/wiki/InstantCommons)
- [Manual:Configuring file uploads](https://www.mediawiki.org/wiki/Manual:Configuring_file_uploads), [Manual:$wgProhibitedFileExtensions](https://www.mediawiki.org/wiki/Manual:$wgProhibitedFileExtensions), [Manual:importImages.php](https://www.mediawiki.org/wiki/Manual:ImportImages.php), [Manual:deleteArchivedFiles.php](https://www.mediawiki.org/wiki/Manual:DeleteArchivedFiles.php)
- [API:Upload](https://www.mediawiki.org/wiki/API:Upload), [API:Imageinfo](https://www.mediawiki.org/wiki/API:Imageinfo), [API:Filerepoinfo](https://www.mediawiki.org/wiki/API:Filerepoinfo), [API:Filerevert](https://www.mediawiki.org/wiki/API:Filerevert)
- [Help:Images](https://www.mediawiki.org/wiki/Help:Images) (embedding syntax), [Help:Images#Gallery syntax](https://www.mediawiki.org/wiki/Help:Images#Gallery_syntax)
- [Extension:AbuseFilter/Rules format](https://www.mediawiki.org/wiki/Extension:AbuseFilter/Rules_format) (file variables), [Manual:$wgRateLimits](https://www.mediawiki.org/wiki/Manual:$wgRateLimits)
- [Extension:WikibaseLocalMedia](https://www.mediawiki.org/wiki/Extension:WikibaseLocalMedia)
- [Help:CirrusSearch](https://www.mediawiki.org/wiki/Help:CirrusSearch) (file keywords)
- [`object_store`](https://docs.rs/object_store) (Apache Arrow)
- [Lumen](https://lumendatabase.org/), the public database of takedown notices

## Amendment log

### A1. Crate table

- **Date:** 2026-09-30
- **Source:** 0005 §2
- **Change:** supersedes §23
- **Summary:** 0005 §2 is the one crate table CI checks, and carries the three new crates and every change this section listed (0005 A39).

Replaced text: §23 of this ADR.

### A2. Reclamation and expunge are instance prerogatives

- **Date:** 2026-09-30
- **Source:** 0040 §6
- **Change:** amends §9, §10
- **Summary:** The erasures that reclamation and expunge write into a tenant's `pages` carry the instance attestation of 0040 §3, with the reclamation job record or the `expunge` record in the instance `log` as authority. This replaced the exception to 0018 §4 this ADR first made for files alone; §9, §10 and the consequence were written to it in place.

Replaced text: not recorded; 0040's change was written into §9, §10 and the Consequences before this ADR was first committed, together with 0040 (commit `644c2b6`, 2026-09-30).

### A3. File is a `pages` namespace with uploads and a `mediainfo` slot

- **Date:** 2026-09-30
- **Source:** 0041 §4, §6–7
- **Change:** amends §1
- **Summary:** The `file` kind is gone: File (6) is a `pages` namespace with the `wikitext` model and `uploads = true`. A File page also has a second slot, `mediainfo` (model `wikibase-mediainfo`), which presents its statements as the MediaInfo entity `M{page ID}` over the Wikibase Action API.

Replaced text: §1 of this ADR.

### A4. Converted to the 0050 format

- **Date:** 2026-10-01
- **Source:** 0050 §13
- **Change:** consolidates §1–23
- **Summary:** A1–A3 were folded into the Decision. The open questions were numbered. No decision changed. Before this, A3 was a blockquote, A2 was written in place with no note, and A1 was recorded only in 0005. The file before conversion is commit `0b26a3a`.

### A5. File redirects

- **Date:** 2026-10-01
- **Source:** 0051 §4
- **Change:** extends §1
- **Summary:** A File page may be a redirect; the file lookup follows it one hop before trying repositories, and `movefile` leaves one.

### A6. Images in mirrored pages

- **Date:** 2026-10-01
- **Source:** 0053 §2, §9
- **Change:** extends §11
- **Summary:** Images in a page repository's HTML are served by the tenant's file repositories in their modes, with an allow-list for images that are no repository's file; the attribution rule applies to whole mirrored pages.

### A7. Copying a fork's files

- **Date:** 2026-10-01
- **Source:** 0054 §7
- **Change:** extends §14
- **Summary:** A separate job copies the files a forked page uses as `import` uploads, on request, under `upload` and `reupload-shared`.

### A8. Commons' MediaInfo on foreign files

- **Date:** 2026-10-05
- **Source:** 0065 §2
- **Change:** extends §11
- **Summary:** `WDM` mirrored on demand and shown as the foreign file's page data; Q7 settled.

### A9. `repo.cache_ttl` is a per-repository field

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** amends §11
- **Summary:** `repo.cache_ttl` is a per-repository field of the `page-repo`/`file-repo` record, not a setting beside it, with a per-kind default: 7 days for files, one hour for template source and page bundles (0042 §11; 0052 §1). §11's `proxy` row names the field as a field of the `file-repo` record with the 7-day default. (PENDING C20)

Replaced text: §11 of this ADR.

### A10. Current text relocated to the architecture chapters

- **Date:** 2026-10-09
- **Source:** 0050 §14
- **Change:** relocates §1–§23

### A11. Byte destruction is an `ops` job, never a projection step

- **Date:** 2026-10-09
- **Source:** 0083 §6
- **Change:** amends §9; extends §20
- **Summary:** No projection has side effects during replay. `view.blob` is a pure count: when an erasure brings a count to zero, the projection enqueues an `ops` job for the scope and hash, keyed by them so that a repeat is a no-op, and the job takes a lock on the hash, re-checks the count at the live head, and only then deletes the object and its thumbnails and purges the hash's L2 tags. The job runs at once, so the bytes of an erased version are gone within its latency; a projection rebuild re-derives `view.blob` and re-runs no job, since the `ops` queue is not a projection target, and a count a rebuild finds at zero for an object still present is reported by `verify` as an orphan, not deleted. 0083's table names §20 (storage), whose chapter row in 03 §4.9 is extended; the sentence contradicted is §9's, in 12 §5.3, so a row for §9 is added. (REVIEW G13)

Replaced text: 12 §5.3.

### A12. Foreign files: a local page to annotate, an ordinary cluster, cached existence and bounded usage

- **Date:** 2026-10-09
- **Source:** Direct: James, design review of 2026-10-09
- **Change:** amends §11, §12, §13
- **Summary:** Annotating a foreign file locally requires a **local File page**, a page `create` with the description text and no upload, which takes a page ID from the tenant's sequence and whose `M{page ID}` keys every local statement and caption on the file; the overlay keyed by a ranged page ID is dropped, and a foreign file no local page describes has no local statements (§11). The local `M` entity and the `WDM` it mirrors are an **ordinary identity cluster with a fixed canonical**, formed by the file lookup when a local File page is created for a title a Commons repository serves, the canonical always the `WDM` member, never re-pointed by `same-as` or `different-from` and dissolved only when the page is deleted or the file stops being the repository's; a hand-written `same-as` on an `M` ID is still refused (§11). `mediainfo.mirror = on-demand` enqueues a fetch through `ops.entity_fetch` and the page or statement renders without the statements until the fetch lands; nothing waits on Commons inside a read or a write (§11). `commonsMedia` existence is cached per (repository, name) in L1 with the repository's `cache_ttl`, the uncached names of a change set are validated in one batched request, and a job may declare `validate_media = defer`, its failures tracked as constraint-style rows beside the statement; an interactive write whose batch cannot reach the repository is refused with `upstream-unavailable`, a deferred job's is recorded (§12). This settles Q6. The ledger's rows name §10 and §14, whose chapter text did not change; the folds are in 12 §6.4, §6.5, §6.6, §7.1 and §7.3, which hold §11, §12 and §13. (REVIEW G44, G45)

Replaced text: 12 §6.4, §6.5, §6.6.

Replaced text: 12 §7.1, §7.3.

### A13. Site assets are the one exception to the access check

- **Date:** 2026-10-17
- **Source:** 0085 §8
- **Change:** amends §7
- **Summary:** A **site asset**, a file version a setting uses for a basic site function (the logo, the favicon, a theme's typeface), is served to anyone, a private tenant's outsiders included, at `{media base}/asset/{h}/{name}`, because and only while a setting of type `site-asset` names it. The setting pins the version by SHA-1 and is written with `ts-config` by someone who can read it; a hidden, suppressed or taken-down version is never served; the file page and `Special:WikiSettings` show what is exposed. SVG is accepted from trusted `ts-config` holders, and needs a sanitizer before untrusted tenants are hosted (0085 Q5). Every other byte stays behind the access check. The chapter text is 12 §4.1, §4.2 and §4.5.

Replaced text: 12 §4.1.

### A14. Font and icon file types

- **Date:** 2026-10-17
- **Source:** 0086 §3
- **Change:** extends §5
- **Summary:** WOFF2 and WOFF join the permitted file types, served as attachments on the media routes and as site assets when a type set names them; ICO joins them for `site.icon` (0085 §7). The registry entries are in `docs/registry/file-types.toml`; the chapter text is 12 §4.5.

### A15. Staging keys, commit retries and reserved scope names

- **Date:** 2026-11-07
- **Source:** Direct: Claude, while building `scatter-blob`'s filesystem backend (SCA-299), 2026-11-07; confirmed by James, 2026-11-08
- **Change:** extends §3, §4
- **Summary:** Three calls the crate needed that §3 and §4 did not make. A streamed write whose caller names no stash key is staged under a store-generated `stash/tmp-{pid}-{nanos}-{n}` key, left for the orphan sweep on a crash. A commit (copy-if-absent, then stash deletion) retried after its stash object is gone succeeds when the `sha256/` address holds an object and is not-found only when neither exists, so the two steps need no transaction. Scope names beginning with `_` are reserved for the instance's own scopes, so `_instance` can never collide with a tenant slug. Also: the `fs` backend creates a missing root directory and removes a shard directory emptied by a deletion. The chapter text is 03 §8 and 12 §2.

### A16. A fifth kind of key: what a job wrote

- **Date:** 2026-11-13
- **Source:** Direct: James, 2026-11-13, chose the blob store for a queued export's file; the layout is Claude's, while building it; unconfirmed
- **Change:** extends §3
- **Summary:** §3's layout had four kinds of key, none for bytes that are neither an upload nor derived from one, which a queued export's file is (0104 A9). The calls made: (1) **`{scope}/job/{id}/{name}`** holds what a job of the runner's wrote for its submitter to fetch, `{id}` the job's ID in decimal and `{name}` one segment (`export.xml`, `export.cbor`); (2) such an object is not content-addressed: it is written once, by a streamed write to its key that leaves nothing there if its source fails, and is never read by hash, so `verify` and the orphan sweep, which reason from `upload` records, leave `job/` alone; (3) it is removed by age, by whoever wrote it: the export job removes a tenant's job output older than `export.keep_days` before it writes its own, and a fetch of an expired file removes it and answers that it is gone; (4) `scatter-blob` gains the key, its prefixes and the streamed write at a key, shared with Scatterbase like the rest of the layout.

### A17. The blob store over a backend trait of its own

- **Date:** 2026-11-17
- **Source:** Direct: James, design discussion of 2026-11-17, chose a backend trait in `scatter-blob` with the `fs` backend built there; the calls in (1)–(3) are Claude's, while building it; unconfirmed
- **Change:** amends §3
- **Summary:** `scatter-blob` defines the store over a small backend trait of its own and implements the `fs` backend itself, in place of `object_store`. `chrono` and `humantime` were declared unmaintained (RUSTSEC-2026-0543, RUSTSEC-2026-0542), and `object_store` depends on both in every release, `chrono` as part of its public API, so `cargo deny` failed on every branch. The calls made: (1) the trait holds only what the store uses: put, replacing or only if absent; a streamed write that takes its key when it completes and removes its temporary file if it is dropped unfinished; copy-if-absent; whole, ranged and streamed reads; metadata; delete; and a listing under a prefix; (2) the `s3` backend implements the same trait when it is built, on a client that does not bring in `chrono`, not yet chosen; (3) the `fs` backend keeps the directory form `object_store` gave it, so an existing store is read unchanged: each key segment percent-encoded with `object_store`'s character set, `.` and `..` encoded whole, writes made under `{path}#{n}` and renamed or hard-linked into place, such a temporary name never listed, empty directories removed after a delete, and nothing fsynced, as `object_store` did not by default; a listing now decodes the segments it returns, so a stash key with an encoded character parses back to itself, where it parsed to its encoded form before; and a prefix deletion lists every object before it deletes any. The chapter text is 03 §8, §9.2.

Replaced text: 03 §8, §9.2.

### A18. The `json` type, signed uploads and hashes as hexadecimal

- **Date:** 2026-12-17
- **Source:** Direct: James, design discussion of 2026-12-17, decided (1) and (2); (3) is Claude's, while building `scatter-files`; confirmed by James, 2026-12-17
- **Change:** extends §2, §5
- **Summary:** Three additions for credential registries (0122 A8) and the upload record's first build. (1) The file-type registry gains `json`: `default = false`, attachment only, detected by a strict parse of the whole file as one JSON value, and allowed on a tenant with `credentials.registry` on whatever `files.types` says, so that a registry can store its signed credentials as uploads without the instance allowing JSON everywhere. (2) A client that signs an upload supplies every field of the content part and the server refuses a mismatch with what it computes from the bytes, so that no server-filled value enters a signed part (01 §2.4). (3) In the content part `sha256` and `sha1` are lowercase hexadecimal strings, because the JSON to CBOR mapping is structural and has no byte strings (01 §3.2), and `duration` is whole milliseconds, so that the part holds no float. The chapter text is 12 §1.3, §3.1.

### A19. How the file tables keep their counts

- **Date:** 2026-12-17
- **Source:** Direct: Claude, while building the file projection, 2026-12-17; confirmed by James, 2026-12-17
- **Change:** extends §20
- **Summary:** Five calls made in the file projection. (1) Hashes in `view.file`, `view.file_version`, `view.blob` and the two `ops` tables are lowercase hexadecimal text, as the upload record (A18) and the blob store's keys hold them, so no layer converts. (2) A hash's row of `view.blob` is recomputed from the version rows that name it, not incremented and decremented, so that a record applied twice leaves the same count; a count that reaches zero keeps its row with `refs = 0`. (3) `unreadable_since` is the time of the record that took the last readable reference, so a rebuild reproduces it. (4) The file projection moves `view.page`'s latest revision on, since an upload record is the page's revision and no text revision is written beside it. (5) A backup carries `ops.blob_delete`, so that an erasure whose bytes were still to go is finished after a restore, and leaves `ops.upload_stash`, whose entries expire in hours. The chapter text is 03 §4.9.

### A20. Where the upload pipeline ends, and what its stash counts

- **Date:** 2026-12-17
- **Source:** Direct: Claude, while building the upload pipeline, 2026-12-17; confirmed by James, 2026-12-17
- **Change:** amends §9; extends §5, §23
- **Summary:** Six calls made in `triplespace-files`. (1) The pipeline ends at the upload record's content part: it stashes, checks, warns and copies the bytes to their address, and the API crate appends the record, with the page's `create` on a first upload, in its own unit of work, as it appends a page edit; the write path, the permission checks, the batch and the edit-conflict answer stay in one place, and `triplespace-files` needs no edge to the ingest crates. (2) `triplespace-files` gains the edge to `scatter-log-postgres`, for the client the query layer's functions take. (3) The checks run when the bytes arrive and again when they are published, since a stashed file may be published under another name, and so another type. (4) A stash entry is not counted in `view.blob`, where §9 counted it: its bytes are under `stash/`, not at a content address, so no count protects or frees them, and the entry's own row and expiry do. (5) A file with no bytes is refused with MediaWiki's `empty-file`. (6) A stash key is the time, the process and a counter with the file's extension; it is a name and no secret, since an entry is read only by its own actor. The chapter text is 12 §3.1, §5.3 and 03 §8.

Replaced text: 12 §5.3.

### A21. What the upload API answers, and what a version row keeps

- **Date:** 2026-12-17
- **Source:** Direct: Claude, while building the upload API, 2026-12-17; confirmed by James, 2026-12-17
- **Change:** extends §5, §17, §20
- **Summary:** Eight calls made in `action=upload`, `action=filerevert`, `prop=imageinfo` and `GET /file/{title}`. (1) `files.max_size` is 100 MB where nothing sets it, MediaWiki's own default. (2) An upload needs `upload` and `edit`, `createpage` on a new title, and `reupload` over an existing file, or `reupload-own` where the caller uploaded the current version; the page's ACLs are enforced as an edit's are. (3) The same bytes as the current version are refused with `fileexists-no-change` whatever `ignorewarnings` says, as in MediaWiki. (4) The description page's text on a first upload is `text`, else the comment; `text` is ignored on an overwrite. (5) An upload record takes no base offset from the caller: an edit of the description page in the meantime is no conflict with a new version. (6) `filerevert` names a version by MediaWiki's archive name, the second it was uploaded in before `!`; a version whose bytes are hidden or erased cannot be named, and a revert to the bytes the file already has is `filerevert-identical`. (7) `view.file_version` keeps each record's time, uploader and comment, since no other projection reads upload records yet: uploads do not yet appear in recent changes, page history or the logs. (8) `GET /file/{title}` answers a file whose current bytes are hidden or erased as a missing one, gives `preferred` as the original until thumbnails exist, and adds `sha256`. The chapter text is 12 §3.1 and 03 §4.9.

### A22. How the media base answers, and how a site asset is named

- **Date:** 2026-12-17
- **Source:** Direct: Claude, while building the media routes and site assets, 2026-12-17; confirmed by James, 2026-12-17
- **Change:** extends §7
- **Summary:** Seven calls made in the file and asset routes and the settings check. (1) The media routes are served at the wiki's own origin under `/media`, the default `media.base_url`; a media base on another origin is the deployment's to route to the same handlers, and until signed URLs exist a request there, carrying no session, is served only what anyone may read. (2) A response to a caller with no identity is `public` with the long `s-maxage`; one a session opened is `private, max-age=86400`, since the hash makes the bytes immutable and the reader could read them. (3) A deleted file's versions are 404 to everyone from the media routes, the deletion group included, until signed URLs carry the check for them. (4) A recorded type the registry does not know is served as `application/octet-stream`, as an attachment. (5) A site asset is drawn by the site itself: it is served inline whatever its type, under the policy without `sandbox` that 12 §4.5 gave SVG assets. (6) A `site-asset` value resolves to the newest standing version of the titled file whose bytes have the pinned SHA-1, and the asset route names that version by its SHA-256 as every media route does; whether a version may be named is answered to the settings planner by the route that can read the tenant's files, so the command line, which cannot, refuses to set one, and an asset has no instance default, a file being one wiki's. (7) `siteinfo`'s `general` reports `uploadsenabled` and `maxuploadsize` where the server keeps a blob store, and `logo` and `favicon` as the asset URLs. The chapter text is 12 §4.1, §4.4 and §4.5.

### A23. The erase route takes upload records, and an erasure reaches the file tables

- **Date:** 2026-12-18
- **Source:** Direct: Claude, while fixing the findings of the daily review of 2026-12-18, 2026-12-18; confirmed by James, 2026-12-19
- **Change:** extends §9
- **Summary:** An upload record is a revision the erase route takes, as §9 and 12 §5.2 describe erasing a version. (1) By offset it may lose any of its `content`, `comment` and `attestation`, all three where none are named: its content is the version's hash, not an operation that sets a title, so it is not refused as structural, and no version is refused as the current one, since a file whose current bytes are erased answers as missing (A21). (2) Erasing a page by subject takes its upload records with its page records. (3) An erasure made while the views stand writes the version's row of `view.file_version` and the page's row of `view.file` again from the erased record, as a rebuild derives them: an erased content part names no hash, so the media route and `prop=imageinfo` stop finding the bytes; an erased attestation or comment leaves the row without its uploader or summary. (4) Where that brings a hash's count to zero, the erasure queues a row of `ops.blob_delete` with reason `erase`, keyed by scope and hash; a rebuild queues nothing. The job that drains `ops.blob_delete`, re-checks the count and destroys the bytes and thumbnails is still not built. 12 §5.2, §5.3; 01 §5.1.

Replaced text: none.

### A24. A version's media response is tagged by its record, its page and its tenant

- **Date:** 2026-12-18
- **Source:** Direct: Claude, while fixing the findings of the daily review of 2026-12-18, 2026-12-18; confirmed by James, 2026-12-19
- **Change:** amends §7
- **Summary:** A public media response's `Cache-Tag` adds `record:{partition}:{offset}` of the version's upload record, `page:{page id}` of its file page and `tenant:{slug}` to `blob:{scope}:{h}` and `file:{tenant}:{page id}`, since those three are what hiding or erasing a version, deleting its page and making the wiki private already queue, and nothing queued the other two, so such a change left a public copy at the proxy for up to 30 days. A version's file page is the subject of its upload record for these purges, as an activity row would make it: hiding or erasing a version bumps the page's generation and queues its tag, which `prop=imageinfo` answers carry. A purge of the `blob:` and `file:` tags themselves is still not built. 12 §4.4.

Replaced text: 12 §4.4.

### A25. How bytes are destroyed, swept, carried and verified

- **Date:** 2026-12-18
- **Source:** Direct: Claude, while building destruction for blobs, 2026-12-18; confirmed by James, 2026-12-18
- **Change:** extends §9, §14; amends §20
- **Summary:** Nine calls made in the job that destroys bytes, the sweeps, and blobs in bundles and `verify`, on top of A23, which made the erase route take upload records and queue the hash. (1) The rule that a version's bytes go only for `legal` or `privacy` is enforced on both erase routes (`ts-erase-reason`). (2) The erasure also queues the purge of the hash's L2 tag, `blob:{scope}:{h}`, in its own transaction. (3) A hash no version names has no row in `view.blob`, where A19 kept one at `refs = 0`: a rebuild cannot derive a row for a hash the log no longer holds, and the two must agree; the erasure queues the hash where no row counts it, and `state` is unused. (4) The job's lock is a transaction-scoped advisory lock on the scope and hash, which an upload also takes before appending its record and holds until it commits; an upload that finds its bytes just destroyed fails with `ts-upload-raced`. The job leaves a hash queued while the file projection is behind its partition. (5) One worker in the server drains the queue as it fills and runs, hourly, the stash's expiry and the orphan sweep; the sweep deletes unreferenced content-addressed objects and stash objects with no entry once older than `files.orphan_grace`, does nothing while the file projection is behind, leaves jobs' output, and reports stray paths without deleting them. (6) A bundle's `blobs/` is a blob store, `blobs/{scope}/sha256/…`, not `blobs/sha256/…`: scopes are an isolation boundary and stay apart, and one code path copies and verifies either store. Its list is `blobs.txt`, made from the bundle's own records, so an export carries nothing of a withheld version. A backup defaults to `list`, an export to `omit`. (7) `restore --blob-dir` copies the carried bytes, hashing each; `restore-blobs` is that step alone; a restore with no store named warns and does not fail. (8) `verify` checks a bundle's files at level 2, at `--blobs presence|full`; a running instance is checked by a command of its own, `verify-blobs`, which reads the log and not the views, and treats orphans and strays as findings, not failures. (9) A call made here and withdrawn: refusing by record the content of the version a reader is being served. A23 (1) refuses no version as the current one, was merged first, and stands. Not built: expunge, takedown, reclamation, thumbnails, and the removal forms in the UI. Chapter sections changed: 12 §5.2, §5.3, §9; 03 §4.9; 01 §8.2, §8.3.
- **Replaced text:** 03 §4.9; 12 §5.3; 01 §8.2, §8.3.

### A26. An erased tenant's blob scope goes whole

- **Date:** 2026-12-19
- **Source:** Direct: Claude, while fixing tenant erasure's leftover blob scope (Dec 19 review), 2026-12-19; unconfirmed
- **Change:** extends §9, §14
- **Summary:** Erasing a tenant deletes its blob scope's rows of `view.blob` and `ops.blob_delete`, which have no `tenant` column and so escaped the deletion of every row the tenant has, and the blob worker's hourly sweep deletes the scope whole for each tenant whose `tenant:` record says `erased`, once no count, version or stash entry names the scope. The provisioner has no blob store, so the bytes are the worker's; the sweep found tenants only by their `pages` partitions, which erasure drops, and a queued hash found a stale count and was kept. The scope goes at once, with no `files.orphan_grace`, and with it the job output and thumbnails the orphan sweep leaves, since nothing of the tenant is left to name them; a tenant given the slug again names the scope, and stops it. Chapter text: 12 §5.3, 08 §6.6.

### A27. A public export carries no bytes and withholds file versions as the public sees them

- **Date:** 2026-12-19
- **Source:** Direct: Claude, while fixing the public export's file versions (Dec 19 review), 2026-12-19; unconfirmed
- **Change:** extends §14
- **Summary:** `triplespace export --scope export` refuses `--blobs include`, since public dumps omit bytes (§14), where A25 (6) let an export carry them when asked. An export decides an `upload` record by its page, as it decides a page record with no activity row, so a version of a deleted or restricted file page is withheld whole, and by its version's own visibility bits and its uploader's hidden name, which withhold the content, comment or attestation, as an activity row's do; upload records have no activity row, so before this no version was withheld and the list named the bytes of hidden and deleted versions. Chapter text: 12 §9.

### A28. Hiding or erasing a version queues all of its tags

- **Date:** 2026-12-23
- **Source:** Direct: Claude, while building 0127 §2, 2026-12-23; unconfirmed
- **Change:** amends §7, §9
- **Summary:** Hiding or erasing a file version queues the purge of all four tags its media answers carry: its bytes', its file's, its record's and its page's. A version is one subject of 0127 §2, and what hides or erases a subject queues the tags that an answer about it carries, from the one function both use (0127 A4). A24 left the `blob:` and `file:` tags queued by nothing, and A25 had an erasure queue the hash's tag only when it took the last reference to the bytes; an answer was reached all the same, by its record's and its page's tags, so what changes is that the two file tags are now queued, at the cost of fetching again the file's other versions and other files of the same bytes. Chapter text: 12 §4.4, §5.3.

Replaced text: 12 §4.4, §5.3.

### A29. An erased tenant's scope is queued, and a new use of its slug waits for it

- **Date:** 2027-01-01
- **Source:** Direct: Claude, while building the rule that an address is used once, 2027-01-01; unconfirmed
- **Change:** amends §9 (A26)
- **Summary:** The erasure of a tenant that may have left anything in the blob store adds a row to `ops.blob_delete` with the scope and an empty hash, and no new tenant is given the slug (0111 A6) until the blob worker has taken the row away. A26 left the scope to the hourly sweep and let a new tenant's files stop it, which would have kept the erased tenant's files for ever under the new tenant's name. The queue already had the scope, the attempts and the worker, so no table was added. The worker empties the scope at once, and takes the row off once it finds the scope empty three minutes or more after the erasure, since an export job that was running may store its file for up to two after its last sign of life; it then notifies the provisioner. Whether the tenant may have left anything is asked before its rows are deleted: a file, a stashed upload, an object already queued, an export job, or views that are behind. Where there is nothing no row is written, so an instance with no blob store does not wait. An instance whose wiki had files waits for as long as no server runs with the blob store; taking the slug before that would leave the files. Tenants erased before this get a row from migration `0111_erased_scope`, since the database does not say whether they had files: there, a slug is taken again once a server has run. A restore of a backup written before that migration runs it again once the log is back. The worker and the making of a tenant take one lock, and the worker leaves a scope alone while a tenant with the slug has partitions. Chapter text: 12 §5.3; 03 §4.9; 08 §1.4, §6.6.

Replaced text: 12 §5.3, that a new tenant given the slug stops the sweep by naming the scope.

### A30. A restore is refused where it would leave a backup's files behind unasked

- **Date:** 2027-01-01
- **Source:** Direct: James, ticket SCA-750, 2027-01-01, choosing among options put to him; that `--without-blobs` wins over `--blob-dir` is Claude's, while building it, 2027-01-01; confirmed by James, 2027-01-01
- **Change:** amends §14 (A25)
- **Summary:** `triplespace restore` refuses a backup that carries files' bytes unless it is given `--blob-dir` or `--without-blobs`, before the database is touched. A25 (7) had it warn and succeed, the one place a backup's files could be left behind without a failure. Not chosen: keeping the warning, which a script does not read, and taking the server's default directory, which would write to a place nobody named. The flag is the files' `--without-private`, and `restore-blobs` copies them later. Given both, `--without-blobs` wins and nothing is copied, since the directory may come from `TRIPLESPACE_BLOB_DIR`, which the server's environment sets; refusing the pair would leave such an operator no way to pass the flag. A backup that lists its files without their bytes, one that has none, and one whose `blobs/` is gone (0103 A24) are restored as before. Chapter text: 12 §9; 01 §8.2.

Replaced text: 12 §9, 01 §8.2.
