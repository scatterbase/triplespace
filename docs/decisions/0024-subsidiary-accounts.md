# 0024. Subsidiary accounts, API keys and rate limits

- **Status:** Proposed
- **Date:** 2026-09-27
- **Updated:** 2027-01-01 (A41)
- **Author:** James Hare / Claude Fable
- **Uses:** [0006](0006-log-integrity-and-erasure.md), [0018](0018-tenants.md), [0023](0023-moderation.md), [MediaWiki API contract](../api/mediawiki-compat.md)

## Context

Every automated edit in the earlier ADRs is attributed to a **bot account** with an **operator**. [0007](0007-actor-identity.md) §6 makes a local bot a `prov:SoftwareAgent` that `prov:actedOnBehalfOf` its operator's account; [0010](0010-site-ui.md) §8 names the operator on the bot's contributions page; [0012](0012-api-requirements.md) §4 exposes it as `usprop=operator`; [0021](0021-notifications.md) §2 routes a bot's job and mention notifications to its operator; [0016](0016-permissions-and-access-control.md) §3 gives the `bot` group the bot flag and `ts-runjob`. None of them says where the operator relation is recorded, how a bot authenticates, or how fast it may edit.

Two things are missing, and the 2026-09-27 review named the first as a gap:

1. **Non-interactive authentication.** [0007](0007-actor-identity.md) §3 makes login a redirect to an identity provider, which a script cannot follow, and [0012](0012-api-requirements.md) §4 offers only that flow. Pywikibot editing `Project` pages is the acceptance test of [0008](0008-namespaces-and-document-pages.md) §12, and Pywikibot logs in with a bot password or an OAuth consumer. [0016](0016-permissions-and-access-control.md) §3 has `triplespace-cli` issue `owner` "a login token" and says nothing about anyone else.
2. **Rate limits.** Left open by [0012](0012-api-requirements.md), [0016](0016-permissions-and-access-control.md), [0020](0020-change-feeds.md) and [0021](0021-notifications.md); [0014](0014-caches-and-search.md) §4 reserves `rl:` counters in Valkey for them without saying what they count.

MediaWiki's answer to the first is two mechanisms bolted on later: **bot passwords**, a per-account credential with a label, a restricted set of *grants* and optional IP ranges, logged in with `action=login` as `Name@label`; and **OAuth consumers**, for tools acting on a user's behalf. Both authenticate *the same account* the human uses, so a bot's edits are either mixed into a person's history or made from a second account the person registered by hand and that the wiki cannot tell is theirs. Wikimedia's bot policy then rebuilds the relation socially: the bot's user page must name its operator, and a bureaucrat grants the bot flag after review.

James's direction is to make the relation structural: a bot is a **subsidiary account**. `User:Example` creates `User:ExampleBot`; the subsidiary is a real account with its own history, its own user page and its own API key; the wiki knows who operates it; bureaucrats approve it for bot activity and can move it to another operator; and site policy sets how fast bots and non-bots may edit. Primary accounts hold no API keys. Automated editing is done by subsidiaries or not at all.

## Decision

### 1. A subsidiary is a local account with an operator (amends 0007 §4 and §6)

*Current text: [07](../architecture/07-actors-and-accounts.md) §1.3, §1.5, §4.1.*

### 2. Creating, approving and transferring

*Current text: [07](../architecture/07-actors-and-accounts.md) §1.3, §3.2, §4.2, §4.3, §4.4.*

### 3. What a subsidiary inherits (amends 0016 §3)

*Current text: [07](../architecture/07-actors-and-accounts.md) §4.5.*

### 4. API keys (extends 0007 §3)

*Current text: [07](../architecture/07-actors-and-accounts.md) §2.4, §5.1, §5.2, §5.3, §5.4, §5.5.*

### 5. Rate limits (settles 0012, 0016, 0020 and 0021)

*Current text: [07](../architecture/07-actors-and-accounts.md) §6.1, §6.2, §6.3.*

### 6. Jobs, attribution and notifications (amends 0002 §8.3; extends 0021 §2)

*Current text: [07](../architecture/07-actors-and-accounts.md) §1.5, §4.6.*

### 7. Tenants (uses 0018 §4 and §10)

*Current text: [08](../architecture/08-tenants-and-instances.md) §6.2, §10.3.*

### 8. API (extends 0012 §4 and §5)

*Current text: [18](../architecture/18-api.md) §1.5, §2.2, §2.3, §3.1, §3.2.*

### 9. Site UI (extends 0010 §8 and §11)

*Current text: [19](../architecture/19-site-ui.md) §1.3, §1.5, §2.4, §2.5.*

### 10. Storage (extends 0013 §4 and §5)

*Current text: [03](../architecture/03-storage-caches-and-search.md) §4.5, §4.6, §4.16, §5, §12.3, §13.*

### 11. Permissions (extends 0016 §2)

*Current text: [09](../architecture/09-security-and-moderation.md) §2.2, §8.4.*

### 12. Scatterbase

*Current text: [22](../architecture/22-crates-and-stack.md) §1.3.*

### 13. Crates (amends 0005 §2)

*Current text: [22](../architecture/22-crates-and-stack.md) §2.1.*

## Consequences

- **Every automated edit has a named agent and a named operator**, structurally, on every instance that ever holds it. Wikimedia's bot policy achieves this by asking; here the wiki knows.
- **Pywikibot works** as a subsidiary with a bot-password-shaped key, which was the acceptance test of 0008 §12 and had no path before this ADR.
- **A person's login and a bot's credentials never touch.** Revoking a key, or a compromised script, cannot affect an interactive account, and a compromised identity provider cannot authenticate a bot.
- **Approval is a group membership**, so the bot flag, its rate and its autopatrol arrive together and are one bureaucrat action, already logged.
- **Rate limits have a home**, and the question of bot speed is one row in one table.
- **Blocks compose downward.** Blocking a person blocks their bots; this is the only inheritance, and it is the one that matters for abuse.
- **No cross-tenant bots**, as there are no cross-tenant accounts. A farm bot is one subsidiary per tenant.
- **Third-party tools acting for a person are not covered here.** QuickStatements-style OAuth consumers need the instance to be an OAuth server, which is [0025](0025-oauth-server.md). The rule that carries over is fixed now: a tool acts as one of the person's subsidiaries, never as the primary account, so "automated editing is done by subsidiaries" holds for delegated tools as for scripts.
- **One more registry file** (`grants.toml`) and one more private table.

## Open questions

- **Q1. OAuth server for delegated tools.** *Settled by [0025](0025-oauth-server.md).*
- **Q2. Name patterns.** Whether to require a suffix by default, and what the rules for account names are ([0010](0010-site-ui.md) Q10, settled by 0010 A6).
- **Q3. Per-key change tags.** *Settled by [0025](0025-oauth-server.md) §4.*
- **Q4. Bootstrap login for `owner`.** *Settled by A3, with the built-in `password` issuer of 0007 A3.*
- **Q5. Adminbots.** Whether a subsidiary may be added to `sysop` at all, or only to a narrower group, as some Wikimedia projects require.
- **Q6. Key rotation.** Whether to enforce an expiry by default, and whether to notify the operator before one.
- **Q7. Default limits** in §5, once measured against real bot and human editing rates.
- **Q8. Subsidiaries of subsidiaries** are refused; whether an organisation account (a primary account held by a group of people) needs a different shape is a policy question for instances that want one.
- **Q9. Signing the creation of an entity whose ID the server mints.** *Settled by A33.*
- **Q10. What a signature covers on a page edit.** The preimage is over the content and comment parts, and a page's text is the record's fourth part ([0015](0015-record-format-and-partition-registry.md) A71), so a signature in that form covers the title, model and summary and not the text. Whether the preimage takes every further part a payload type declares, or the page operation carries a hash of its text, is a change to the record format; until it is decided `action=edit` takes no signature.

## References

- [Manual:Bot passwords](https://www.mediawiki.org/wiki/Manual:Bot_passwords) and [Special:BotPasswords](https://www.mediawiki.org/wiki/Special:BotPasswords) (labels, grants, IP ranges, `Name@label` login)
- [Manual:$wgGrantPermissions](https://www.mediawiki.org/wiki/Manual:$wgGrantPermissions) and [Special:ListGrants](https://www.mediawiki.org/wiki/Special:ListGrants)
- [Manual:$wgRateLimits](https://www.mediawiki.org/wiki/Manual:$wgRateLimits) and [API:Ratelimits](https://www.mediawiki.org/wiki/API:Userinfo)
- [Wikidata:Bots](https://www.wikidata.org/wiki/Wikidata:Bots) and [Wikipedia:Bot policy](https://en.wikipedia.org/wiki/Wikipedia:Bot_policy) (operator disclosure, approval, adminbots)
- [Manual:Log actions](https://www.mediawiki.org/wiki/Manual:Log_actions) (`newusers/create2`)
- [Pywikibot: BotPasswords](https://www.mediawiki.org/wiki/Manual:Pywikibot/BotPasswords)
- [RFC 6750 — Bearer token usage](https://www.rfc-editor.org/rfc/rfc6750)

## Amendment log

### A1. Crate table

- **Date:** 2026-09-27
- **Source:** 0005 §2
- **Change:** supersedes §13
- **Summary:** 0005 §2 is the one crate table CI checks, and carries every change this section listed (0005 A20).

Replaced text: §13 of this ADR.

### A2. OAuth tokens and pending subsidiaries

- **Date:** 2026-09-27
- **Source:** 0025 §3–4
- **Change:** extends §1, §2; amends §4
- **Summary:** A subsidiary created in an OAuth authorization is `pending` until a bureaucrat approves it; tokens are subsidiary credentials like keys, and their grants intersect the permissions as a key's do; keys carry no tag, since a label is private state. §2 and §4 had been given the clauses in place. This settled Q1 and Q3.

Replaced text: not recorded; §4 had spoken of keys alone, and the sentence on tokens was added in place.

### A3. Decisions of 2026-09-27 (evening)

- **Date:** 2026-09-27
- **Source:** Direct: James, decisions of 2026-09-27 (evening)
- **Change:** extends §4; amends §12
- **Summary:** Client signing keys (decision 4). Beside its API keys, a subsidiary may hold one or more **signing keys**: Ed25519 keypairs the operator generates, whose public half is registered as a `scatter:v0/key` record in the `actors` partition (0015 §1, as amended) and whose private half the instance never sees. The operator registers, rotates and revokes them from the subsidiary's keys section and `POST /account/subsidiaries/{name}/signing-keys`; registration and revocation project as `key/register` and `key/revoke` log events (0011 §6.1), public like the operator relation. A write submitted with a `signature` (as a field of the change set or page operation, or an `X-Triplespace-Signature` header on a REST write) is verified against the actor's current key before the append, and the record's attestation part carries it. A signature never grants anything and is never required by default; `site` configuration may require one for the `bot` group (`signing.require_for_bot`), which is what an instance that wants third-party-verifiable bot attribution turns on. History rows and "About this edit" (0010 §5–6) show a *signed* mark with the key ID, and the record and proof routes (0012 §5) return the signature so a third party can check it against the export bundle. `triplespace-cli` and the reference SDK produce the canonical CBOR of the content and comment parts and sign it; Pywikibot does not, and works unsigned. Primary accounts hold no signing key, for the reason they hold no API key: a person's edits are attributed by session, a program's by credential. §12's attestation half is therefore no longer open. The bootstrap login for `owner` (decision 1) is the built-in `password` issuer recorded as 0007 A3: a primary account still holds no key or token; a password is a binding. This settled Q4.

Replaced text: §12 of this ADR.

### A4. File rate classes

- **Date:** 2026-09-30
- **Source:** 0039 §15
- **Change:** extends §5
- **Summary:** Three classes for files, with MediaWiki's names: `upload`, `renderfile` (thumbnails rendered on a miss) and `renderfile-nonstandard`.

### A5. The parse class

- **Date:** 2026-09-30
- **Source:** 0042 §16
- **Change:** extends §5
- **Summary:** A class `parse` counts expansions a client asks for directly: `action=parse` with `text`, `action=expandtemplates` and server preview. Default 60 / 600 per minute.

### A6. Instance-job subsidiaries follow the primary role

- **Date:** 2026-09-30
- **Source:** 0046 §5, §8
- **Change:** amends §1
- **Summary:** An instance job needs a subsidiary of an account on the tenant that is primary when the job is submitted (`ts-runjob` is an instance right for such jobs). When the role is transferred, `triplespace-cli primary accept` creates sync subsidiaries on the new primary; jobs already running finish under theirs.

Replaced text: §1 of this ADR.

### A7. The export class and a sysop row for jobs

- **Date:** 2026-10-01
- **Source:** 0047 §8, §12
- **Change:** amends §5
- **Summary:** A class `export` counts exports (default 30 / 300 per hour for `user` / `bot`). The `job` class gains a `sysop` row, 10 per hour, so that an administrator who is not a bot can start a Nuke or a job revert.

Replaced text: §5 of this ADR.

### A8. Converted to the 0050 format

- **Date:** 2026-10-01
- **Source:** 0050 §13
- **Change:** consolidates §1–13
- **Summary:** A1–A7 were folded into the Decision. The open questions were numbered. No decision changed. Before this, A3's signing keys and A4–A7 were blockquotes, and A2 had been written in place. The file before conversion is commit `0b26a3a`.

### A9. The `fork` rate class

- **Date:** 2026-10-01
- **Source:** 0054 §8
- **Change:** extends §5
- **Summary:** Forks started count in a new class, 5 per hour for `user` and 100 for `bot`; the seeding runs under the repository's fetch budget, not the user's.

### A10. Key format, labels, login responses, bearer tokens

- **Date:** 2026-10-03
- **Source:** Direct: James, decision of 2026-10-03 (`triplespace-accounts`, `triplespace-api-action`, `triplespace-server`, `scatter-adapter-internetdomains`)
- **Change:** extends §4, §8
- **Summary:** A key ID is 16 random bytes and a secret 32, both URL-safe base64 without padding, presented as `{key ID}.{secret}`; the stored hash is the SHA-256 of the secret, a fast hash being right for a 256-bit random secret. A label is 1–64 ASCII letters, digits, `-`, `_` or `.`, unique per subsidiary, and never `@`. `action=login` answers in MediaWiki's shape: `{"login": {"result": "Success", "lguserid", "lgusername"}}`, `NeedToken` with a fresh `token` (an anonymous session is opened for it), `WrongToken`, or `Failed` with a `reason`; a primary account's name is `Failed` with `"code": "ts-use-oauth"`. A bearer request is stateless but still carries a CSRF token on writes (0056 §1): `meta=tokens` with a bearer header derives it from the key ID, as a session's is derived from the session ID. `meta=userinfo` for a subsidiary carries `operator` (the operator's actor key) and `grants` (the key's) as top-level fields. `triplespace subsidiary create|key|keys|revoke` are the operator's CLI, until the account page exists.

### A11. The `query` rate class

- **Date:** 2026-10-04
- **Source:** 0059 §6
- **Change:** extends §5
- **Summary:** A `query` class, 30 / 300 per minute, counting SPARQL queries started and on-demand scope refreshes. Concurrency is bounded instance-wide by `query.max_concurrent` (0059 §6), which is not a rate limit.

### A12. One counter key form

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** corrects §5
- **Summary:** Rate-limit counters are `rl:{class}:{key}` here and in 0014 §4 alike, the key being the actor key or, for anonymous requests, the IP; §5 had written the form as `rl:{class}:{actor key}` and 0014 §4 differently. (PENDING C4)

Replaced text: §5 of this ADR.

### A13. `createaccount` as in MediaWiki

- **Date:** 2026-10-08
- **Source:** Direct: James, design discussion of 2026-10-08
- **Change:** corrects §11
- **Summary:** `createaccount` governs self-registration and creating an account for another, as in MediaWiki, and so also creating a subsidiary (§2); its default group is `universe`, and a private tenant removes it from `universe` (0056 §3 stands). §11's `autoconfirmed` default goes. A subsidiary a new user creates is `pending` until approved (0025 §3), which is what kept the right from needing a threshold. (PENDING C12)

Replaced text: §11 of this ADR.

### A14. The `federation` rate class

- **Date:** 2026-10-09
- **Source:** Direct: James, design discussion of 2026-10-09
- **Change:** amends §5
- **Summary:** ActivityPub fan-out has its own rate class, `federation`, counted per instance against the delivery queue (`ops.delivery`, 0021 §8) and never against the posting actor; it joins the class table, and the `notify` class keeps only the requests an actor initiates (0022 §7, 0022 A8). The counters sentence, which keyed every class by actor or IP, no longer holds for this class. (PENDING F13)

Replaced text (§5): the counters sentence as A12 quotes it.

### A15. Current text relocated to the architecture chapters

- **Date:** 2026-10-09
- **Source:** 0050 §14
- **Change:** relocates §1–§13

### A16. `read` is counted lazily, and `maxlag` includes composition lag

- **Date:** 2026-10-09
- **Source:** 0083 §1
- **Change:** extends §5
- **Summary:** The `read` rate class is counted for authenticated principals only once a per-process count of their reads has passed a fraction of the limit, and never for a response served from L0 or L1, so the cost of the class on a cached page is nothing; anonymous reads are counted by IP as before. The chapter also has inbound `maxlag` answer for the larger of replica lag and the tenant's local-partition composition lag (0084 §5), not for the actor's rate. (REVIEW G15)

### A17. Hand-made subsidiaries are never pending; the sync subsidiaries start in `bot`

- **Date:** 2026-10-09
- **Source:** Direct: James, design review of 2026-10-09
- **Change:** corrects §2, §11; extends §1
- **Summary:** `pending` is an OAuth-only status: a subsidiary created on the OAuth consent page is pending until approved, and a subsidiary created by hand from `Special:Account` or `POST /account/subsidiaries` is a member of `user` from its first record, whoever its operator is and however new their account; "a subsidiary a new user creates is pending until approved" is struck. The MCP requirement is the `basic` grant, which every key and token carries. `triplespace-cli instance create` creates the instance's sync subsidiaries beside `local:1` and puts them in the `bot` group at creation, as `primary accept` does on a transfer. `view.actor` gains `editcount` and `created_at`, maintained by the activity projection from local `edit` rows, erased included and job rows excluded, from which the implicit `autoconfirmed` group is computed. (REVIEW G40)

Replaced text: 07 §4.2, §4.3; 09 §8.4.

### A18. `editentity` and `createeditmovepage` cover `property-create`; `editentity` covers `ts-linkproperty`

- **Date:** 2026-10-09
- **Source:** 0016 A32
- **Change:** amends §4
- **Summary:** With `property-create` held by `user` by default (0016 A32), a key needs a grant that covers it for a client to create properties. `editentity` covers it, so a key made for entity editing (the client compatibility suite's `editentity` and `highvolume`) creates properties as a session does; `createeditmovepage` covers it too, as Wikibase's grant of that name does, so a Pywikibot user's usual grants behave as on a stock Wikibase. `editentity` also covers `ts-linkproperty`, as it covers `ts-link`; a key still exercises it only where the account holds it.

Replaced text: 07 §5.3.

### A19. The `createaccount` class; anonymous requests are counted by IPv6 /64

- **Date:** 2026-10-17
- **Source:** 0087 §4
- **Change:** extends §5; corrects §5
- **Summary:** A `createaccount` class counts accounts created and account requests filed by the caller's address key, whoever the caller is: 6 per day for every group, as MediaWiki's `$wgAccountCreationThrottle` is set on Wikimedia wikis, with `noratelimit` exempt; over it, `action=createaccount` answers `acct_creation_throttle_hit`. **Correction:** §5 keyed an anonymous request's counters on its IP address, which for IPv6 limits nothing, since a host commonly holds a whole /64 and can rotate through it. The chapter text is 07 §6.2 and §6.3.

Replaced text: 07 §6.3.

### A20. Long-window counters without a shared cache are kept in Postgres

- **Date:** 2026-10-18
- **Source:** 0087 A1
- **Change:** amends §5
- **Summary:** An instance without a shared cache still counts most classes in process, approximately, but the `createaccount` counter and 0087's two `badlogin` counters, whose windows are a day and ten minutes, are kept in Postgres in `private.rate_event`, so that spreading attempts over the replicas of a pool or waiting for a restart does not reset them. The chapter text is 07 §6.3.

Replaced text: 07 §6.3.

### A21. Reserved prefixes

- **Date:** 2026-11-06
- **Source:** 0102 §2
- **Change:** extends §2
- **Summary:** A subsidiary's name may not begin with an offered issuer's reserved prefix (`{label}-`), so that under strict names no bot can sit on a name a provider username would produce (`ts-name-reserved`; 07 §2.10).

### A22. Rate-limit classes for mirrored pages

- **Date:** 2026-11-16
- **Source:** 0053 §11
- **Change:** extends §5
- **Summary:** The `upstream` rate-limit class also counts live history fetches of a mirrored page, and the `parse` class a reader who forces a foreign-page fetch with `action=purge`. This records an extension made when 0053 was written, on 2026-10-01: its heading has said so since then and the chapter text has carried it, but this log had no entry. No text changes with this entry. Chapter text: 07 §6.2.

### A23. The account page's Subsidiaries section and its routes

- **Date:** 2026-11-19
- **Source:** Direct: Claude, while building `Special:Account`'s Subsidiaries section and `/account/subsidiaries`, 2026-11-19; unconfirmed
- **Change:** extends §2, §8, §9
- **Summary:** Five calls made building the operator's half of §2, §8 and §9. (1) `subsidiaries.max_per_account` counts the operator's subsidiaries that are not retired, so retiring one frees a place; reactivating one is not refused at the cap. (2) A key's secret is shown on the page that answers the issue form, never through a redirect, and that page is sent with `Cache-Control: no-store`, so the secret is in no URL, history entry or cache; the API's answer gives the bot-password login name `{name}@{label}`, the secret, and the bearer form `{key ID}.{secret}`. (3) `GET /account/subsidiaries` also lists the grants a key may carry, since the site reaches the grant registry only through the API (22 §1.2 rule 6), and whether the reader may create one, the cap and how many count against it, and the suggestion. (4) A key is revoked with `DELETE /account/subsidiaries/{name}/keys?key_id=…`, and its expiry is given in whole days, 1 to 3650. (5) Renaming, retiring and reactivating are the operator's alone, and a retired subsidiary is neither renamed nor issued a key until reactivated. Not built yet: `subsidiaries.name_pattern`, a key's IP ranges, the warning before a key expires, and signing keys. Chapter text: 07 §4.2, 07 §4.4, 19 §2.4.

### A24. A subsidiary's user page reads its operator from `list=users`

- **Date:** 2026-11-19
- **Source:** Direct: Claude, while building the identity line of a subsidiary's user page, 2026-11-19; unconfirmed
- **Change:** extends §8, §9
- **Summary:** Four calls made building the user-page half of §9. (1) `list=users&usprop=operator` answers, for a subsidiary, its operator's name, `subsidiarystatus` (`active`, `pending` or `retired`), and `botrequestpage` while it holds no `bot` and `subsidiaries.request_page` is set, so the page needs one request and no `GET /settings`; `usprop=subsidiaries` answers a primary account's subsidiaries as `{name, status}`. An operator or subsidiary whose name is hidden from the reader is left out. (2) **Request bot approval** is shown to the operator alone, since nobody else can act on it. (3) A retired subsidiary's line reads "Retired bot operated by {Name}", beside 07 §4.3's "(pending approval)". (4) The line replaces the page kind, shows on the user page before it is written, and is left out rather than failing the page when the lookup fails. Chapter text: 19 §1.3.

### A25. The Contributions header's operator relation

- **Date:** 2026-11-19
- **Source:** Direct: Claude, while building the Contributions header of §9, 2026-11-19; unconfirmed
- **Change:** extends §9
- **Summary:** Three calls made building it. (1) Both ends of the relation link to the other account's contributions, not its user page, since the reader is following contributions. (2) A primary account's header lists every subsidiary whose name the reader may see, retired and pending ones marked, in name order. (3) The header reads `list=users&usprop=operator|subsidiaries` (A24), and is left out rather than failing the page when that lookup fails. Chapter text: 19 §2.5.

### A26. The `read` class is counted by a layer of the API's router, in process

- **Date:** 2026-12-05
- **Source:** Direct: Claude, while building the `read` rate class that the embedded page is exempted from (SCA-397), 2026-12-05; unconfirmed
- **Change:** extends §5
- **Summary:** The `read` class is enforced, the first class that is counted outside Postgres, with four calls. (1) A layer of the API's router counts every request but the health check before its handler runs, and resolves the caller to do so; the handler takes that caller in place of looking the session up again. (2) The counters are in process, the approximate counting §5 allows an instance without a shared cache; the shared `rl:` counters and the lazy counting of authenticated reads wait for the shared cache layer (0014 §4). (3) A counter's key carries the tenant, and an anonymous request with no connection address, one made in process, is not counted. (4) Over the limit a page of the embedded site is answered 429 with `Retry-After` in plain text, not in the site's frame. The policy is the defaults of §5 until `ts-config` can set it. Chapter text: 07 §6.3.

### A27. An approved subsidiary is autoconfirmed

- **Date:** 2026-12-06
- **Source:** Direct: James, 2026-12-06, on finding that a subsidiary could not move a page under the default groups
- **Change:** extends §2
- **Summary:** `autoconfirmed` was a person's account's alone, so `move` and the rest of that group reached no subsidiary and the `createeditmovepage` grant did nothing for one. A subsidiary that holds the `bot` group and is not pending is now treated as autoconfirmed, on top of the bot flag: its operator answers for it and a bureaucrat has reviewed it. "Approved" is read as holding `bot`; a subsidiary without the flag stays as it was. `rollback` stays `sysop`'s. Chapter text: 09 §3.4.

### A28. A job keeps the grants it was submitted with

- **Date:** 2026-12-08
- **Source:** 0118 §6
- **Change:** extends §6
- **Summary:** A queued job keeps the grants of the credential that submitted it, and the runner evaluates the actor's current groups and blocks intersected with them, so a job does nothing its submitting key could not have done by hand; the runner had evaluated the account with no credential. Chapter text: 07 §4.6; 09 §9.5.

Replaced text: none.

### A29. A key that creates entities takes `createeditmovepage` as well as `editentity`

- **Date:** 2026-12-08
- **Source:** Direct: Claude, while building the creation check of 0016 A54, 2026-12-08; confirmed by James, 2026-12-09, who adds no permission of its own for creating an item
- **Change:** amends §4
- **Summary:** The `editentity` grant stays without `createpage`, so a key that creates items or properties takes `createeditmovepage` too, as on a stock Wikibase. 0016 A54 has a new entity ask `createpage` as well as `edit`; `editentity` covers `edit` and `property-create` and not `createpage`, so a key with `editentity` alone (the one the Quickstart issued, and the acceptance test's bot) stopped creating entities the moment the check was built. A18's claim that such a key "creates properties as a session does" no longer holds for `editentity` alone. The other choice was to add `createpage` to `editentity`, which keeps those keys working. It was built first and the attack battery (`tools/acl_check.py`, "bot edits a page without the grant") refused it: `createpage` is one permission for entities and document pages, so every `editentity` key already issued would begin creating document pages. Narrowing what issued keys do was taken over widening it. The Quickstart and the acceptance test's bot now take both grants; the client-compatibility suite already did. A permission of its own for creating an item, which would let `editentity` create entities and no pages, is the third choice and is James's to make. Registry: `grants.toml`. Chapter text: 07 §5.3.

Replaced text: 07 §5.3.

### A30. Issuer subsidiaries

- **Date:** 2026-12-15
- **Source:** 0122 §9
- **Change:** extends §4
- **Summary:** A credential registry's issuers are subsidiaries with signing keys in the `credential-issuer` group, several at once for redundancy, each with its own key; they sign every award and refusal and run off the instance host (07 §5.4; 25 §4.2).

### A31. Signing keys and signed entity writes as built

- **Date:** 2026-12-17
- **Source:** Direct: Claude, while building client signatures on the write path, 2026-12-17; unconfirmed
- **Change:** extends §4, §8, §10
- **Summary:** Eight calls made building signing keys and signatures on entity writes. (1) The routes are `GET`, `POST` and `DELETE /account/subsidiaries/{name}/signing-keys`, shaped as the API-key routes: `POST` takes `public_key` (32 bytes, base64) and `expires_days`, `DELETE` takes `?key_id=`; refusals are `ts-bad-key`, `ts-signing-key-limit`, `ts-no-signing-key` and `ts-signing-key-revoked`. (2) A subsidiary holds up to eight unrevoked keys and any of them signs, so rotation is registering the new key and revoking the old; registering a held key changes its expiry and keeps its `valid_from`; a revoked key is never registered again; `valid_from` is the time of registration. The log event is `key/rotate` when the subsidiary already holds a current key or the record changes one's validity. Retiring a subsidiary leaves its signing keys as they are, since a retired account writes nothing. (3) `view.signing_key` is the projection, one row per actor and key ID, a revoked key keeping its row. (4) On the Action API the signature is the parameter `ts-signature`, JSON in the record route's shape with the signature in base64, on every Wikibase write module; a write that appends several records carries an array, one signature for each in order, and a count that differs is `ts-bad-signature`. The server builds the operations as it does for any write and verifies each signature against the record it is about to append, so the client must state the operation the write becomes; nothing is filled into a signed part. (5) `ts-bad-signature` carries, under `expected`, the canonical bytes of the content and comment the server would have appended and their preimage, in base64: the caller submitted what they are made from, and without them a client cannot tell which byte differed. (6) `signing.require_for_bot` is read against the account's kind, every subsidiary, not membership of the `bot` group as §4's text had it, because a hand-made subsidiary holds no group and 0122 §9 relies on the setting for issuers; and it is enforced only on the writes that can carry a signature, entity writes today, with the new refusal `ts-signature-required`. A subsidiary's page edits, thread posts, moves and uploads stay unsigned and allowed under it. (7) Page edits take no signature, and no REST write takes `X-Triplespace-Signature`: see Q10, and no REST route writes an entity. (8) `triplespace-client` gains `scatter-log` and `scatter-zbase32` as dependencies, so that it signs with the substrate's own canonical encoding, preimage and key ID (22 §1.2 rule 4). Not built: signed creation under a minted ID (Q9), the *signed* mark in the site, signing in `triplespace-cli`, and `verify` checking client signatures. Chapter text: 07 §5.4; 01 §2.4; 03 §4.5; 18 §2.3, §3.2; 16 §2.3; 23.

Replaced text: 07 §5.4; 01 §2.4.

### A32. A signing key signs for one account

- **Date:** 2026-12-17
- **Source:** Direct: Claude, while fixing the signing-key finding of the 2026-12-17 code review, 2026-12-17; confirmed by James, 2026-12-18
- **Change:** extends §4
- **Summary:** A signing key is registered to one account on a tenant. Registering a public key that another account of the tenant has registered, revoked or not, is refused with the new code `ts-signing-key-taken` (409), and a signature verifies only for the account that registered its key first, so that a copy registered before this check signs for nobody else. Without it an account could register another's public key and replay a write the other signed as its own: the preimage covers the content and comment, not the actor (01 §2.4). Registration takes a transaction-scoped advisory lock on the tenant and key ID before the check, so two accounts registering one key at once cannot both pass it. The check is per tenant, as `view.signing_key` and the `actors` partition are; the same public key on two tenants is left allowed, which a signed record copied between tenants could exploit, and an instance-wide check would tell one tenant's operator that a key is in use on another: James's to decide. An account that registers a key before its holder does (having learned the public key elsewhere) keeps it, and the holder must use another. Chapter text: 07 §5.4.

### A33. A signed create is made under an ID the client reserved

- **Date:** 2026-12-17
- **Source:** Direct: James, design discussion of 2026-12-17
- **Change:** amends §4
- **Summary:** A client that signs the creation of a numbered entity first reserves the ID: it asks the server for one, the server mints it from the tenant's ordinary sequence and records it against the account, and the client then signs and sends a create that names it. The server accepts a create under a stated ID only from the account it reserved that ID for, and only once; a reservation that is never used lapses and leaves a gap in the sequence, which is never filled. So the content a signature covers holds the entity's ID and its statements' IDs before it is signed, the server still fills nothing into a signed part, and a subsidiary under `signing.require_for_bot` can create an entity, which a credential registry's award needs (0122 §9). The alternatives were keyed awards, whose IDs the client chooses, which would have changed how a status list's position is derived from the award's number (25 §5.1), and moving the minted ID out of the signed content, a change to the record format. Settles Q9. The route, the reservation's lifetime and `create-or-add` over HTTP are not built yet. The chapter text is 07 §5.4.

Replaced text: 07 §5.4.

### A34. How an ID is reserved, held and used

- **Date:** 2026-12-18
- **Source:** Direct: James, design discussion of 2026-12-18
- **Change:** extends §4, §8
- **Summary:** Four choices that A33 left open. (1) A reservation is a row of `ops.entity_reservation`, not a log record: the tenant, the ID, the account and when it lapses, deleted by the create that uses it. A lapsed reservation leaves no history, only its gap. (2) It lapses after `signing.reservation_ttl`, a tenant setting of 48 hours by default, as `files.stash_ttl` is for a stashed upload. (3) The route is `POST /entities/reserve` with `{type, count}`, `item` or `property` and up to 50 IDs in one call, answering `{ids, expires}`; it asks what creating an entity of the type asks, and the create asks it again. (4) The create is `action=wbeditentity` with `new=` and `id=` together, which was `param-illegal` before: it is accepted from the account that holds the reservation, signed or not, and the entity must not exist, checked in the write's unit of work with the reservation's removal. The alternatives were a log record or a row of `private` for (1), a fixed lifetime or none for (2), one ID a call for (3), and signed writes only for (4). `create-or-add` over HTTP is still not built. The chapter text is 07 §5.4.

Replaced text: 07 §5.4.

### A35. What building the reservation settled

- **Date:** 2026-12-18
- **Source:** Direct: Claude, while building `POST /entities/reserve` and the create under a reserved ID, 2026-12-18; unconfirmed
- **Change:** extends §4, §8
- **Summary:** Seven calls made while building. (1) An account holds at most 500 unused reservations in a tenant, so that it cannot run the sequence away; more is refused with `ts-too-many-reservations`, and a count outside 1 to 50 with `ts-reservation-count`. (2) A create under an ID the caller holds no reservation of is refused with `ts-id-not-reserved`, whether the ID was never reserved, is another account's, was used or has lapsed: the answer does not say which. An `id` that is not a numbered ID of the type `new` names is `param-illegal`. (3) A create that fails, a signature that does not verify among them, keeps its reservation, since the reservation is given up in the write's own unit of work. (4) Lapsed reservations of a tenant are deleted by the next reservation made in it; nothing else sweeps them, and a lapsed one is refused whether or not its row is still there. (5) The table is left out of a backup, as the upload stash is: a reservation lost with a restore leaves a gap, as a lapsed one does. (6) The content a create's signature covers is the whole entity as the server writes it, its empty `descriptions`, `aliases`, `claims` and `sitelinks` included; a refusal names it under `expected`. (7) The reservation asks `createpage`, `property-create` for a property, and the ACLs a new entity of the type is created under, and needs an account. The chapter text is 07 §5.4.

### A36. A credential request reserves an ID for a registry's issuers

- **Date:** 2026-12-18
- **Source:** Direct: James, design discussion of 2026-12-18 (0122 A17)
- **Change:** extends §4
- **Summary:** In a credential registry, a pending request to award holds the award's ID, minted when the request was filed, and a signed create under that ID is accepted from any member of `credential-issuer` and from no other account, without a reservation of the caller's own. The request is the reservation, held for the group, and is used up when the award is written or the request refused. Not built. The chapter text is 07 §5.4.

Replaced text: none.

### A37. Grants for uploading

- **Date:** 2026-12-18
- **Source:** Direct: Claude, while building the issuer command (0122 A21), 2026-12-18; unconfirmed
- **Change:** extends §4
- **Summary:** Two grants are added, with MediaWiki's names: `uploadfile`, covering `upload` and `reupload-own`, and `uploadeditmovefile`, covering those and `reupload`, `reupload-shared`, `upload_by_url` and `movefile`. No grant covered `upload` before, so no API key and no OAuth token could store a file, and a credential registry's issuer, which is a subsidiary, could not upload a credential. MediaWiki's `uploadeditmovefile` also covers `suppressredirect`, which stays with `createeditmovepage` here. The chapter text is 07 §5.3.

Replaced text: none.

### A38. A change to a signing key waits for the writes it signs

- **Date:** 2026-12-28
- **Source:** Direct: Claude, while building the checks of client signatures and authorities James asked for, 2026-12-28; unconfirmed
- **Change:** extends §4
- **Summary:** A signed write holds a shared lock on its key until it commits, and a registration or revocation of the key takes the lock alone and is dated once it has it. Before, a write could read the key as current while a revocation dated a moment earlier than the write was still to commit, and the log would then hold a record dated after its key was revoked. The service had accepted it rightly, but `verify` (0006 A76) could not tell it from a forgery. The lock is the one A32 already took on a registration. Signed writes under one key do not wait for each other. What the lock cannot cover is two servers of one instance whose clocks disagree: a revocation dated by the slower one can still precede a write it waited for. Chapter text: 07 §5.4.

Replaced text: none.

### A39. A bundle carries a signing key's records from its owner alone

- **Date:** 2026-12-29
- **Source:** Direct: Claude, while building the completion of 0129, 2026-12-29; confirmed by James, 2026-12-29
- **Change:** amends §4
- **Summary:** An export bundle that does not hold the tenant's `actors` carries, for each key that signs in it, the key records of the actor that owns the key, and no longer those of a later registrant of the same key. It follows from 0129 A5, which states A32's rule as a unique index on `view.signing_key`, so the table holds one row per key, the first registrant's, and the bundle reads its holders from the table. A later registrant's copy signs for nobody (A32), so a verifier that sees the owner's records alone reaches the same verdicts; only a log from before A32 can hold such a copy. Reading every registrant from the log instead, to keep the bundle as it was, was not taken: it would carry records that change no verdict. The projection likewise holds one row per key where it held one per actor and key. Chapter text: 01 §8.5, 07 §5.4.

Replaced text: 01 §8.5, 07 §5.4.

### A40. An account's public links are counted in the `link` class

- **Date:** 2026-12-30
- **Source:** Direct: Claude, while building the fixes of the 2026-12-30 review of 0126's branch, 2026-12-30; unconfirmed
- **Change:** extends §5
- **Summary:** `POST /account/links` and `DELETE /account/links/{target}` each count one act of the `link` class (30 a minute for `user`, 1,000 for `bot`), and answer `429` with `Retry-After` over it. Neither was counted: the class was described for entities' equivalence links and no route charged it. A removal is an erasure, with a record, a purge and a VACUUM of its own, so it costs the instance more than an edit; making a link begins a login with a provider. The act is counted once the caller and the CSRF token are checked, so that another site's form uses up nobody's count, and before the link is looked for, so that asking for links that do not exist is counted. `account` (10 an hour) was the alternative, and is for what guesses at a login; a holder who sorts out several links would meet it. Changed: 07 §3.1, §6.2.

Replaced text: 07 §6.2, the row `link`.

### A41. A response served from a cache is counted as any other

- **Date:** 2027-01-01
- **Source:** Direct: James, 2027-01-01, on checking SCA-718 against the code
- **Change:** amends §5
- **Summary:** A request the `read` class counts is counted whether or not L0 or L1 held the value it is answered with. It reverses the part of A16 that left a response served from L0 or L1 uncounted, which was never built; the rest of A16, the lazy counting of an authenticated principal's reads, stands. A read is counted, or refused, before its handler runs (A26), and only the handler looks in L1, once it has resolved who asks, whether they may read the target, and which version is current: a response whose value is cached still costs the API that work, so leaving it uncounted would let one caller ask for it without limit. What A16 set out to save, a round trip to the shared counter on every read, lazy counting already saves an authenticated principal, and an anonymous read makes one, as it did under A16. Looking in L1 before counting, or taking a count back once the handler has answered, were the alternatives. A page `triplespace-web` or a proxy answers from its own cache asks the API for nothing, and is not counted. Changed: 07 §6.2, §6.3.

Replaced text: 07 §6.2, the row `read`; 07 §6.3, the lazy counting of `read`.
