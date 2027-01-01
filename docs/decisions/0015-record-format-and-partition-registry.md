# 0015. Record format and partition registry

- **Status:** Proposed
- **Date:** 2026-09-26
- **Updated:** 2027-01-01 (A80)
- **Author:** James Hare / Claude Fable
- **Uses:** [0003](0003-statement-ui.md), [0004](0004-identity-clusters-and-equivalence.md), [0009](0009-keyed-entity-types-and-domain.md), [0016](0016-permissions-and-access-control.md)

## Context

The cross-reference review of 2026-09-26 found five decisions that touch the record header or the partition registry and were either deferred to "a later ADR" or left implicit. Each one changes the on-disk format if it is made after the first release. [0005](0005-crate-organization.md) §4.2 says as much about partition policies, and [0007](0007-actor-identity.md) says its attestation question "has to be decided before `scatter-log`'s first release". They are:

1. **Erasing an attribution while keeping the content.** [0006](0006-log-integrity-and-erasure.md) §3 commits to the whole body with one hash, so a body is erased whole. [0007](0007-actor-identity.md) notes that a legal demand to cut the tie between an edit and an account, without removing the edit, cannot be met.
2. **Whether global revision and log IDs enter the hashed header.** [0013](0013-postgres-storage.md) §6 assigns them in the appending transaction but stores them outside the header, with a sidecar in the segment file format.
3. **The configuration partition.** [0006](0006-log-integrity-and-erasure.md) §4 and §6 rely on one, for the instance key among other things, but no registry table in [0005](0005-crate-organization.md) §4.1, [0007](0007-actor-identity.md) §8, [0008](0008-namespaces-and-document-pages.md) §4 or [0011](0011-logs.md) §2 registers it.
4. **Backfilled upstream revisions.** [0002](0002-source-graphs-and-mass-ingest.md) §5 and §8.3 backfill the upstream revision history of retained entities; [0010](0010-site-ui.md) §5.4 reads it from the log, [0011](0011-logs.md) §5 redacts it, and [0012](0012-api-requirements.md) §6 serves it. No ADR gives those revisions a payload type, a partition, an IRI or a table.
5. **Graph IRIs**, open since [0001](0001-revision-metadata-rdf.md) and carried by [0002](0002-source-graphs-and-mass-ingest.md) and [0005](0005-crate-organization.md).

Two smaller gaps are closed with them: the document node of a foreign entity on the instance, and who allocates provider codes.

## Decision

### 1. The body is a tree of erasable parts (amends 0006 §3 and §7)

*Current text: [01](../architecture/01-log-and-records.md) §2.3, §2.4, §5.1, §5.3, §8.1, §8.3.*

### 2. Global IDs live in the header (amends 0006 §3 and 0013 §6)

*Current text: [01](../architecture/01-log-and-records.md) §2.2, §2.5, §5.3, §7.*

### 3. The `config` partition (amends 0005 §4.1; extends 0006 §4 and §6)

*Current text: [23](../architecture/23-configuration-and-registry.md) §1.1, §1.2, §1.3, §1.4, §2.1, §2.2, §2.3, §2.4, §3.1, §3.2, §3.7, §5.2.*

### 4. Upstream revision records (amends 0002 §8.3 and 0011 §2, §3, §5, §8)

*Current text: [01](../architecture/01-log-and-records.md) §2.6, §5.4.*

### 5. Graph names and IRIs (settles 0001 Q2, 0002 Q1 and 0005 Q6)

*Current text: [02](../architecture/02-graphs-rdf-and-query.md) §1.2, §1.3, §1.4.*

### 6. Document nodes for foreign entities (extends 0001 §1 and 0002 §4; uses 0009 §6)

*Current text: [02](../architecture/02-graphs-rdf-and-query.md) §2.1, §5.6.*

### 7. Crates (amends 0005 §2)

*Current text: [22](../architecture/22-crates-and-stack.md) §2.1.*

## Consequences

- **The record format is fixed.** With this ADR, [0006](0006-log-integrity-and-erasure.md) and [0013](0013-postgres-storage.md) §2, the header and body layouts have no known pending change. A later change needs a format version.
- **Erasure matches MediaWiki's three bits exactly.** Text, comment and user can each be hidden or erased on their own, so every RevisionDelete case has an answer, and [0011](0011-logs.md) §5 no longer needs redacted copies.
- **Each record carries two more salts and three more header fields.** About 40 bytes on the ~100 of 0006's estimate; for a 100-million-entity mirror, on the order of 4 GB.
- **Permalinks are verifiable.** An inclusion proof for `oldid=N` proves that revision N is the record it claims to be.
- **Rebuild is deterministic.** Page IDs are read from headers, never derived, and [0013](0013-postgres-storage.md) Q7 closes.
- **Configuration has history, integrity and an export.** Every registry change is a signed, ordered record, and `view.registry` is rebuildable like any projection. Administrators change configuration through the API, not files.
- **Scatterbase can adopt §1, §3 and §5 unchanged.** Its claim type declares its own parts; its `server` graph is the `config` partition under another name; its graph names come from the same registry file.
- **Backfilled history grows the provider log.** The audit [0011](0011-logs.md) already calls for should measure revision volume for retained entities, not only log events.
- **Two document nodes per foreign entity.** Consumers of the metadata graph follow `pav:importedFrom` to reach upstream's own record of the entity.

## Open questions

- **Q1. Content backfill by default.** *Settled by A13.*
- **Q2. Whether `site` settings should each be a record,** or one record per settings group.
- **Q3. Revision IDs beyond 2^40 upstream.** No provider is near it; if one ever is, its number is re-registered with a wider split, which is a format version.
- **Q4. Reason classes.** *Settled by [0016](0016-permissions-and-access-control.md) §6.*

## References

- [0006 — Log integrity and erasure](0006-log-integrity-and-erasure.md), [0013 — Postgres as the log store and serving model](0013-postgres-storage.md)
- [MediaWiki RevisionDelete](https://www.mediawiki.org/wiki/Manual:RevisionDelete) (the three independent bits)
- [MediaWiki `Special:Redirect`](https://www.mediawiki.org/wiki/Help:Special_pages) (lookup by revision, user, page or log ID)
- [PAV ontology](https://pav-ontology.github.io/pav/) (`pav:importedFrom`, `pav:hasCurrentVersion`)
- Scatterbase decision record (`server` graph, server-key registration claim)

## Amendment log

### A1. Crate table

- **Date:** 2026-09-26
- **Source:** 0005 §2, revision of 2026-09-26
- **Change:** supersedes §7
- **Summary:** 0005 §2 became the one crate table CI checks, and carries every change this section listed (0005 A10).

Replaced text: §7 of this ADR.

### A2. Providers registered

- **Date:** 2026-09-27
- **Source:** 0017 §6
- **Change:** extends §5
- **Summary:** MusicBrainz is registered in `providers.toml` with code `MB`, slug `musicbrainz` and provider number 4, by the allocation rule of §5; later providers follow. The registry file changed, not this text, until the conversion added a sentence.

### A3. Tenants

- **Date:** 2026-09-27
- **Source:** 0018 §2–3, §5
- **Change:** amends §2, §3, §5
- **Summary:** The ID sequences are per tenant, and the provider-ranged revision ID carries a tenant's revisions to other tenants. The config kinds split by instance and tenant scope, and a tenant's `config` carries the instance's key chain. Graph names are per tenant: each tenant has its own source partitions under its base, and the registry is keyed by (tenant, name). The `tenant` and `alias` kinds and the `providers` list had been given rows in place.

Replaced text: §2 of this ADR.

Replaced text: not recorded. 0015 was revised in place before the repository's history begins (commit `1e53c95`, 2026-09-27).

Replaced text: §5 of this ADR.

### A4. Threads

- **Date:** 2026-09-27
- **Source:** 0019 §4, §6
- **Change:** extends §1, §3, §5
- **Summary:** `scatter:v0/thread` declares a fourth part, the post text; §1 had been given the clause in place. With 0019's amendment of 2026-09-27, thread statuses are `config` records of kind `thread-status`, with defaults in `thread-statuses.toml`; both tables had been given rows in place.

### A5. Evidence and federation policy

- **Date:** 2026-09-27
- **Source:** 0022 §2, §8, §10
- **Change:** amends §1; extends §3, §5
- **Summary:** The attestation part may carry `evidence`, a signed remote activity. `federation-policy` is a config kind. `providers.toml` gains `trust` and a key-chain URL. The rows and the clause had been written in place.

Replaced text: §1 of this ADR.

### A6. ACLs are a payload type

- **Date:** 2026-09-27
- **Source:** 0023 §3
- **Change:** amends §3
- **Summary:** `acl` is the payload type `scatter:v0/acl`, in `config` for graph targets and in the tenant `log` for the rest, not a config kind. The row was removed and the note under the table written in place.

Replaced text: not recorded. 0015 was revised in place before the repository's history begins (commit `1e53c95`, 2026-09-27).

### A7. Grants

- **Date:** 2026-09-27
- **Source:** 0024 §4
- **Change:** extends §5
- **Summary:** `grants.toml` lists the API-key grants. The row had been added in place.

### A8. OAuth consumers

- **Date:** 2026-09-27
- **Source:** 0025 §2
- **Change:** extends §3
- **Summary:** The `consumer` and `consumer-policy` kinds. The rows had been added in place.

### A9. Sitelinks

- **Date:** 2026-09-27
- **Source:** 0026 §2–3
- **Change:** extends §3, §5
- **Summary:** The `site-alias` and `sitelink-policy` kinds, and `sites.toml`. The rows had been added in place.

### A10. Preferences

- **Date:** 2026-09-27
- **Source:** 0027 §1, §5
- **Change:** extends §3, §5
- **Summary:** The `view-pin` kind, and `preferences.toml`. The rows had been added in place.

### A11. Tenancy policy

- **Date:** 2026-09-27
- **Source:** 0028 §1–2, §5, §8
- **Change:** extends §3, §5
- **Summary:** The `tenancy`, `template` and `provider-readers` kinds; `scope` on `group`; `tenancy.toml`; the farm's three instance partitions `actors/{farm}`, `accounts/{farm}` and `log/{farm}`. The rows had been added in place; `scope` on `group` and the farm partitions were recorded only in 0028 until this conversion.

### A12. Resolvers

- **Date:** 2026-09-27
- **Source:** 0029 §1
- **Change:** extends §3, §5
- **Summary:** The `resolver` kind, and `resolvers.toml`. The rows had been added in place.

### A13. Change tags

- **Date:** 2026-09-27
- **Source:** 0030 §5
- **Change:** amends §1; extends §3
- **Summary:** The attestation part carries the change tags. With 0030's amendment of 2026-09-27, a user-defined tag is a `config` record of kind `tag`. The clause and the row had been written in place.

Replaced text: the attestation row as A5 quotes it, before the change tags were added.

### A14. Decisions of 2026-09-27 (evening)

- **Date:** 2026-09-27
- **Source:** Direct: James, decisions of 2026-09-27 (evening)
- **Change:** extends §1, §4, §6
- **Summary:** By section:
  - §1: Client signatures in the attestation part (decision 4). The attestation map may carry a **`signature`** field: `{key: <key ID>, alg: "ed25519", sig: <64 bytes>}`, a signature by the *actor's own key* over `H(0x05 ‖ H(0x03 ‖ content) ‖ H(0x03 ‖ comment))`, where `0x03` is the content hash of 0006 §2 and `0x05` is a new domain tag that never appears in the header tree. The preimage is the canonical bytes of the two parts before the server salts them, so a client that produces canonical CBOR can sign what it submits and a verifier holding the record can check it; erasing either part makes the signature unverifiable, which 0006 §7 already accepts. **Keys are actor records:** a `scatter:v0/key` record in the tenant `actors` partition, keyed by the actor, whose content holds the key ID (the Base32z hash of the public key), algorithm, public key and validity; a later record rotates or revokes it. The server verifies a submitted signature against the actor's current key before appending and refuses a mismatch with `ts-bad-signature`; `verify` (0006 §9, level 2) checks every present signature against the key records in the bundle. Which actors may hold keys, and how they sign, is 0024 §4 as amended: subsidiaries. The instance key (0006 §6) still signs every checkpoint; a client signature is in addition, never instead. This fills the slot 0006 §1 reserved and answers 0007's keys question for Triplespace; Scatterbase's client and server signatures are the same field shape in its own part layout.
  - §4: Content by default, from the API or a dump (decision 10). A `retain` backfill fetches **every upstream revision's content** as well as its metadata, so a rescued entity's whole history is diffable and exportable here and survives upstream deletion whole; `retain --history metadata` narrows it to `upstream-revision` records alone. The backfill job takes a **source**: `api`, the provider's revision API ([mediawiki-compat.md](../api/mediawiki-compat.md) §2.8, under the `upstream` rate class), which is the default and suits a modest set; or `dump:{path}`, a provider history dump the operator has on hand, which is what a mass rescue of Wikidata or another very large dataset uses. A bulk `retain` whose set exceeds `retention.api_max_entities` (`site`, default 10,000) is refused for `api` unless forced, so a million-entity rescue is not attempted one request at a time. Either source writes the same records; a `dump` job records the dump's identity as its source version (0002 §8.3), and revisions newer than the dump are fetched from the API to close the gap. The automatic retention of properties (0002 §6, as amended) uses the API, since a property's history is small. This settled Q1.
  - §6: The document node is the stable handle (decision 12). In the resolved view, every member of a cluster keeps its own document node, and each carries `schema:about` pointing at the cluster's **current canonical** concept IRI (0004 §4), beside the redirect-form `owl:sameAs` between concept IRIs. A document node never moves, so `{base}/wiki/Special:EntityData/{id}` for any member ID is what external consumers are told to cite; the SPARQL Update stream (0032) rewrites the `schema:about` triple when the canonical member changes.

### A15. Adoption supplies page IDs

- **Date:** 2026-09-28
- **Source:** 0035 §4
- **Change:** amends §2
- **Summary:** An adoption job supplies the page ID of an adopted record, carrying the source wiki's page ID, and has set the sequence past it. The sentence had been edited in place.

Replaced text (§2):

> **Page IDs are carried forward.** A page ID is taken from one sequence the first time a key is written in any partition, and every later record for that key, in every partition, repeats it in field 9. It is never derived from replay order.

### A16. Category mappings

- **Date:** 2026-09-29
- **Source:** 0038 §1, §5
- **Change:** extends §3, §5
- **Summary:** The `category-mapping` kind; `scatter:v0/changeset` in the `pages` partition. The row had been added in place.

### A17. Files

- **Date:** 2026-09-30
- **Source:** 0039 §2, §5, §10–11
- **Change:** extends §1, §5
- **Summary:** `scatter:v0/upload`, in `pages`, has the three standard parts. Its content part holds the SHA-256 of bytes kept outside the log, so erasing that part is what allows the bytes to be destroyed. The instance `log` partition, the `files/{repo}` partitions and `file-types.toml`; §5 had been given these rows in place.

### A18. The instance attestation

- **Date:** 2026-09-30
- **Source:** 0040 §3
- **Change:** extends §1
- **Summary:** The attestation part has a second form, the **instance attestation**, for records the instance writes into a tenant on its own authority: `actor` (`instance:{farm slug}`), `authority` (an instance record's partition, offset and leaf hash), `job`, `binding`, and a `signature` by the instance key. Only the server writes it; a submitted record carrying one is refused with `ts-prerogative`.

### A19. Template expansion

- **Date:** 2026-09-30
- **Source:** 0042 §2, §5, §11
- **Change:** extends §3, §5
- **Summary:** `site` settings `wikitext.expansion`, `wikitext.lua`, `wikitext.renderer`, `wikitext.template_repos` and `wikitext.share`, and, with 0043 §8–9, `lua.ids` and `lua.client_site`. The registry of §5 gains `wikitext-functions.toml`. The `template-repo` kind; its row had been added in place.

### A20. The primary tenant

- **Date:** 2026-09-30
- **Source:** 0046 §2, §7
- **Change:** amends §5; extends §3
- **Summary:** The `primary` config kind, whose row had been added in place; the `tenant` record loses its primary flag. Instance graph IRIs are `{farm base}/instance/graph/{name}` and instance origin lines `{farm host}/instance/log/{name}`, which was recorded only in 0046 until this conversion.

Replaced text: §5 of this ADR.

### A21. Special pages and reports

- **Date:** 2026-10-01
- **Source:** 0047 §1, §4.3
- **Change:** extends §3, §5
- **Summary:** By section:
  - §3: An instance-scope kind `reports`, with code `default` or a tenant slug, holds which reports run as batch, their mirror-graph widenings, the batch schedule and the row limit. It is written with `ts-config` at the farm base.
  - §5: `special-pages.toml` registers every special page name with its MediaWiki name, aliases, scope and status, embedded by `triplespace-titles`.

### A22. Converted to the 0050 format

- **Date:** 2026-10-01
- **Source:** 0050 §13
- **Change:** consolidates §1–7
- **Summary:** A1–A21 were folded into the Decision. The open questions were numbered. No decision changed. Before this, A14, A17 (in part), A18, A19 and A21 were blockquotes; most of the rows A3–A13, A16 and A20 name had been added to the tables of §3 and §5 in place; the rest were recorded only in other ADRs. The file before conversion is commit `0b26a3a`.

### A23. Page repositories

- **Date:** 2026-10-01
- **Source:** 0052 §1, §6
- **Change:** extends §2, §3, §5
- **Summary:** The `page-repo` config kind replaces `template-repo`; `pages.repos` and `pages.share` join the `site` settings; a page a repository serves has a provider-ranged page ID, derived from its upstream page ID; a provider that mints no entities may have no code.

Replaced text: §3 of this ADR.

### A24. The `pages/{repo}` partition

- **Date:** 2026-10-01
- **Source:** 0053 §5, §7, §9
- **Change:** extends §3, §5
- **Summary:** `graphs.toml` gains `pages/{repo}`, an instance mirror partition per page repository in `mirror` mode, with the payload type `scatter:v0/mirrored-page` and its five parts; `search.inherited` and `content.licence` join the `site` settings.

### A25. Upstream revision records with text

- **Date:** 2026-10-01
- **Source:** 0054 §3
- **Change:** extends §4
- **Summary:** `scatter:v0/upstream-revision` may carry a fourth part, `text`, for a page revision seeded by a fork; such records are keyed by the fork's page ID in the tenant's `log` partition and take provider-ranged revision IDs.

### A26. `css-properties.toml` and the style settings

- **Date:** 2026-10-01
- **Source:** 0055 §2, §4, §7
- **Change:** extends §3, §5
- **Summary:** The registry gains `css-properties.toml`, embedded by `scatter-css`; `wikitext.site_styles` and `templatestyles.max_bytes` join the `site` settings, and the `fork.*` settings of 0054 are listed with them.

### A27. Forwarder keys

- **Date:** 2026-10-03
- **Source:** 0057 §10
- **Change:** extends §3
- **Summary:** The instance `config` partition gains the `forwarder` kind: each forwarder key's ID, label and dates, so that issuing and revoking the keys that let a proxy vouch for a client's address is in the log. The secret's hash is kept in `private`.

### A28. Themes

- **Date:** 2026-10-03
- **Source:** 0034 §1
- **Change:** extends §3
- **Summary:** `ui.theme` joins the `site` settings: the Codex token values the instance or a tenant themes its site with.

### A29. The `scatter:v0/task` payload type

- **Date:** 2026-10-04
- **Source:** 0061 §5
- **Change:** extends §1
- **Summary:** `scatter:v0/task`, in `pages`, three standard parts, keyed to the sprint page; operations `claim` and `release`. Added to `graphs.toml`.

### A30. Shallow mirroring settings

- **Date:** 2026-10-07
- **Source:** 0070 §2.1
- **Change:** extends §3
- **Summary:** `entities.mirror`, `entities.closure`, `entities.closure_depth`, `entities.label_ttl` and `entities.term_languages` join the `site` settings.

### A31. Derived graphs and extraction sources

- **Date:** 2026-10-07
- **Source:** 0071 §1–3
- **Change:** extends §1, §3, §5
- **Summary:** The four-part `scatter:v0/derivation` payload type; the `extraction` config kind; the `derived/{source}` graph, one per extraction source of a tenant. Added to `graphs.toml`.

### A32. Template mappings and value maps

- **Date:** 2026-10-07
- **Source:** 0072 §2, §4
- **Change:** extends §3
- **Summary:** The `template-mapping` and `value-map` config kinds.

### A33. Publications

- **Date:** 2026-10-07
- **Source:** 0074 §1
- **Change:** extends §3
- **Summary:** The `publication` config kind.

### A34. MCP settings

- **Date:** 2026-10-07
- **Source:** 0075 §6
- **Change:** extends §3
- **Summary:** The `mcp.*` settings join the `site` settings.

### A35. JSON-LD profiles

- **Date:** 2026-10-07
- **Source:** 0076 §2
- **Change:** extends §3
- **Summary:** The `jsonld-context` config kind.

### A36. Special:Version

- **Date:** 2026-10-07
- **Source:** 0077 §13, §14
- **Change:** extends §3, §5
- **Summary:** The instance `site` settings `version.services` and `instance.source_url`; the registry file `version.toml`, embedded by `triplespace-api-rest`.

### A37. Entity sources

- **Date:** 2026-10-08
- **Source:** 0078 §1, §4
- **Change:** extends §2, §3, §5
- **Summary:** Provider numbers from 2^22 to 2^23 − 1 are left out of the registry and assigned per tenant to entity sources. The text is in git (`tools/adr.py log 0015 A37 --diff`).

### A38. Policies for every reserved graph

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** extends §5
- **Summary:** The reserved-graph table of §5 carries kind, integrity and export policy for every graph, including `files/{repo}`, `derived/{source}`, `source/{name}`, `pages/{repo}` and the instance `log`, so that `graphs.toml` and this ADR agree without reading the TOML. (PENDING A18)

### A39. Inference properties are instance configuration

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** amends §3
- **Summary:** The identifier properties that drive tier-3 inference are **instance** configuration, held in an instance `reconcile` record, so that tier-3 links stay instance-wide; a tenant's `reconcile` may switch inference off for itself and set provider order and link properties, but not add inference properties. `reconcile` therefore has both an instance record and tenant records, and §3's scope paragraph no longer leaves it to the tenants alone (0004 §3, 0018 §3). (PENDING B6)

Replaced text: §3 of this ADR.

### A40. The `config` partition has no fixed number

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** corrects §3
- **Summary:** "Partition 0" is a designation, not an ID: the instance `config` partition is found by its registry name and has a random 64-bit ID like every other partition (0018 §2); offset 0 of it holds the first `key:` record. The same correction applies in 0018 §2. (PENDING C7)

Replaced text: §3 of this ADR.

### A41. The instance kinds are listed once

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** amends §3
- **Summary:** §3's scope paragraph is the one list of instance-level config kinds, gaining `reports` and `page-repo` (tenant or instance) beside `forwarder`; 0013 §5.5 refers to it instead of carrying its own list. (PENDING C18)

Replaced text: §3 of this ADR.

### A42. `file-repo`

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** extends §3
- **Summary:** The kind table of §3 gains a `file-repo` row, tenant or instance scope: a mirrored file repository (0039 §11), logged there as a 0039 amendment. (PENDING C19)

### A43. Four more registry files

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** extends §5
- **Summary:** The registry-files table of §5 gains `content-models.toml`, `notation-schemes.toml`, `themes.toml` and `fragments.toml`; chapter 02 §1.4 follows. (PENDING D2)

### A44. Unscoped setting keys are tenant `site` settings

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** extends §3
- **Summary:** Rule: a dotted setting key an ADR names without a scope is a tenant `site` setting. Chapter 23 §3 marks the keys it settles. (PENDING D3)

### A45. Current text relocated to the architecture chapters

- **Date:** 2026-10-09
- **Source:** 0050 §14
- **Change:** relocates §1–§7

### A46. The instance attestation names the farm code

- **Date:** 2026-10-09
- **Source:** 0079 §4
- **Change:** amends §1
- **Summary:** The instance attestation's `actor` is `instance:{farm code}`, the farm code being derived from the instance's founding record (0079 §4).

Replaced text: §1, in 01 §2.4.

### A47. Chain-of-custody kinds and witness settings

- **Date:** 2026-10-09
- **Source:** 0081 §1, §9
- **Change:** extends §3
- **Summary:** `scatter-log` defines three more config kinds, `recovery-key`, `continuation` and `continuation-cancel`, which carry a tenant's chain of custody. The tenant `site` settings `integrity.witnesses` and `integrity.witness_partitions`, and the instance setting `witness.enabled`, configure witnessing.

### A48. `lastrevid` is the newest local revision, and the base check is per source graph

- **Date:** 2026-10-09
- **Source:** 0084 §5
- **Change:** amends §2
- **Summary:** The record side of 0084: `lastrevid` is the entity's newest **local** revision when it has one, since a client bases a write on local state, and §2's "newest record in any source partition, chosen by append time" is withdrawn. The base check is per source graph, a mirror advancing is never a conflict, and a stale local base is patched under Wikibase's rule rather than refused. Chapter text: 01 §2.5. (REVIEW G17)

Replaced text: 01 §2.5, §7.

### A49. The base check is a step of the appending transaction; `oldid` reads `view.entity_revision`

- **Date:** 2026-10-09
- **Source:** 0083 §1, §4
- **Change:** extends §2
- **Summary:** The base check is a step of tier 1, made against the local graph's state in `view.graph_state`, and a revision's state is one row of `view.entity_revision`, never a replay. 0083's "Changes to other ADRs" did not list this ADR; chapter 01 §2.5 and §7 cite 0083 §1 and §4, so the entry is logged here. (REVIEW G8, G11)

### A50. A mirrored entity's page ID is provider-ranged

- **Date:** 2026-10-09
- **Source:** Direct: James, design review of 2026-10-09
- **Change:** amends §2
- **Summary:** A mirrored entity's page ID is `provider_number << 40 | upstream page ID` where the provider publishes one and `provider_number << 40 | mirror offset` otherwise, computed by the writer with no allocation; `log."instance.page_id"` is not used for entities; a local assertion about a mirrored entity repeats the ranged ID in its own field 9; a local page ID is taken from the tenant's own sequence the first time a key is written in a tenant partition, and the range below 2^40 is that sequence, so a ranged ID never collides with a local one and `view.entity`'s unique key on the page ID is `(tenant, page_id)`. (REVIEW G18)

Replaced text: 01 §2.5.

### A51. Every ID a client sees is below 2^53

- **Date:** 2026-10-09
- **Source:** Direct: James, design review of 2026-10-09
- **Change:** amends §2, §5
- **Summary:** Every ID a client sees is below 2^53, so that it survives a JavaScript `Number`: registry provider numbers are below 2^12, entity-source numbers are assigned per tenant from 2^12 to 2^13 − 1, and `number << 40 | n` therefore stays under 2^53 for `n` below 2^40; the revision-ID space is no longer described as 63 bits. The registry text that holds the number ranges is chapter 23 §4.1, whose provenance line cites 0077 §14 and which cites §5 of this ADR inline; its replaced sentence is quoted under §5. (REVIEW G20)

Replaced text: 01 §2.5; 23 §4.1.

### A52. The founding attestation

- **Date:** 2026-10-09
- **Source:** Direct: James, design review of 2026-10-09
- **Change:** extends §1, §3
- **Summary:** The record at offset 0 of any `config` partition, the `key:` record that opens its key chain, carries a third attestation form beside the actor's and the instance's: no actor, a `signature` by the key the record itself registers, so that it is self-certifying, and for a tenant's `config` the `authority` `(instance config, 0)`, the instance's own founding record; the tenant's issuer code, or the instance's farm code, is derived from the record's leaf afterwards. Offsets 1 and 2 of the instance `config`, the primary tenant's `tenant:` record and the first `primary` record, are attested by `instance:{farm code}`. A single-tenant instance therefore needs no authority record and no `ts-prerogative` path to exist before its first entity. (REVIEW G22)

### A53. Server-filled values are carried in the attestation map

- **Date:** 2026-10-09
- **Source:** Direct: James, design review of 2026-10-09
- **Change:** extends §1
- **Summary:** A value the server mints into a record while appending it, such as a thread's talk-page ID and suffixed title or a sync job's `n`, is carried in the attestation map, never in a client-signed part, so that the content and comment parts stay the bytes the client submitted and a client signature over them verifies; the same holds for a decision the write path makes from another partition's state at append time (autopatrol, the operator of a transfer). The ledger's verb is amends; §1's chapter text (01 §2.3, §2.4) gained a sentence in the attestation row and a paragraph and contradicted nothing, so this entry extends; the contradicted text is 0019 §2's, logged there. (REVIEW G23)

### A54. No genesis record outside `config`

- **Date:** 2026-10-09
- **Source:** Direct: James, design review of 2026-10-09
- **Change:** amends §3
- **Summary:** Non-`config` partitions have no genesis record: a partition's name, hash function, segment exponent `k` and policies are its `graph:` record in `config`, appended before the partition's first record and carried by the export bundle; the partition's first record is an ordinary record at offset 0. In `config` itself the first record is the founding `key:` record (A52). `log.segment_manifest` is keyed `(partition, segment)`, a `hashed` partition has segment manifests only with its job-end checkpoint the last sealed manifest plus an unsigned head offset, and every record in `local`, `pages`, the tenant `log` and `actors` partitions takes a `logid` at append; those parts of the row are logged in 0013 A57 and 0006. (REVIEW G24)

Replaced text: 23 §1.2.

### A55. Provider property types in the registry

- **Date:** 2026-10-09
- **Source:** Direct: James, design review of 2026-10-09
- **Change:** extends §5
- **Summary:** Adapters never map onto a tenant's properties. A provider that needs vocabulary of its own has a provider property type in the registry, a `[[provider.type]]` row with `entity_type = "property"`, its letter allocated when the adapter is built (OpenAlex already uses `P` for publishers; OpenStreetMap and GDELT likewise), whose properties the adapter mints under deterministic IDs with the mapping versioned with the adapter; the `role` config kind has an instance-scope record that adapters and shared-row consumers read. The ledger's verb is amends; the struck sentence ("otherwise onto a local property … the adapter can create them on first import") is 0004 §6's, and this ADR's registry text (02 §1.2–§1.4) contradicted nothing, so this entry extends. (REVIEW G26)

### A56. Registry corrections: the `XD` actor model, entity sources, and what never changes

- **Date:** 2026-10-09
- **Source:** Direct: James, design review of 2026-10-09
- **Change:** corrects §5
- **Summary:** The `XD` row's `actor_model` in `providers.toml` is `individual`; the registry README's "may add providers" becomes "may declare entity sources", since an instance declares entity sources and never adds a provider at runtime; and a provider's slug and per-type IRI templates join its code and number on the list of things never changed once allocated. The chapter text is 23 §4.1, whose provenance line cites 0077 §14 and which cites §5 of this ADR inline. (REVIEW G32)

Replaced text: 23 §4.1.

### A57. Every setting has a bound

- **Date:** 2026-10-09
- **Source:** Direct: James, design review of 2026-10-09
- **Change:** amends §3
- **Summary:** The settings catalogue gains a bound column: `tenant` (the tenant's record is the value), `tenant ≤ instance ceiling` (the ceiling a tenancy switch of the setting's own name, a record above it refused), or `instance` (the setting exists once in the instance `config`, and a tenant-scope record of that name is refused with `ts-instance-policy`). Pool sizes and intervals (`files.thumb_concurrency`, `repo.concurrency`, `repo.fetches_per_minute`, `updates.batch_interval`, `notifications.fediverse_interval`) are deployment configuration, never `site` records; budgets and limits (`projections.sync_budget`, `projections.sync_time`, `scopes.max_members`, `sprints.max_tasks`, `query.max_results`, `query.timeout`) are ceiling-bounded; `query.isolation` and `query.max_concurrent` are instance-only. (REVIEW G35)

Replaced text: 23 §3.2, §3.4.

### A58. Copy on create, `registry sync`, and the per-kind `schema` integer

- **Date:** 2026-10-09
- **Source:** Direct: James, design review of 2026-10-09
- **Change:** amends §3, §5
- **Summary:** An instance's `config` starts as a copy of the registry: `instance create` appends a config record for every registry entry, so the log carries what the instance runs under and a reader of the log needs no binary to know it; `triplespace-cli registry sync` appends records, under the instance attestation, for registry entries newer than the instance's, and `instance check` warns when the instance is behind the registry its binary carries. Every config record's content carries a per-kind `schema` integer; `view.registry` stores the entry opaquely with its schema number, and an unknown kind or schema is projected opaquely and never fails replay. The ledger named §5 alone; the record shape and `view.registry` are §3's text (23 §1.1), and the copy-on-create rule is in 23 §4.1, which cites §5 inline. (REVIEW G36)

Replaced text: 23 §1.1, §4.1.

### A59. The settings registry and the site's identity settings

- **Date:** 2026-10-17
- **Source:** 0085 §1, §2.1, §7
- **Change:** amends §3; amends §5
- **Summary:** `docs/registry/settings.toml` joins the registry of record, synced into the instance `config` as records of a new kind, `setting`; the settings catalogue is generated from it, and the one validator every writer calls reads it. Chapter text: 02 §1.4; 23 §1.3, §1.4, §2.2, §3.1–3.3, §3.7, §4.1, §5.2, §6.

Replaced text: 23 §1.4, §2.2, §3.7; 02 §1.4.

### A60. The `palette` and `typeset` kinds

- **Date:** 2026-10-17
- **Source:** 0086 §1
- **Change:** extends §3
- **Summary:** Two config kinds at instance or tenant scope, `palette` and `typeset`, with the shipped ones in `docs/registry/themes.toml` in the same shape. Chapter text: 23 §2.2.

### A61. The `logins` partition

- **Date:** 2026-10-18
- **Source:** 0089 §2
- **Change:** extends §5
- **Summary:** The instance gains a private source partition, `logins`, never exported or projected, holding one record per instance login and the bindings of its external identities; `login` becomes a built-in issuer code, and so a reserved slug. Chapter text: 02 §1.2.

### A62. Adopted revisions keep the source's revision IDs

- **Date:** 2026-10-19
- **Source:** 0035 A12
- **Change:** amends §2
- **Summary:** An adopted revision carries the source wiki's own revision ID in field 7, as its page ID is carried in field 9 (A15), so revision IDs no longer increase with append order across an adoption's history. Chapter text: 01 §2.5.

Replaced text: 01 §2.5.

### A63. What a format version means

- **Date:** 2026-10-29
- **Source:** 0097 §4
- **Change:** extends §2
- **Summary:** Every reader reads every record ever written: the header's format version and each payload type's tag carry a major, a change older readers cannot interpret takes a new tag, and a new major ships behind a switch before any release writes it by default. Chapter text: 01 §2.2.

### A64. A mirrored entity's upstream page ID is carried in the record's content

- **Date:** 2026-11-13
- **Source:** Direct: James, design discussion of 2026-11-13
- **Change:** extends §2
- **Summary:** A50 made a mirrored entity's page ID `provider_number << 40 | upstream page ID`, computed by the writer, and left open how the upstream page ID reaches the writer; the mirror writers still take page IDs from the instance sequence. James: it travels in the record's content, beside the upstream revision ID, and so under the content hash, not as an input only the writer sees. A reader of the record alone can then recompute field 9. A mirror partition written before the writers do this is loaded again, not converted: James, of the Wikidata load of milestone 1, "reloading is fine". Chapter text: 01 §2.5.

### A65. Where a mirror record's page ID comes from when its content carries none

- **Date:** 2026-11-15
- **Source:** Direct: Claude, while building A64, 2026-11-15; confirmed by James, 2026-12-03
- **Change:** extends §2
- **Summary:** The mirror writers (one write, a block, and the bootstrap loader) take a mirror or source record's page ID from the upstream page ID in its content, `provider_number << 40 | pageid`, with no lookup of the key and nothing from the page sequence; a dump's redirect carries the page ID of `from`'s page, which stays the retired ID's. Two cases keep the earlier rule, the key's page ID or else a fresh one: a keyed subject, since a key outlives any one upstream page as the mapping moves between items (0009 §9), so its field 9 is not recomputable from the record alone; and an operation that carries no upstream page ID, which today is a follower's tombstone or redirect, read from the change rather than from the page, and every put of a provider that publishes none. For the latter, A50's `provider_number << 40 | mirror offset` is not built: such a key still takes its first page ID from `log."instance.page_id"`. `pageid` is a new field in `upstream`, which an older reader refuses (`Upstream` denies unknown fields); A63 would give that a new payload tag after the first release, and this is before it.

### A66. A follower's deletions and redirects carry their page IDs; offsets per provider

- **Date:** 2026-11-15
- **Source:** Direct: James, 2026-11-15, on A65; the registry declaration and the fallback are Claude's, while building it, confirmed by James, 2026-12-03
- **Change:** extends §2
- **Summary:** James confirms A65's rule for a keyed subject, which keeps its key's page ID. For an operation without an upstream page ID, A65's fallback to the page sequence goes: (1) **a follower's deletion and redirect** carry the page ID their change row names, so that their page ID comes from their content as a state's does. A deletion's log row names the deleted page (every one of 120 deletions in Wikidata's recent changes on 2026-11-15 did), a redirect's row is an edit of the redirected page, and the rows about one title in a batch keep any page ID one of them names. An entity read again on a later pass, after a lagging replica, has lost its row and takes its key's page ID. (2) **A provider that publishes no page IDs** takes `provider_number << 40 | offset of the key's first record`, as A50 has it, for every record, and one that publishes them never does, so that the two never share a provider's range. Which a provider does is declared on its registry entry, not judged record by record, and a record of a provider that publishes page IDs that arrives without one takes its key's page ID. (2) is not yet built, and until it is such a provider still draws from `log."instance.page_id"`: the log store assigns a record's offset when it appends it, after its header, field 9 included, is fixed, so the append has to fill field 9 from the offset it assigns. Chapter text: 01 §2.5.

### A67. The `remote-host` config kind

- **Date:** 2026-11-16
- **Source:** Direct: James, design discussion of 2026-11-16
- **Change:** extends §3
- **Summary:** A tenant `config` record of kind `remote-host`, keyed by the host's name, declares a host for the tenant's own remote keys (0110 A3). Chapter text: 23 §2.2.

### A68. Offsets for a provider without page or revision IDs, from the writer

- **Date:** 2026-11-21
- **Source:** Direct: Claude, while finishing REVIEW G18 for SCA-282 on James's go-ahead (2026-11-21, "proceed to the next part of SCA-282"); confirmed by James, 2026-11-21, as amended by A69
- **Change:** extends §2; amends A66
- **Summary:** A66 (2) has a provider that publishes no page IDs give each key `provider_number << 40 | offset of its first record`, declared on its registry entry, and notes that the append would have to fill field 9 from the offset it assigns; the registry file has said since §2 that a provider without revision IDs takes `n` from the mirror record's offset. Neither was built: such a provider drew page IDs from `log."instance.page_id"` and wrote no revision ID. The calls made: (1) A registry entry declares `page_ids = false`; the default is `true`. OpenAlex, MusicBrainz, OpenStreetMap and GDELT, the four with `revision_ids = false`, declare it; a tenant's entity source, a Wikibase, publishes page IDs. (2) The writer, not the append, takes the offset: the partition's size in its unit of work, and in a block the size plus the record's place in it, since one load of a mirror or source runs at a time under the load lock (0011 A37) and a block is appended in order from that size. A record written outside the lock would race; none is. (3) A new key's page ID is its first record's offset; a later record keeps its key's. A page ID a record of such a provider carries is ignored, so that its range holds offsets only. (4) A provider with `revision_ids = false` gives each record the revision ID `provider_number << 40 | its offset`, where the operation carries no upstream revision. Chapter text: 01 §2.5.

Replaced text: A66 ("(2) is not yet built, and until it is such a provider still draws from `log."instance.page_id"`: the log store assigns a record's offset when it appends it, after its header, field 9 included, is fixed, so the append has to fill field 9 from the offset it assigns.")

### A69. A page ID computed from a numeric upstream ID

- **Date:** 2026-11-21
- **Source:** Direct: James, 2026-11-21, reviewing A68: "What about a deterministic identifier intrinsic to the data?", and approving its build; the layout (the half of the range, three bits of slot, 36 of number), the slots and the refusals, Claude, while building it, 2026-11-21; confirmed by James, 2026-12-03 ("if OpenAlex needs a ninth slot, a new prefix can be registered")
- **Change:** amends A68
- **Summary:** A key of a provider without page IDs has a page ID computed from its upstream number where its type's IDs are numbers, the same on every instance whatever order it loaded in, where A68 took the offset of the key's first record, which differs between instances. A type declares `page_id_slot`, 0 to 7 and unique to the provider, and its key's page number is `2^39 | slot << 36 | upstream number`; offsets stay below 2^39, so one provider's range holds both without collision. Slots: OpenAlex W, A, S, I, T, P, F, G (0 to 7), OpenStreetMap N, W, R (0 to 2), GDELT E (0). OpenAlex keywords (key-mapped), GDELT's GKG records, CAMEO codes (which have leading zeros) and tokens, and MusicBrainz (UUIDs, which no 40 bits hold without collisions) keep A68's offsets. A number of 2^36 or more, about 6.9 × 10^10, five times OpenStreetMap's node count in November 2026, or one written with a leading zero, is refused for the record rather than given an offset, which would make the ID depend on the instance again. Revision IDs stay offsets: these providers publish none, and nothing in the data tells one version from the next. Chapter text: 01 §2.5; providers.toml.

Replaced text: none in the chapters; A68's own (1) and (3), that every key of such a provider has its first record's offset as its page ID, now hold only for a type without a slot.

### A70. The instance's page range

- **Date:** 2026-12-08
- **Source:** Direct: James, 2026-12-08 (SCA-684), choosing a reserved range for the page IDs the instance mints over the upper half of a provider's range and over giving an overlay row a page ID of its own; the number (2^13 − 1), that the range covers every page ID taken from `log."instance.page_id"` rather than a key's alone, and the registry's refusal of it as a provider number, Claude, while building it, 2026-12-08; unconfirmed
- **Change:** amends A65
- **Summary:** A65 kept, for a keyed subject and for a mirror record with no upstream page ID, a page ID from `log."instance.page_id"`, below 2^40. That range is every tenant's own (04 §5.3), and a tenant's overlay row of the entity takes its page ID, so on a tenant with a page of the same number the overlay could not be written: `view.entity` is unique on `(tenant, page_id)`. SCA-286 found it on a Librarybase adoption beside an internetdomains sync, where `domain:kernbusinessonline.com` and the adopted Q177289 both had page 177345; the tenant's edit of the Domain committed and its composition failed, and a rebuild stopped at the edit. Every page ID taken from `log."instance.page_id"` is now `8191 << 40 | n`: 8191 is the highest number whose range stays below 2^53, the registry refuses it as a provider number, and its range meets neither a tenant's pages nor a provider's. A key already written keeps the page ID its records carry, so a database that holds keyed mirror entities from before this keeps their old numbers until it is synced again. Chapter text: 01 §2.5; 03 §2.3; 04 §5.3; providers.toml.

Replaced text: 01 §2.5 ("`log."instance.page_id"` is not used for entities, and a local assertion about a mirrored entity repeats the ranged ID in its own field 9"); 03 §2.3 ("`log."instance.page_id"` is never used for entities: a mirrored entity's page ID is ranged, as above."); 04 §5.3 ("The instance sequence `log."instance.page_id"` is not used for entities;").

### A71. Page text is the page record's fourth part

- **Date:** 2026-12-12
- **Source:** Direct: James, design discussion of 2026-12-12
- **Change:** corrects §1
- **Summary:** A `scatter:v0/page` record keeps the page's text in a fourth part, `text`, not in its content part, which holds the operation alone (payloads.md §9.1, as 01 §5.1 already assumed), and `scatter:v0/mirrored-page` adds `wikitext` and `html` (A24's five parts). Every part a type adds holds text and falls under the content's RevisionDelete bit, as the activity feed and the export bundle already treat it. 01 §2.3 listed a page operation "and its text" as content and named neither type among those that add parts; an architecture review found the difference. Chapter text: 01 §2.3.

Replaced text: 01 §2.3 (the content row, "a page operation and its text").

### A72. `view.upstream_revision` is keyed by tenant

- **Date:** 2026-12-12
- **Source:** Direct: James, design discussion of 2026-12-12
- **Change:** corrects §4
- **Summary:** `view.upstream_revision` leads its key and its entity index with a `tenant` column, and its `entity_id` also holds a fork's page subject, as 0054 §3 decided and 13 §3.4 and 03's schema catalogue already say. The DDL in 01 §2.6 still had neither: A25 folded the record half of 0054 §3 and not the table, and an architecture review found the difference. The table is not built. Chapter text: 01 §2.6.

Replaced text: 01 §2.6 (the `view.upstream_revision` DDL: `PRIMARY KEY (provider, upstream_revid)` and the index on `(entity_id, time DESC)`).

### A73. The provider ranges are enforced

- **Date:** 2026-12-13
- **Source:** Direct: James, design discussion of 2026-12-13
- **Change:** extends §2, §5
- **Summary:** The registry refuses a provider number of 2^12 or more, as well as 0 and 8191, and the writer refuses a provider number above 2^13 − 1, so that no ranged revision ID reaches 2^53. §2 and §5 stated both bounds and nothing held them: the registry accepted any number but 0 and 8191, and a ranged ID could take a provider number up to 2^23 − 1. An architecture review found it. Chapter text: 01 §2.5; 05 §6.4; providers.toml.

### A74. The instance `config` partition is partition 0

- **Date:** 2026-12-15
- **Source:** Direct: James, design discussion of 2026-12-15
- **Change:** amends §3
- **Summary:** The instance `config` partition's ID is 0, reversing A40. It is the log's entry point: the partition registry is held in `config`, so finding `config` by its registry name is circular wherever the registry has not been read yet, in the file backend and in an export bundle, and a fixed ID gives readers a place to start. The code never adopted A40 (`scatter_log::header::CONFIG_PARTITION`, the graph registry's fixed `partition = 0` for `config`, `payloads.md`), and every instance's headers already carry 0, which the Merkle tree commits to; A40 would have meant finding `config` by name in every reader and two kinds of instance. A fresh partition ID is 64 random bits, never 0; a tenant's `config` is random like every other partition. An architecture review found the chapters following A40 and the code not. Chapter text: 01 §1.2, §2.2; 23 §1.2; 00 (glossary).

Replaced text: 23 §1.2, 01 §1.2.

### A75. A page ID from an offset needs an offset below 2^39

- **Date:** 2026-12-15
- **Source:** Direct: James, design discussion of 2026-12-15
- **Change:** extends §2
- **Summary:** The writer refuses a record whose page ID would be taken from an offset of 2^39 or more, as it refuses an upstream number too large for its slot, so that the offset half of a provider's page range never meets the computed half A69 begins at 2^39. A69 said offsets stay below 2^39, but nothing held them there: the writer took any offset below 2^40, so a provider whose types were part slotted, part offset-numbered could have given two keys one page ID past 2^39 records in a mirror partition. A revision ID taken from an offset keeps all 40 bits. An architecture review found it, and James agreed on Claude's recommendation. Chapter text: 01 §2.5.

Replaced text: none.

### A76. The writer's provider bound is the registry's

- **Date:** 2026-12-15
- **Source:** Direct: James, design discussion of 2026-12-15
- **Change:** extends A73
- **Summary:** The writer forms every ranged revision and page ID with `scatter_log::record::global_id`, whose largest provider number is now 2^13 − 1, the bound `scatter_providers::MAX_PROVIDER_NUMBER` states, so that no ID it forms reaches 2^53 whatever number reaches it. Its bound was 2^24 − 1, the most a 64-bit ID holds, and A73's "the writer refuses a number that would break it" held only because the registry and the source check limited the numbers given to it; `provider_revid`, which had the right bound, has no caller outside tests. A test holds the two constants equal. An architecture review found it. Chapter text: 01 §2.5.

Replaced text: none.

### A77. Upstream revision records are not built; one salt per part; which part lists are design

- **Date:** 2026-12-17
- **Source:** Direct: James, design discussion of 2026-12-17
- **Change:** corrects §1, §4
- **Summary:** 01 §2.6 now opens by saying that none of it is built: no `scatter:v0/upstream-revision` record is written or read, there is no `retain` backfill, `--history` or source, `retention.api_max_entities` is unread, `view.upstream_revision` has no migration, and no revision node is emitted; the code's own comments said so and the chapter read as if it worked. 01 §2.3 now says which payload types are written, the page and thread types, and that the other part lists are design; that a record has one salt per part, where it said three per record, which is wrong for a page's or thread's four; and that the parts are listed in payloads.md §7 and §9, which gains its rows for the task and derivation types and names the thread type as written. A second architecture review found all of it. Chapter text: 01 §2.3, §2.6; 03 §5 (the catalogue row).

Replaced text: 01 §2.3 ("there are three salts per record").

### A78. Revision and page IDs are taken under the partition's lock

- **Date:** 2026-12-27
- **Source:** Direct: Claude, while building the fixes of the review of chapter 01, 2026-12-27; unconfirmed
- **Change:** extends §2
- **Summary:** The writer locks the partition before it takes a revision ID or a new key's page ID, so within a partition revision IDs rise with the offsets, and a key has one page ID. An edit that named no base took its number first and the lock when it appended, so of two at once the later record could carry the lower number: `lastrevid` went backwards, and the history ordered by offset disagreed with the one ordered by ID. The cost is one more round trip for a write without a base, and the lock held over the few reads between: with eight writers editing eight items of one partition, 210 edits a second in place of 224 (medians of ten runs of 400, a debug build, Postgres 18 on the same machine), and no difference with one writer. A write with a base took the lock already. Order across `local` and `pages` is not promised, since they share the sequence and have a lock each, and one lock over both would make every edit of an entity wait for every edit of a page. Log IDs are left as they were: some callers draw one for their record before the append takes the lock, so two at once may be numbered in either order. Chapter text: 01 §2.5.

Replaced text: none.

### A79. An `erase` record has a fourth part, which is not text

- **Date:** 2026-12-30
- **Source:** 0006 A80
- **Change:** amends §1 (A71)
- **Summary:** `scatter:v0/erase` joins the payload types that add a part, with `basis`, the reason class and the authority of the erasure. It is the one added part that is not text: whether a reader is given it is decided by a right of its own and not by the content's RevisionDelete bit, and no erasure names it. A71 had every added part be text under that bit. The list of what is written gains the erase type, and the upload type, which was named as not written and has been since the file upload was built. Chapter text: 01 §2.3.

Replaced text: 01 §2.3.

### A80. The config kind `sitelink-policy` is retired

- **Date:** 2027-01-01
- **Source:** Direct: James, design discussion of 2027-01-01
- **Change:** amends §3
- **Summary:** There is no config kind `sitelink-policy`: the lists of hosts an item may link to are settings, of the kind `site` (0026 A17). No record of the kind was ever written, since it was never built. Chapter text: 23 §1.3, §2.2; 03 §4.6.

Replaced text: 23 §1.3, §2.2.
