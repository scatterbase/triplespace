# Record and payload shapes

What `scatter-log` writes, byte for byte. The ADRs fix the record format (0006 §2–3, 0015
§1–2), name every payload type (`docs/registry/graphs.toml`) and say what each carries;
this document fixes the field names and shapes, which the ADRs leave to the crates. It is
the contract the log's test vectors are generated from. **Changing anything here after
the first instance is a format version** (header field 0).

Companion: [payloads-actors.md](payloads-actors.md) holds the six actor-side payloads
(`actor`, `link-account`, `membership`, `block`, `key`, `acl`), and
[wikibase-compat.md §3](wikibase-compat.md) the entity JSON that change sets carry.

## 1. Encoding

Every record, header and part is **core-deterministic CBOR** (RFC 8949 §4.2.1): shortest
integer and length encodings, definite lengths only, map keys sorted bytewise by their
encoded form (for text keys that is shorter first, then by UTF-8 bytes), no duplicate
keys, no tags, no floats where an integer will do, and floats in the shortest width that
round-trips (half, single or double; NaN is `f97e00`). JSON maps onto it structurally
(0006 §2): strings are text strings, JSON numbers are integers or floats as JSON typed
them (`51` is an integer, `51.0` a float; a float is parsed correctly rounded, never
approximately), objects are maps with text keys, `true`/`false`/`null` are the simple
values. The decoder is strict: a record whose re-encoding differs from its bytes is
rejected. Test vectors for this section and §2 are in [vectors/log-v1.json](vectors/log-v1.json),
checked by `vectors/check.py` and by `scatter-log`'s tests.

Conventions this document uses throughout:

- **Optional fields are absent, never `null`**, except where a shape says `or null`.
- **No text holds U+0000** (0006 A85): no store appends a record with one.
- **Times** are integers, microseconds since the Unix epoch, UTC (header field 3's unit).
  Upstream times a provider gave as strings are kept as the provider's string.
- **IDs** are the prefixed forms of 0017 §1 (`Q5`, `WDQ42`, `domain:example.org`),
  written as text. Page IDs and offsets are integers. Statement GUIDs are text.
- **Hashes** are 32-byte byte strings in CBOR; this document shows them as `<32 bytes>`.
- **Field names** are `snake_case` except where a Wikibase or MediaWiki name is being
  carried through (`numeric-id` never is; `snaks-order` inside entity JSON is).

## 2. The record

### 2.1 Header

A CBOR array of ten elements (0006 §3; 0015 §2). It is what the Merkle tree commits to,
and it never contains personal data.

```
[ 1,                      # 0  format version
  12345678901234567890,   # 1  partition: 64 random bits; 0 is the instance config partition
  41,                     # 2  offset in the partition, gapless from 0
  1790000000000042,       # 3  appended_at, µs since the epoch, UTC
  "scatter:v0/changeset", # 4  payload type
  "Q6",                   # 5  key: an identifier or null, never content
  <32 bytes>,             # 6  body commitment
  900,                    # 7  revision ID or null
  null,                   # 8  log ID or null
  12 ]                    # 9  page ID or null
```

Fields 7–9 are assigned in the appending transaction, before the leaf hash. Revision IDs
are `provider_number << 40 | n` (0015 §2); the instance's own are provider 0.

### 2.2 Body

A CBOR array of parts; every Triplespace payload type has at least three, in this order,
and a type may declare more after them:

| # | Part | Holds |
|---|---|---|
| 0 | `content` | The payload (§3–9) |
| 1 | `comment` | The edit summary or reason, one text string, or `null` |
| 2 | `attestation` | Who is responsible and how (§2.3) |

The parts a type adds follow from index 3, and are named with the type (§6, §7, §9).

Each part is `[salt, bytes]`: a 16-byte random salt and the part's canonical CBOR as a
byte string. An erased part is `[null, leaf]`, the leaf being the 32-byte hash the part
had. A part a reader may not read is written the same way in what that reader is given
(01 §8.2). The salt goes with the part in both cases, so the leaf confirms no guess at it,
however short the part is.

```
leaf_i     = SHA-256(0x04 ‖ i ‖ salt_i ‖ bytes_i)        i as one byte
commitment = SHA-256(0x02 ‖ leaf_0 ‖ leaf_1 ‖ … ‖ leaf_{n-1})   → header field 6
content    = SHA-256(0x03 ‖ bytes_0)                      the content hash, for dedup and cursors
preimage   = SHA-256(0x05 ‖ SHA-256(0x03 ‖ bytes_0) ‖ SHA-256(0x03 ‖ bytes_1))   what a client signs
```

The Merkle tree over headers is RFC 6962 with SHA-256: leaf `0x00 ‖ header bytes`,
node `0x01 ‖ left ‖ right`. `0x06` is the instance attestation's signature preimage
(0040 §3), and `0x07` a recovery signature's, `SHA-256(0x07 ‖ code ‖ entry)` over the
tenant's issuer code and a `recovery-key`, `continuation` or `continuation-cancel` entry
without its `signatures` (0081 §2; 01 §3.3). No other tags exist.

### 2.3 Attestation

A map. The ordinary form:

```json
{"actor": "local:42"}
{"actor": "local:43", "job": 17, "tags": ["OAuth CID: 12"]}
{"actor": "local:43", "job": 17, "signature": {"key": "…z-base-32…", "alg": "ed25519", "sig": <64 bytes>}}
{"actor": "local:9", "evidence": <bytes>}
```

| Field | Meaning |
|---|---|
| `actor` | The actor key (0007 §1). For an upstream record, the upstream actor's key; for a revision whose user upstream hid, absent, with `hidden: true` |
| `job` | The job ID whose run wrote this record (§7); absent for an interactive edit |
| `tags` | Change tags (0030 §5): registered tag names, and consumer tags `OAuth CID: {id}` (0025 §4) |
| `signature` | A client signature over the preimage of §2.2 by the actor's current key (0015 §1, 0024 §4); `key` is the key ID |
| `evidence` | A fediverse post's signed remote activity, as received bytes (0022 §8) |
| `hidden` | `true` when upstream hid the user (0007 §5); then `actor` is absent |
| `reverts` | What the record takes back: the first and last offsets, in the record's partition and under its key, of the run of records it reverts. On the first record of a rollback (0117 §1) and of each inverse a job revert writes (0104 §3). Minted by the appending transaction |

The **instance attestation**, written only by the server for records the instance writes
into a tenant on its own authority (0015 §1; 0040 §3):

```json
{"actor": "instance:scatter",
 "authority": {"partition": 7, "offset": 3, "leaf": <32 bytes>},
 "job": 17,
 "binding": true,
 "signature": {"key": "…instance key ID…", "alg": "ed25519", "sig": <64 bytes>}}
```

`authority` names the instance record (an expunge, a template, a global filter's block)
the act cites; `binding` is `true` for a prerogative and `false` for a provision (0040 §3,
§5–6: a prerogative is an act that binds, and whether it binds is the whole distinction,
so the field is the boolean and not a kind name); the signature is by
the instance key over `SHA-256(0x06 ‖ content_hash ‖ comment_hash ‖ authority)`, where
`authority` is the canonical CBOR of that map. A submitted record carrying one is refused
with `ts-prerogative`. A tenant's late copy of a rotation (§4) also carries **`since`**, an
integer: the µs time at which the instance rotated to the key, which the signature does not
cover (0006 A73).

## 3. `scatter:v0/changeset`

One record per operation, in the `local`, `mirror/{provider}` or `pages` partition,
keyed by its subject: the entity ID, or for a page's statements the page ID in decimal
(0038 §1). The content is the operation object. The NDJSON wire format of 0002 §8.7 is
the same object per line, under a `{"job": …}` first line; the differences between wire
and record are noted per operation (wire-only fields are resolved before the append).

Every operation has `op` and a subject, `id` (an entity) or `page` (a page ID):

| `op` | Partition | Subject | Fields |
|---|---|---|---|
| `put` | mirror | `id` | `entity`, `upstream`, `prev_upstream`, `first_seen`, `size`, `prev_size`, `changes`, `delta` |
| `tombstone` | mirror | `id` | `upstream` |
| `redirect` | mirror, local | `from` (the key) | `to` |
| `create` | local | `id` (allocated) | `entity`; `match`, `via` when it came from a `create-or-add` |
| `adopt` | local | `id` | `entity` or `redirect` (neither when `withheld` has `content`), `source_revid`, `source_parentid`, `source_time`, `source_pageid`, `minor`, `withheld` |
| `add` | local, pages | `id` or `page` | `labels`, `descriptions`, `aliases`, `claims`, `sitelinks`, `references`, `qualifiers`; `match`, `via`, `overwrite` when it came from a `create-or-add` |
| `remove` | local, pages | `id` or `page` | `statements`, `labels`, `descriptions`, `aliases`, `sitelinks`, `references`, `qualifiers`, `link` |
| `override` | local | `id` | `statement`, `rank`, `suppress` |
| `retain` | local | `id` | `policy` |
| `convert` | local | `id` (the foreign ID) | `local` |
| `same-as`, `different-from`, `equivalent-property` | local | the highest-ranked member (the key) | `ids` |

### 3.1 Mirror operations

```json
{"op": "put", "id": "WDQ42", "entity": {…canonical JSON…},
 "upstream": {"revid": 2148573921, "time": "2026-09-30T12:00:00Z", "pageid": 138},
 "prev_upstream": {"revid": 2148570000}, "first_seen": 1780000000000000,
 "size": 48211, "prev_size": 47990,
 "changes": {"claims": {"P31": {"added": 1, "removed": 0, "changed": 0}},
             "labels": {"de": {"added": 0, "removed": 0, "changed": 1}},
             "sitelinks": {"enwiki": {"added": 0, "removed": 0, "changed": 1}}},
 "delta": {…}}
{"op": "put", "id": "OAW123", "entity": {…}, "upstream": {"version": "2026-08-30"}, "size": 2210}
{"op": "tombstone", "id": "WDQ77", "upstream": {"revid": 2148580000, "time": "…"}}
{"op": "redirect", "from": "WDQ99", "to": "WDQ42", "upstream": {"revid": 2148581000}}
{"op": "hold", "id": "WDQ13"}
{"op": "hold", "id": "WDQ13", "release": true}
```

- `entity` is the entity's canonical JSON in the **storage form**: `numeric-id` dropped,
  and `hash` present only where the ingest guard kept upstream's (0006 §2). IDs are in the
  provider form (`WDQ42`), rewritten by the adapter.
- `upstream` names the upstream version: `revid` (an integer; it is also header field 7's
  `n`) and `time` for a provider with revisions; `version` (the provider's own string, a
  dump date or `updated_date`) for one without; and `pageid`, the upstream page ID, where
  the provider publishes one (an integer; it is also header field 9's `n`, so the header's
  page ID can be recomputed from the record alone, 0015 A64). `prev_upstream` has the same
  shape. A `redirect` carries `from`'s page ID, which stays the retired ID's; a `tombstone`
  from a follower that read the deletion, not the page, has none and keeps the key's.
- `first_seen`, `size`, `prev_size`, `changes` and `delta` are 0012 §2.2; `changes` maps
  `claims` by property, `labels`/`descriptions`/`aliases` by language and `sitelinks` by
  site to `{added, removed, changed}` counts; `delta` is the statement-level difference
  and is present only under `sync_deltas: full`. In bootstrap mode all five are absent.
- A keyed entity's mirror contribution is cleared with a `put` whose `entity` is the empty
  state, never a `tombstone` (0002 §5).
- A `put` whose `id` is a keyed ID the upstream item was mapped onto (0009 §9) carries
  `upstream_id`, the provider's own item ID (`"upstream_id": "Q9"`), and, when upstream
  merged other items into it, `upstream_aliases`, their IDs in ID order
  (`"upstream_aliases": ["Q6"]`; absent when empty, 0009 A13). Together they are what the
  `keyed_map` index records: the newest `put` under a key decides all of the key's rows,
  the owner and its aliases, and moves any of those items' rows held under other keys. A
  clearing `put` (the empty state, no `upstream_id`) removes the key's rows.
- A `hold` holds its entity's key in the mirror, and with `release` lets it go
  (architecture 01 §5.4; 0002 A53): while a key is held no sync writes it. Unlike every
  other operation its record carries **no header key**, no revision ID and no page ID: it
  is about the key and is no state under it, so it moves no cursor and compaction leaves
  it. The comment part holds the public reason. It is written by an operator's takedown
  and its release alone, and is refused on the wire.
- An upstream revision belongs to one page, so a mirror `put` claims its `revid` (and the
  record's revision ID, 0013 §6) only the first time that revision is recorded. A state
  re-written at a revision already recorded, because the mapping moved rather than the
  item (an alias added, a key gained or lost, a value pointing at an item that moved),
  carries no `revid`; its `version` is `{revid}+{job version}` (`"56+20261004"`), which
  later syncs read as that revision (0009 A13).

### 3.2 Local writes

```json
{"op": "create", "id": "Q900001", "entity": {…}}
{"op": "create", "id": "Q900002", "entity": {…}, "match": {"P356": "10.1234/x"}, "via": "create-or-add"}
{"op": "add", "id": "Q5", "claims": {…}, "match": {"P356": "10.1234/y"}, "via": "create-or-add"}
{"op": "add", "id": "Q5", "entity": {…}, "match": {"P356": "10.1234/y"}, "via": "create-or-add", "overwrite": true}
{"op": "adopt", "id": "Q6", "entity": {…}, "source_revid": 41877, "source_parentid": 41002, "source_time": "2026-09-20T14:02:11Z", "source_pageid": 12, "minor": true}
{"op": "adopt", "id": "Q9", "redirect": "Q6", "source_revid": 41880, "source_parentid": 41100, "source_time": "2026-09-20T14:05:30Z", "source_pageid": 15}
{"op": "adopt", "id": "Q11", "withheld": ["content", "attestation"], "source_revid": 41901, "source_parentid": 41890, "source_time": "2026-09-21T08:00:00Z", "source_pageid": 18}
{"op": "add", "id": "Q5", "claims": {"P50": [{…statement…}]}, "labels": {"fr": "Exemple"}, "aliases": {"en": ["Ex"]}}
{"op": "add", "id": "WDQ42", "references": {"WDQ42$C13E7A23-…": [{"snaks": {…}, "snaks-order": ["P248"]}]}}
{"op": "add", "page": 1234, "claims": {"P40": [{…}]}}
{"op": "remove", "id": "Q5", "statements": ["Q5$A8C2D6D3-…"], "labels": ["fr"], "aliases": {"en": ["Ex"]}, "sitelinks": ["enwiki"]}
{"op": "remove", "id": "WDQ42", "references": {"WDQ42$C13E7A23-…": ["eaf0a11b92f297234266b31f9331c3ebcfe09c1e"]}}
{"op": "remove", "id": "Q456", "link": {"op": "same-as", "ids": ["Q456", "OAW123"]}}
{"op": "override", "id": "OAW123", "statement": "OAW123$2F1C…", "rank": "deprecated"}
{"op": "override", "id": "OAW123", "statement": "OAW123$2F1C…", "suppress": true}
{"op": "retain", "id": "WDQ123", "policy": "retain"}
{"op": "convert", "id": "WDQ123", "local": "Q456"}
{"op": "same-as", "id": "Q456", "ids": ["Q456", "OAW123"]}
{"op": "different-from", "id": "Q1", "ids": ["Q1", "OAW7"]}
{"op": "equivalent-property", "id": "P12", "ids": ["P12", "WDP585"]}
{"op": "redirect", "from": "P12", "to": "WDP585"}
```

- **`create`** is strictly creation (0002 §8.2, A19): on the wire it carries `ref` (`$w1`)
  and no `id`; the server mints the ID, rewrites every `$ref` in the batch, and the record
  carries `id` and no `ref`. It never writes to an entity that exists; a keyed entity,
  which exists by its key, takes `add`.
- **`create-or-add`** is the wire operation that carries a `match` key (0002 §8.5). It is
  never a record: the server resolves it and appends what happened, a `create` when
  nothing matched or an `add` keyed by the matched entity when something did, each
  carrying `match` and `via: "create-or-add"` so the log says what was asked as well as
  what was done. With `overwrite: true` and `baserevid`, the revision it replaces, the
  matched entity's state is replaced: the record is an `add` carrying the whole `entity`
  and `overwrite: true`, which a projection applies as a replacement. An `overwrite` that
  matches an entity and carries no `baserevid` is refused (0002 §8.2, A50).
- **`adopt`** is 0035 §3 exactly; `source_time` is the source's own string.
- **`add`** merges: a term per language (`labels`/`descriptions` as `{lang: value}`,
  `aliases` as `{lang: [values]}`), statements under `claims` in Wikibase's statement
  shape, `sitelinks` as `{site: {title, badges, url}}`, with `url` only where the site and title do
  not give it (0026 A12), and `references` or `qualifiers` onto an
  existing statement by GUID. Terms are also how a local term overrides a mirrored one,
  since the local graph wins (0002 §3); `override` is for statements only.
- **`remove`** retracts local assertions by GUID, language, alias value, site, reference
  hash, or qualifier hash; `link` retracts a `same-as`, `different-from`,
  `equivalent-property` or `redirect` by repeating it. A redirect's is keyed by its `from`,
  which `id` must equal (0004 A32).
- **`override`** carries one of `rank` (`preferred`, `normal`, `deprecated`) or `suppress`
  (`true`); a later override on the same statement replaces it. The subject is the
  statement's entity; the record is keyed by it. On the wire `id` may be omitted, as the
  0002 §8.7 sketch does; the server fills it from `statement`.
- **`retain`**: on the wire a bulk `{"op": "retain", "ids": […], "policy": …}` fans out to
  one record per entity. `policy` is `cascade`, `orphan` or `retain`.
- **`convert`**: `local` is the minted ID; the record is keyed by the foreign ID, and the
  `same-as` it implies is written as a second record keyed by `local`.
- **`same-as`** and the other links are keyed by their highest-ranked member under the
  provider order of 0004 §4 (a keyed member first, then a local one, then providers in the
  instance's order): `id` names it and `ids` lists both. The key is the record's
  identifier for compaction and erasure, not the cluster's canonical ID, which the
  resolved view computes from the same order and which can change as members come and go.
  On the wire `id` may be omitted, as the 0004 §9 and 0009 §10 sketches do; the server
  fills it. An `id` that is given must be the highest-ranked member.
- **Temporary handles** (`$w1`; 0002 §8.5) are `$` followed by letters, digits or `_`, and
  are replaced only in ID positions: `id`, `ref`, `to`, `from`, `local`, `property`, the
  members of `ids` and `badges`, the keys of `claims`, `qualifiers`, `snaks` and `match`,
  and the `id` of an entity value. A label or string value that starts with `$` is text.
  The `entity` of a `create` or `create-or-add` carries the handle as its `id` on the wire;
  the server replaces it with the minted or matched ID.

### 3.3 Base revision

A local write's `baserevid` (0006 §8) is a request field, checked against the newest
record for the key before the append; it is **not** content and is not stored. The
record's own place in history is its offset and header field 7. A `create-or-add` with
`overwrite` carries its own `baserevid` in the operation, since a batch has no request
field per line; it is checked the same way and is not stored either (0002 A50).

### 3.4 Keyed subjects and `scatter:v0/keyed-surrogate`

A keyed entity's records (`domain:example.org`) are keyed in the header by its
**surrogate**, `{type}#{n}` (`domain#17`), never by the key (0009 §7); the content names
the entity by its ID as every operation does. The `#` keeps a surrogate key from being
any entity ID. The mapping from surrogate to key is its own record, in the **instance
`log`**, keyed by the surrogate and appended before the first record under it:

```json
{"keyed_type": "domain", "surrogate": 17, "key": "example.org"}
```

Erasing its content leaves the surrogate with no key (0009 §7). `view.keyed_surrogate` is
projected from these records at the instance tenant.

## 4. `scatter:v0/config`

In the instance and tenant `config` partitions, keyed `{kind}:{code}`. The content is the
entry; `null` retires it. Two kinds belong to the log itself:

```json
{"kind": "key", "key_id": "…z-base-32…", "alg": "ed25519", "public_key": <32 bytes>}
{"kind": "key", "key_id": "…z-base-32…", "alg": "ed25519+ml-dsa-44", "public_key": <1344 bytes>}
{"kind": "graph", "name": "mirror/wikidata", "kind_of": "source", "scope": "tenant",
 "history": "latest", "integrity": "hashed", "export": "public",
 "partition": 12345678901234567890, "segment_exponent": 16, "hash": "sha-256",
 "payload_types": ["scatter:v0/changeset", "scatter:v0/erase"]}
```

- `key:` — offset 0 of partition 0 is the instance's first key (0006 §6). `alg` is `ed25519`,
  or the hybrid `ed25519+ml-dsa-44`, whose public key is the Ed25519 key followed by the
  ML-DSA-44 key and whose signature is the two signatures in that order, both of which
  must verify (0125 §1, §2; not built: this version writes and accepts `ed25519` alone). A rotation is a
  later `key:` record whose **attestation** carries a `signature` by the *previous* key
  over the new record's preimage; a tenant move is such a rotation naming the new
  instance's key, with `final_checkpoint` (the tenant's last checkpoint, as text) in the
  content (0018 §10). Each tenant `config` begins with a copy of the current `key:` record
  and receives every later one (0018 §2). One it missed is appended later, with the
  instance record's content, comment, authority and signature and, in the attestation,
  `since`: the instance record's `appended_at` (0006 A73). **The chain is therefore read by
  signatures and not by offsets**: from the first record, the next is the one the key just
  named has signed, and a `key:` record left over is an error.
- `graph:` — the registry row of `graphs.toml` with the instance's values filled in: the
  partition ID, the segment exponent *k* of a `hashed` partition, and the hash function
  (`sha-256`; the only value this version defines). `kind_of` carries the TOML `kind`
  because `kind` is the config kind. For `per_provider` and `per_repo` graphs the `name`
  is the instantiated one (`mirror/wikidata`). The `graph:` record precedes the
  partition's first record; `graph:config` is offset 1 of partition 0.

The instance-scope kinds of 0018 §3 and 0046 §2:

```json
{"kind": "tenant", "slug": "librarybase", "base": "https://librarybase.org", "adopted_from": "https://librarybase.org/", "provider": {"code": "LB", "number": 2}}
{"kind": "alias", "old_host": "domains.wikibase.cloud", "base": "https://internetdomains.wiki", "date": 1760000000000000}
{"kind": "primary", "slug": "librarybase"}
{"kind": "primary", "slug": "example", "offer": {"partition": 0, "offset": 211}}
```

Every other kind's entry is **the registry row as JSON**, with the TOML field names, and
is defined with the crate that embeds that registry: `provider` (`providers.toml`,
`scatter-providers`), `issuer` (`issuers.toml`), `group` (`groups.toml`, with `scope`
for a global group), `tenancy` (one switch: `{"kind": "tenancy", "value": "any"}`),
`keyed-type`, `resolver`, `notation-scheme`, `namespace` (for a registered number, `name`
and `aliases` give the tenant's local name and its other names, 0008 A37; for a number of the
tenant's own, the row with `namespace_kind` for the row's `kind`, 0008 A54), `thread-status`,
`content-model`, `special-page`; `site` is `{"kind": "site", "value": …}` with the
setting's own scalar or object; `role`, `reconcile`, `providers`,
`view-pin`, `template`, `provider-readers`, `federation-policy`, `consumer`,
`consumer-policy`, `tag`, `category-mapping`, `page-repo` and `reports` take the shapes
their ADRs list, written down with the crate that first reads them. The `kind` field is
always present in the content so a record is self-describing without its key.

## 5. `scatter:v0/logevent`

In the tenant `log`, the instance `log` and the provider logs `log/{provider}` (0011 §3),
keyed by the target's identifier (an entity ID, a keyed entity's surrogate, a page ID, an
actor key, a job ID) or `null`.

```json
{"type": "patrol", "action": "patrol", "time": 1790000000000000,
 "target": {"kind": "record", "partition": 7, "offset": 41, "revid": 900}}
{"type": "job", "action": "start", "time": 1790000000000000, "target": {"kind": "job", "id": 17},
 "params": {"source": "https://librarybase.org/", "version": "librarybase-20260928.json.gz", "mode": "adopt", "graph": "local", "adapter": "scatter-adapter-wikibase 0.1.0", "args": {…}}}
{"type": "job", "action": "finish", "time": 1790000001000000, "target": {"kind": "job", "id": 17},
 "params": {"counts": {"created": 0, "merged": 0, "unchanged": 0, "rejected": 3, "adopted": 349982},
            "hash_mismatches": {"time": 2}, "checkpoint": "librarybase.org/log/local\n350103\nBASE64ROOT\n\n— librarybase.org/log/local SIGNATURE\n",
            "sweep": {"count": 0, "threshold": 1000},
            "rejects": [{"line": 4, "match": {"P356": "10.1234/x"}, "reason": "ts-invalid-key"}]}}
{"type": "job", "action": "fail", "time": …, "target": {"kind": "job", "id": 17}, "params": {"error": "ts-adopt-not-empty"}}
{"type": "job", "action": "revert", "time": …, "target": {"kind": "job", "id": 17}, "params": {"by": 18}}
{"type": "job", "action": "interrupt", "time": …, "target": {"kind": "job", "id": 17}, "params": {"by": 19}}
{"type": "delete", "action": "delete", "time": 1700000000000000, "upstream_logid": 123456,
 "target": {"kind": "entity", "id": "WDQ77"}, "params": {}, "visibility": 0}
```

| Field | Meaning |
|---|---|
| `type`, `action` | MediaWiki's log type and action strings |
| `time` | The event's time at its source |
| `target` | `{kind, …}`: `entity {id}`, `page {id}`, `actor {key}`, `job {id}`, `record {partition, offset, revid?}`, or `null` when hidden or unresolvable (0011 §3) |
| `upstream_logid` | Provider logs only |
| `params` of a `job/start` | `source`, `version` (or `snapshot`), `mode`, `graph`, `adapter` and `args`, the job line's fields (§3) plus the adapter version; `view.job` is projected from them. The submitter's `summary`, or a revert's or a Nuke's `reason`, is not among them: it is the record's comment part, which the job's page shows and the log does not (0126 A60; 0118 A35) |
| `params` of a `job/finish` | `counts` by outcome (`created`, `merged`, `unchanged`, `rejected`, and where non-zero `adopted`, `tombstoned`, `cleared` — keyed entities and `deletion = clear` entities cleared with an empty `put` —, `other`, and an adoption's `erased`: those of the `unchanged` it passed over because of an erasure here, 0035 A17), `hash_mismatches` by value type (0011 §6.3), `checkpoint` (the signed note, whose second line is the tree size), `sweep` (`count`, `threshold`) for a `snapshot` job, `rejects`: the first 100 rejected lines, each `{line, match?, reason}`, for the job page (0010 §9), the full rejects file being the job's own (`triplespace sync` prints every reject and writes them with `--rejects`) — a mirror sync has no batch lines, so its rejects are numbered in arrival order and `reason` opens with the upstream ID (`Q21: … is not a valid domain key`, 0009 §9); an adoption adds `floors` (0035 §4) and `accounts`, the actor records it wrote |
| `params` of a `job/fail` | `error`: the refusal code or message |
| `params` of a `job/interrupt` | `by`: the later load of the same source and graph that found this job still running, its process dead (0011 A36) |

The performer, local or upstream, is the attestation's `actor` and nowhere else, so that
hiding the user (0015 §4: erase the attestation part) touches nothing in the content.
| `params` | The typed parameters of 0011 §7, by type; unrecognized upstream parameters are kept under `raw` as given, minus names (0011 §6.2) |
| `visibility` | Provider logs only: the bits as upstream last reported them |

Jobs (0011 §6.3) are `type: job` events keyed by the job ID the instance mints: `start`
holds everything 0002 §8.3 lists (`source`, `version`, `mode`, `graph`, `adapter`,
`args`; an instance job's live in the instance `log`); `finish` holds the counts by
outcome, `hash_mismatches` by value type (0006 §2), and the checkpoint written at the end
as its signed-note text; `fail` holds the error code; `revert` names the reverting job.
The comment part carries the reason the job was started with.

## 6. `scatter:v0/erase`

In any partition, with no key, whatever it names: an edit's base offset is checked against
the newest record under a key (0006 §7, §8, A39; 0015 §1). Erasing a page's revisions, it
carries the page ID (header field 9).

It has four parts, so that what was erased can be shown without why (0006 A80):

| # | Part | Holds |
|---|---|---|
| 0 | `content` | What was erased: `targets` and `parts` |
| 1 | `comment` | The public reason, one text string, or `null` |
| 2 | `attestation` | Who erased |
| 3 | `basis` | Why, for holders of `ts-viewerasures` alone: `reason` and `authority`; and for nobody, where what was erased whole `stood` |

The content, and the basis beside it:

```json
{"targets": {"offsets": [41, 42]}, "parts": ["attestation"]}     {"reason": "privacy", "authority": "ticket:4411"}
{"targets": {"key": "Q42"}}                                      {"reason": "legal", "authority": "ticket:4412"}
{"targets": {"offsets": [9]}, "parts": ["content"]}              {"reason": "upstream", "authority": "wikidatawiki:logid:123456"}
```

| Field | In | Meaning |
|---|---|---|
| `targets` | `content` | `{offsets: […]}` in this partition, or `{key}` for every record with that key before this one |
| `parts` | `content` | The parts erased: `content`, `comment`, `attestation`, and any a type adds that may be erased (`text`, `wikitext`, `html`); absent means all. It never names `basis`, which nothing erases |
| `reason` | `basis` | `legal`, `privacy`, `upstream`, `operational`, or a class `site` configuration adds |
| `authority` | `basis` | A reference, as text: a ticket, a notice, an upstream log ID, or for an instance act the authority record `{partition}:{offset}`. It should hold no personal data |
| `stood` | `basis` | Where each thing stood that this erased whole, below; absent when it erased none |

**`stood`** (09 §6.6; 0126 A83, A85, A86) is a list, with an entry for each page, thread or entity
the record took whole, so that what hid it still hides its records, and one for the talk page
of such a page, which loses its title with it while the threads there stay:

```json
{"reason": "legal", "authority": "ticket:4412", "stood": [{"kind": "page", "id": 12, "namespaces": [4]}, {"kind": "page", "id": 13, "namespaces": [5], "subjects": [12]}]}
{"kind": "page", "id": 31, "namespaces": [5, 214], "home": 30, "pages": [9], "subjects": [8], "actors": ["local:1"], "talks": [{"id": 30, "offset": 7}]}
{"kind": "entity", "id": "lb:Q5", "type": "item"}
```

| Field | Meaning |
|---|---|
| `kind`, `id` | `page` and its page ID, a thread's too, or `entity` and its ID |
| `type` | An entity's type |
| `namespaces` | The number of a page's namespace; for a thread, its own and its home's |
| `home` | The page ID of a thread's talk page or board |
| `pages` | The pages it was a subpage of; for a thread, those its home was |
| `subjects` | The pages whose talk page it was, or was under |
| `actors` | The keys of the users whose page it was, or whose talk page it was on |
| `encloses` | The pages that were its subpages. A restriction on its ID still encloses each, until a `move` of that page at a later offset than this record's. Of a talk page, those below it that have no title too |
| `talks` | Of a thread, each talk page its records named, as `id`, with the `offset` of the first that did. An empty list says that there was none |

A field that would be empty is left out, except `talks`. An `erase` record written before this has no `stood`,
and neither has a copy its basis was withheld from: a reader takes it as not said. One with an
entry for a page and none for the talk page that other records show it had is from before
0126 A85, and its talk page is taken for where 09 §6.6 puts it. A thread's entry without `talks`
is from before 0126 A86, or the thread's records were erased already; which talk page it began is
then told from the rest of the log, as 09 §6.6 says.

**The form before** (0006 A80). An `erase` record written before the basis had a part has
the three standard ones, with `reason` and `authority` in the content beside `targets` and
`parts`:

```json
{"targets": {"offsets": [41, 42]}, "parts": ["attestation"], "reason": "privacy", "authority": "ticket:4411"}
```

Both forms are read, and the first is written. The number of parts tells them apart: part 3
holds the basis where there is one, and the content does where there is not.

**What is shown of it** (09 §6.6; 0016 A58). The part that holds the basis is `[null, leaf]`
in every export, dump bundle and `records` export and in the bytes of `GET /record`, whoever
asks. So a record of the form before is read there with no content, and what it erased is
known from the parts that are gone. `GET /record` as JSON gives that part to a holder of
`ts-viewerasures`, with the state `hidden` and without `stood`; where the record has one, the bytes in the same
answer are `[null, leaf]` there too (0016 A59). A reader that finds no basis reads the rest of
the record as it stands.

## 7. `scatter:v0/upstream-revision`

In `log/{provider}`, keyed by the entity's prefixed ID or a keyed entity's surrogate
(0015 §4).

```json
{"revid": 2148573921, "parent_revid": 2148570000, "time": "2026-09-30T12:00:00Z",
 "size": 48211, "sha1": "a94a8fe5ccb19ba61c4c0873d391e987982fbbd3", "content_model": "wikibase-item",
 "tags": ["wikidata-ui"], "minor": false, "bot": true,
 "observed": {"partition": 12345678901234567890, "offset": 77}}
```

The comment part is the upstream summary; the attestation's `actor` is the upstream actor
key, or `hidden: true`, with `job`. `observed` is present where the revision was also
observed as a `put`. A fourth part, `text`, holds a page revision's wikitext for a fork
(0054 §3); such records live in the tenant `log` keyed by the fork's page ID.

## 8. `scatter:v0/binding`

In a tenant's `accounts` (private, never exported), keyed by the local actor, it binds the
account to an instance login; in the instance's `logins`, keyed `login:{n}`, it binds an external
identity to the login (0007 §3; 0089 §2–§4).

```json
{"issuer": "login", "subject": "17"}
{"issuer": "wikimedia-central", "subject": "7654321"}
```

`subject` is normalized (`mw:CentralAuth:7654321` → `7654321`). Secrets are never here:
a password hash is `private.password`, keyed by login, a key is `private.api_key`. A binding is
indexed in `private.binding`, which points at the record so that removing the sign-in method
can erase it (0088 §7).

## 9. Defined with their crates

| Payload type | Partition | Defined with | ADR |
|---|---|---|---|
| `scatter:v0/page` (four parts: + `text`; §9.1) | `pages` | `scatter-pages` | 0008 §4 |
| `scatter:v0/thread` (four parts: + `text`) | `pages` | `scatter-threads` | 0019 §4 |
| `scatter:v0/upload` | `pages`, `files/{repo}` | `scatter-files` | 0039 §2 |
| `scatter:v0/filter`, `scatter:v0/filter-hit` | `log` | `scatter-filter` | 0030 §5 |
| `scatter:v0/expunge` | instance `log` | `scatter-files` | 0039 §10 |
| `scatter:v0/mirrored-page` (five parts: + `wikitext`, `html`) | `pages/{repo}` | `scatter-adapter-mediawiki` | 0053 §5 |
| `scatter:v0/task` | `pages` | `scatter-tasks` | 0061 §5 |
| `scatter:v0/derivation` (four parts: + `evidence`) | `derived/{source}` | `triplespace-extraction` | 0071 §3 |

Each follows §1–2 and adds its parts after the three standard ones. Of these
`scatter:v0/page`, `scatter:v0/thread` and `scatter:v0/upload` are written so far.
`scatter:v0/upstream-revision` is §7, and the part `scatter:v0/erase` adds is in §6.

### 9.1 `scatter:v0/page`

One record per page operation, in the tenant's `pages` partition, keyed by the page ID in
decimal (0008 §4, A35). Header field 9 carries the page ID, which a `create` mints from the
tenant's sequence or, on an adopted wiki, takes from the source (0008 A38); field 7 the
revision ID. The body has four parts:

| # | Part | Holds |
|---|---|---|
| 0 | `content` | The operation, below |
| 1 | `comment` | The summary |
| 2 | `attestation` | As §2.3 |
| 3 | `text` | The page's complete text after the operation, one text string; absent from `move`, and from an adopted revision whose source withheld it |

The text is a part of its own, not a field of the operation, so that hiding or erasing an
old revision's text touches nothing else, as `scatter:v0/upstream-revision` keeps its text
apart (§7). The content stores **no size or hash**; both derive from the text.

| `op` | Fields |
|---|---|
| `create` | `ns`, `title`, `model`; `minor` when set; an adopted revision's source fields |
| `edit` | `model` only when the content model changes; `minor` when set; an adopted revision's source fields |
| `move` | `ns`, `title` |

- **`ns` and `title`** name the page by namespace number and the title within it, in
  canonical form (spaces, not underscores, and no leading, trailing or doubled ones; the
  title resolver has already applied the namespace's case rule), never by a prefixed
  title, since a namespace's local name can change (0008 A37).
- **An adopted revision's source fields** are those of an adopted entity revision
  (0035 A12–A14; §3 `adopt`): `source_revid`, `source_parentid` (absent for the first
  revision adopted), `source_time` (the source's timestamp string) and `withheld`, the
  parts the source hid and the record therefore lacks: `text`, `comment`, `attestation`
  (absent when empty).

```json
{"op":"create","ns":4,"title":"Scope","model":"wikitext"}
{"op":"edit","minor":true}
{"op":"edit","source_revid":1204,"source_parentid":1187,"source_time":"2019-03-02T18:44:10Z"}
{"op":"move","ns":4,"title":"Notability policy"}
```

`follow` (0069 §7) and `forked_from` on `create` (0054 §1) come with their features.

## 10. The `segments` file format

The file backend of `scatter-log` (0013 §1; 0005 §4.2), and the form every partition
takes in an export bundle (0006 §9):

```
{root}/
  {partition, 16 lower-case hex digits}/
    partition.cbor      {"format": 1, "partition": 12345678901234567890, "segment_exponent": 16}
    00000000.seg        a CBOR sequence (RFC 8742) of slots, one per offset
    00000001.seg        …
```

Segment `n` holds offsets `[n·2^k, (n+1)·2^k)` (0006 §5), so every file but the last is
full. A slot is the record `[header, body]` of §2, or, for an offset that compaction
removed, the record's 32-byte Merkle leaf as a byte string, so that the tree over every
offset still folds and offsets are never reused. An append goes to the end of the last
file; an erasure (§6) or a compaction rewrites the one file it touches, through a
temporary file and a rename. Every file is canonical CBOR (§1), so a bundle verifies
with nothing but the crate. Checkpoints and segment manifests are stored beside the
partition by `scatter-integrity`, which defines their names.

## 11. Checkpoints, manifests and export bundles

Checkpoints are [C2SP tlog-checkpoints](https://c2sp.org/tlog-checkpoint) signed as
[C2SP signed notes](https://c2sp.org/signed-note) by the instance key, under the origin
as the key name, with no extension lines (0006 §6):

```
librarybase.org/log/local
42
<base64 root>

— librarybase.org/log/local <base64(key hash[0..4] ‖ Ed25519 signature)>
```

Under a hybrid instance key a second line follows, by the key's ML-DSA-44 half, under the
same name and signed-note's unnumbered type `0xff` (0125 §3; chapter 01 §4.2; not built).

The origin is `{tenant host}/log/{name}` for a tenant partition,
`{tenant host}/use/{n}/log/{name}` for one of the `n`th tenant to have the host, from the
second on (0006 A84), and
`{farm host}/instance/log/{name}` for an instance partition. A segment manifest in a
`hashed` partition is a checkpoint under `{origin}/segment/{n}` whose size is `2^k` and
whose root is the segment's own tree head; since a compacted offset keeps its leaf (§10;
0006 A14) a manifest is unchanged by compaction. Beside a `segments` partition they live
in two files, each a CBOR sequence (RFC 8742) in ascending order: `checkpoints.seg`, of
`[size, note]`, and `manifests.seg`, of `[n, note]`, where `note` is the signed note's text
as above. A partition with none has no file. The Postgres backend keeps them in its own
tables (0013 §2).

An **export bundle** (0006 §9) is a directory that is itself a `segments` root:

```
{dir}/
  bundle.cbor      {"format": 2, "created": µs, "scope": "backup", "finished": true, "sealed": true,
                    "blobs": false, "files": {"carried/manifest.cbor": hash, …},
                    "partitions": [{"partition": …, "name": "local", "origin": "…", "size": …,
                    "root": …, "checkpoints": …, "manifests": …}]}
  keys.seg         the `key:` records of the signing config partition, as a CBOR sequence of records
  extract.cbor     the records those of the bundle rest on that it does not hold, if any
  withheld.cbor    what an export left out, if anything
  {partition}/     the partition's segments, checkpoints.seg and manifests.seg
  carried/         a whole instance's backup: the carried `ops` tables (01 §8.2)
  sealed/          likewise, unless it was made without them: the sealed tables
  blobs.txt        the files its records name, unless it was made with `--blobs omit` (12 §9)
  blobs/           their bytes, where it was made with `--blobs include`
```

`size` and `root` are the partition's tree head as the bundle holds it, and `checkpoints` and
`manifests` how many of each: a bundle whose files hold anything else is not opened (0103 A13,
A22).

`finished` is false until the writer's last step, which makes it true (0103 A24): a bundle that
says false was stopped, and is refused. The same step adds `sealed`, for a backup alone, whether
the sealed tables are there; `blobs`, whether the files' bytes are, absent where the files are not
listed; and `files`, the SHA-256 of `blobs.txt`, `carried/manifest.cbor` and
`sealed/manifest.cbor`, of each that the bundle has. `finished`, `blobs` and `files` are
additions to format 2: a release that does not know them passes over them, and a bundle without
them, from before 0103 A24, is taken without the checks they allow.

`withheld.cbor` (01 §8.2; 0006 A30) is a map from each partition to what was left out of it,
`{partition: [[offset, [part, …]], [offset, null], …]}`: the parts of a record, each kept as
its leaf, or `null` for a record kept as its own leaf alone. An `erase` record is listed
there with the part that holds its basis (§6). Only a bundle whose `scope` is `export`
withholds: `verify` reports a list in any other, and it accounts for nothing (0006 A81).

`extract.cbor` (01 §8.5; 0006 A76) is there where the bundle needs one, and `bundle.cbor`
then states its SHA-256 as `extract`: a bundle whose file is lost or is not that one is not
opened. It is `{"partitions": […]}`, each as in a `records` export (21 §4.4):

```
{"partition": …, "name": "log", "origin": "…", "checkpoint": "…" | null, "nodes": [hash, …],
 "records": [{"offset": …, "record": [header, body] | null, "leaf": hash | null,
              "withheld": [part, …], "path": [position in nodes, …]}, …],
 "pending": [offset, …]}
```

`withheld` lists the parts left out of the record, each kept as its leaf, and `pending` the
offsets the bundle needs that no checkpoint usable under its key chain covers. The file is an
addition to format 2: a release that does not know it reads the bundle as before and reports
the citations as it did.

`carried/` and `sealed/` hold a file for each table and a `manifest.cbor`, which names the
tables, each with its file and columns, and the migrations the database had applied, and states
each file as it lies there: `"digests": [{"file": "ops.job_queue.bin", "bytes": …, "sha256":
…}, …]`. `verify` holds every file to them (01 §8.3). A restore holds the carried files to them,
and a sealed file to its encryption, which opens nothing but what was sealed. `sealed/key.cbor`
states its own hash as `sha256`, over the same map without it. A backup from before 0103 A24 has neither
that nor `digests` in `sealed/manifest.cbor`, and one from before 0103 A13 has no `digests` in
`carried/manifest.cbor`.

**Format 1** (before 0103 A21) kept each checkpoint and manifest in a file of its own,
`checkpoints/{size, 20 digits}.txt` and `manifests/{n, 8 digits}.txt` with the note as its
bytes, and stated neither number. It is read, and no longer written.

`keys.seg` is the key chain, in offset order: the first record is the trust anchor, and each
other one a rotation whose attestation is signed by the key before it in the chain, which may
stand after it (§4). `verify` (0006 §9) checks
level 1 — gapless offsets, headers that name their partition and offset, the tree head
over every leaf, every checkpoint's origin, signature, root and consistency with the one
before it, every manifest against its segment, and the chain — and level 2 — every body
against its commitment, every erased part against an `erase` record (§6) after it in the same
partition, or one whose content the export withheld (01 §8.3), every offset that holds a leaf
alone against the history the partition's `graph:` record gives it (01 §8.1), every client signature against the key its actor held when the record was
appended, every instance attestation against a key that was the instance's then, by the key
chain in the tenant's own `config` where the bundle holds it (01 §8.3), and every authority
an attestation cites against the record itself, from the partitions or from `extract.cbor`.

## 12. Settled points

Decided 2026-10-02 (James), so that the first instance's bytes are not revisited:

1. **Link records** are keyed by the highest-ranked member under 0004 §4's order (§3.2).
2. **`create` is strictly creation**; `create-or-add` carries the match key and is
   resolved before the append into a `create` or an `add` marked `via` (§3.2; 0002 A19).
3. **No `performer` in a log event's content**: the attestation's `actor` is the one
   place a performer lives, local or upstream, so a hidden user's erasure is one part.
4. **`site` settings are one record per setting key**, `{"kind": "site", "value": …}`;
   a structured setting such as the rate-limit table is one key whose value is the table.
