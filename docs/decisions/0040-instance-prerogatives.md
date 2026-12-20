# 0040. Instance prerogatives

- **Status:** Proposed
- **Date:** 2026-09-30
- **Updated:** 2026-12-19 (A14)
- **Author:** James Hare / Claude Opus
- **Uses:** [0023](0023-moderation.md), [0025](0025-oauth-server.md), [0026](0026-sitelinks.md), [0046](0046-primary-tenant.md)

## Context

[0018](0018-tenants.md) §4 made attribution per tenant: "every record is still attested by a tenant actor, and instance-level records by the primary tenant's". It assumed that the instance never writes into a tenant's partitions. It does, and more often each time a farm feature is added:

| Where | What the instance writes into a tenant | Attested by, as written |
|---|---|---|
| [0018](0018-tenants.md) §2 | Every registration and rotation of the instance key, appended to each tenant's key chain | Signed by the previous key; no actor named |
| [0028](0028-tenancy-policy.md) §2 | Renaming or vanishing a farm account writes actor records into every linked tenant | Unsaid |
| [0028](0028-tenancy-policy.md) §5 | A deleted tenant's partitions are erased after a grace period | Unsaid |
| [0028](0028-tenancy-policy.md) §8 | Changing a locked template re-writes it into every tenant's `config` | Unsaid |
| [0030](0030-edit-filters.md) §4, §8 | A global filter with a `block` or `degroup` action appends a record to the tenant's `actors` | Unsaid |
| [0039](0039-files-and-media.md) §9–10 | Reclamation and expunge erase upload records in the tenant's `pages` | An exception to 0018 §4, written for files alone |

0039 handled its case with a one-off exception, and James's observation is that this should be a principle: sometimes the instance has to make an overriding judgment on a guest tenant, and the system should say so the same way every time.

Two facts shape the answer. First, **the instance already has this authority**: its key is the first entry of every tenant's key chain and signs every tenant's checkpoints ([0006](0006-log-integrity-and-erasure.md) §6, [0018](0018-tenants.md) §2), so it can already put anything into a tenant's log. What is missing is that it does so visibly, per record, and on a stated authority. Second, **the key that proves it is the instance key**, not an operator's: an actor's signing key is a `scatter:v0/key` record in its own tenant's `actors` ([0015](0015-record-format-and-partition-registry.md) §1), which a guest's export bundle does not carry, whereas the instance key is already in the guest's own key chain.

James's direction, from the design discussion of 2026-09-30: an instance prerogative is an exceptional action outside the usual editorial scope, and **it is attributed to the instance as operator**, not to the person who carried it out.

## Decision

### 1. Instance acts, prerogatives and provisions (amends 0018 §4)

*Current text: [08](../architecture/08-tenants-and-instances.md) §8.1.*

### 2. The instance as an actor (extends 0007 §1 and §2)

*Current text: [08](../architecture/08-tenants-and-instances.md) §1.2, §8.2.*

### 3. The instance attestation (extends 0015 §1; extends 0006 §2)

*Current text: [08](../architecture/08-tenants-and-instances.md) §8.3.*

### 4. Authority records

*Current text: [08](../architecture/08-tenants-and-instances.md) §8.4.*

### 5. Binding

*Current text: [08](../architecture/08-tenants-and-instances.md) §8.5.*

### 6. The written acts (amends 0028 §2, §5 and §8; amends 0030 §8; amends 0039 §9 and §10)

*Current text: [08](../architecture/08-tenants-and-instances.md) §8.6.*

### 7. Display, logs and RDF (extends 0010 §5 and 0011 §6.1)

*Current text: [02](../architecture/02-graphs-rdf-and-query.md) §5.1; [16](../architecture/16-logs-feeds-and-notifications.md) §2.1, §2.3, §5.2; [19](../architecture/19-site-ui.md) §2.5, §3.4, §6.11.*

### 8. Verification and moving a tenant (extends 0006 §9 and 0018 §10)

*Current text: [08](../architecture/08-tenants-and-instances.md) §6.2, §6.5, §8.7.*

### 9. Instance rights (extends 0016 §2)

*Current text: [09](../architecture/09-security-and-moderation.md) §2.2, §2.3.*

### 10. Scatterbase

*Current text: [22](../architecture/22-crates-and-stack.md) §1.3.*

### 11. Crates (amends 0005 §2)

*Current text: [22](../architecture/22-crates-and-stack.md) §2.1.*

## Consequences

- **One rule replaces several silences and one exception.** Every record in a tenant's log is the tenant's or the instance's, and the instance's say so, are signed, and cite an authority. 0039's exception is gone; the attestation gaps in 0028 and 0030 are closed.
- **Trust is made explicit, not extended.** The instance key could always write into a guest's log. Now each such write is labelled, bound to a stated authority, and checkable from the guest's bundle alone.
- **Operators are shielded.** Guests see the instance operator, never the person, and the person is recorded where the instance's own operators can hold each other to account.
- **Evaluated acts are preferred,** so most instance authority leaves no trace in guests' logs at all; it is applied at read and write time and disappears when the instance rule does.
- **Binding is uniform.** `ts-locked`, unliftable global blocks and irreversible erasures are three cases of one rule, with one refusal code.
- **Global filters move partitions** before any code exists for them: from the primary tenant's `log` to the instance `log`.
- **Exports carry a little more:** the authority extract, with operators' identities withheld.

## Open questions

- **Q1. Multiple operators' consent.** Whether some written prerogatives, such as expunge or tenant deletion, should need two operators' authority records before the instance acts.
- **Q2. Guest notice.** Whether a guest's administrators should be notified of every instance act on their tenant, or only of binding ones, and through which channel.
- **Q3. Appeals.** Whether an authority record should carry a structured appeal route (a contact, a deadline) that the guest's UI shows beside the act.
- **Q4. Scatterbase's server acts**, if Scatterbase wants the same distinction between a server's own claims and its users'.

## References

- [Wikimedia Foundation Office actions](https://foundation.wikimedia.org/wiki/Policy:Office_actions) (actions taken under a role account)
- [C2SP signed note](https://c2sp.org/signed-note) (the instance key's signature format)

## Amendment log

### A1. Crate table

- **Date:** 2026-09-30
- **Source:** 0005 §2
- **Change:** supersedes §11
- **Summary:** 0005 §2 is the one crate table CI checks, and carries every change this section listed (0005 A40).

Replaced text: §11 of this ADR.

### A2. The primary tenant

- **Date:** 2026-09-30
- **Source:** 0046 §1, §6–8
- **Change:** amends §2, §4, §9
- **Summary:** By section:
  - §2: The operator's IRI is `{farm base}/instance/operator`. The farm slug in its actor key is defined in 0046 §6: the instance's own slug, distinct from every tenant's, and never changed.
  - §4: "An actor of the primary tenant" means an actor of the tenant that held the role when the authority record was appended, as the history of the `primary` record shows, and `verify` checks it so. An authority record attested by an operator of a former primary tenant stays valid after a transfer.
  - §9: Three more instance rights: `ts-primary` (offering the primary role; `owner` only), `mwoauthmanageconsumer` (approving OAuth consumers, 0025 §2) and `ts-runjob` for instance jobs. An instance right is evaluated on the tenant that is primary at the time of the act.

Replaced text: §2 of this ADR; §4 of this ADR; §9 of this ADR.

### A3. Converted to the 0050 format

- **Date:** 2026-10-01
- **Source:** 0050 §13
- **Change:** consolidates §2, §4, §9, §11
- **Summary:** A1–A2 were folded into the Decision. The open questions were numbered. No decision changed. Before this, A2 was three blockquotes, and A1 was recorded only in 0005. The file before conversion is commit `0b26a3a`.

### A4. Current text relocated to the architecture chapters

- **Date:** 2026-10-09
- **Source:** 0050 §14
- **Change:** relocates §1–§11

### A5. The operator's key carries the farm code

- **Date:** 2026-10-09
- **Source:** 0079 §4
- **Change:** amends §2, §3, §7
- **Summary:** The operator actor's key is `instance:{farm code}`, where the farm code is derived from the instance's founding record (0079 §4), not the farm slug, which no longer appears in any key. The attestation's `actor` field, log projections and contributions use that key.

Replaced text: §2, in 08 §8.2; §3, in 08 §8.3; §7, in 16 §2.1 and 19 §2.5, §6.11.

### A6. The founding attestation

- **Date:** 2026-10-09
- **Source:** Direct: James, design review of 2026-10-09
- **Change:** extends §3
- **Summary:** The record at offset 0 of any `config` partition carries a third attestation form beside the actor attestation and the instance attestation: the **founding attestation**, with no actor, a signature by the key the record registers (self-certifying), and, for a tenant's founding record, the authority `(instance config, 0)`, the instance's own founding record, which itself has no authority at all. The issuer or farm code is derived from the founding record's leaf afterwards (0079). Offsets 1 and 2 of the instance `config`, the `tenant:` and `primary` records, are attested by `instance:{farm code}` with the founding record as authority. A single-tenant instance therefore needs no authority record and no `ts-prerogative` path to exist before its first entity. The fold is in 08 §8.3, with §2.2, §3.2 and §7.2; nothing is contradicted. (REVIEW G22)

### A7. `site` templates write nothing

- **Date:** 2026-10-17
- **Source:** 0085 §2.1
- **Change:** amends §6
- **Summary:** Tenant creation provisions templates of every kind but `site`: a `site` template is the instance's evaluated default for the setting and is never written into the tenant, so it is no instance act. Locked templates are unchanged. The chapter row is 08 §8.6.

Replaced text: 08 §8.6.

### A8. Keying a palette or type set

- **Date:** 2026-10-18
- **Source:** 0086 A1
- **Change:** extends §6
- **Summary:** A new written act: the instance renames a tenant's palette or type set to `{name}~{slug}` when the tenant joins, when the instance takes the name with `key=tenants`, or when `registry sync` adds it, rewriting the tenant's references in the same act. It is a provision, so the tenant may rename the record again; its authority is a job record in the instance `log` that lists the renames. The chapter row is 08 §8.6.

### A9. The authority for creating a tenant is its request

- **Date:** 2026-11-16
- **Source:** 0111 §4
- **Change:** amends §4
- **Summary:** Tenant creation was the one written instance act whose authority record, the `tenant:` record attested by the operator, was written partway through the work. Its authority is now the `tenant/request` record the operator files in the instance `log` before anything is done; the `tenant:` record is attested by the instance with the request as authority, and remains the authority of the provisions written into the new tenant. Template provisions and locked templates keep their own rows. Chapter text: 08 §8.4.

Replaced text: 08 §8.4.

### A10. An operator's change to a tenant from the shell is an instance act

- **Date:** 2026-12-13
- **Source:** Direct: James, design discussion of 2026-12-13
- **Change:** extends §1; amends §2, §4
- **Summary:** What an operator changes in a tenant from the command line is a written instance act: an authority record in the instance `log`, and the tenant's records attested by the instance under §3, signed by the instance key, where the operator's plain attestation stood before, outside §1's rule. The authority record is attested by the instance with no authority of its own, since the shell has no account to act as; this is the exception to §4's rule that an operator of the primary tenant attests it, and §2's statement of who attests authority records says so. A record whose attestation names no actor because its source hid the user is allowed in a tenant's partitions or a mirror only when it names the job that wrote it. Chapter text: 08 §8.1, §8.2, §8.4.

Replaced text: 08 §8.2, §8.4.

### A11. One `instance/act` event, and acts opened on the unit of work

- **Date:** 2026-12-13
- **Source:** Direct: Claude, while building instance acts for shell changes to tenants, 2026-12-13; unconfirmed
- **Change:** extends §4, §6
- **Summary:** The authority record of a shell act is one new log event, `instance/act`, keyed `act:{tenant}` (`act` for `logins migrate`, which acts on every tenant it writes to), naming the tenant and the command, with the `--reason` or summary as its comment: most of these commands (`role`, `source`, `reconcile`, `password set`) have no log event of their own to serve. The act is opened on the unit of work: while it is open, every record the ingest store appends whose attestation names the operator and no authority is attested by the instance citing it, so the shared write paths are unchanged; the act ends with the unit of work. Each command reads the key from `--key-file` (`TRIPLESPACE_KEY_FILE`, `triplespace.key`) and refuses one that is missing or not the instance's current key before writing; `settings` on the instance and `reconcile` without a tenant read none. A `settings` change or `logins migrate` that writes nothing keeps nothing, the authority record included. A tenant `site` record attested by the instance is not the tenant's own value (0085 §2.1) only where its authority is in the instance `config`, a template or a lock; one citing an `instance/act` is. The server holds the instance key and files an `instance/act` for the renames strict names make (0102 §3). Chapter text: 08 §8.1, §8.4; 01 §1.4.

### A12. Another wiki's author is allowed beside the job that wrote the record

- **Date:** 2026-12-14
- **Source:** Direct: James, design discussion of 2026-12-14
- **Change:** extends §1
- **Summary:** A record in a tenant's partitions may name another issuer's actor when it names the job that wrote it. Imports, adoptions and talk-page conversions credit each revision to its original author under 0007 §5, often another wiki's account (`enwiki:5532431`), and §1's rule allowed only the tenant's own actors or the instance; the job beside the author is what A10 already asks of a hidden author, and what upstream partitions ask of an upstream actor. The operator is not allowed so: an operator's job writes in a tenant under §3. Having imports attest the importer and keep the author in the content, as forks do, was considered and left: it would change every imported history. Chapter text: 08 §8.1.

### A13. A tenant's surrogates are its actors, and strict names needs the instance key

- **Date:** 2026-12-14
- **Source:** Direct: Claude, while building the attestor check at append, 2026-12-14; unconfirmed
- **Change:** extends §1, §4
- **Summary:** A tenant's actors, for §1's rule, are its issuer's accounts, its `local:` accounts and its surrogates, `actor:{n}`, which it mints per tenant for the anonymous and imported authors of its own records. The renames strict names makes are refused when the server holds no instance key, where A11 had them written as the operator alone, which §1 does not allow. Chapter text: 08 §8.1.

### A14. The instance attestation's signature is of its key's algorithm

- **Date:** 2026-12-19
- **Source:** 0125 §1
- **Change:** amends §3
- **Summary:** The `signature` of an instance attestation names the instance key's algorithm and is as long as that algorithm says: 64 bytes under an `ed25519` key, 2,484 under the hybrid one. The preimage, tag `0x06`, is unchanged. Chapter text: 08 §8.3; 01 §2.4.

Replaced text: 08 §8.3.
