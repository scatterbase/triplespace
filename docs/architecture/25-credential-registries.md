# 25. Credential registries

This chapter covers a tenant that records credentials: who may sign in to it and how their public profile is built, credentials as entities, awarding and revoking them through requests that an issuer carries out with a key the instance never holds, and the Open Badges documents it serves. It assumes the log, attestation, client signatures, checkpoints and proofs from [01](01-log-and-records.md); entities and statements from [04](04-entities-and-identifiers.md) and [06](06-statements-and-properties.md); actors, bindings, links, subsidiaries and signing keys from [07](07-actors-and-accounts.md); tenants and the tenant request, whose shape the award request follows, from [08](08-tenants-and-instances.md); groups and ACLs from [09](09-security-and-moderation.md); the User namespace from [10](10-pages-and-content-models.md); and uploads from [12](12-files-and-media.md). Its settings are in [23](23-configuration-and-registry.md), its routes in [18](18-api.md), its special page in [21](21-special-pages.md), its log events in [16](16-logs-feeds-and-notifications.md) and its permission in [09](09-security-and-moderation.md).

## 1. A tenant as a credential registry

*Sources: [0122](../decisions/0122-credential-registries.md) §1, A1, A8.*

**A credential registry is a tenant with `credentials.registry` on** ([0122](../decisions/0122-credential-registries.md) §1). It is an ordinary tenant: its credentials are entities, its awards are made by subsidiaries, its requests are log events, and its rules are settings and ACLs. Turning the setting on changes four things: the tenant's user pages are rendered from data (§2.2); the award routes and `Special:AwardCredential` are served (§4, §5); the issuer's checks apply to every write to a credential entity (§4.3); and the tenant's account names follow `login.names` as the instance sets it, for which a registry is expected to choose `random` ([07](07-actors-and-accounts.md) §2.11). It also allows the `json` file type on the tenant, whatever the instance's `files.types` says, since a registry's credentials are uploads ([12](12-files-and-media.md) §3.1; [0122](../decisions/0122-credential-registries.md) A1).

**What a registry does not do.** Teaching, coursework, examinations and grading happen elsewhere, in a learning platform such as Open edX. The registry learns that someone passed only from a request a person files (§4.1). It holds the credential, the holder's proven accounts, and the record of who awarded what, when, and on whose authority.

**Who edits.** A registry's holders edit nothing. The tenant restricts `edit` by its own `tenant` ACL ([09](09-security-and-moderation.md) §4.7), the target that encloses everything in the tenant, to the `credential-issuer` group, which holds only issuer subsidiaries (§4.2): most of a registry's users cannot edit anything, and that is a fact about the tenant, not about one of its graphs ([0122](../decisions/0122-credential-registries.md) A1). Holders sign in, link accounts and read.

## 2. Holders and their profiles

*Sources: [0122](../decisions/0122-credential-registries.md) §2, §3, §4, §5, §6.*

### 2.1 Signing in and linking

*Sources: [0122](../decisions/0122-credential-registries.md) §2, §3, §4, §5.*

**A holder signs in with Wikimedia, GitHub or LinkedIn** ([0122](../decisions/0122-credential-registries.md) §2; [07](07-actors-and-accounts.md) §2.7). Signing in makes a binding, which is private and shown to no one ([07](07-actors-and-accounts.md) §2.1). **A holder's public profile is made of links** ([07](07-actors-and-accounts.md) §3.1): each is made only by the holder, after authenticating with that provider again, and one foreign account is linked to at most one holder. A registry prompts for links right after an account is created ([07](07-actors-and-accounts.md) §3.1), and encourages several, since each proven account is one more way a verifier can tell this holder from another with the same name ([0122](../decisions/0122-credential-registries.md) §4).

**A link to the learning platform's identity is required before an award** (`credentials.require_link`, by default `wikimedia-central`, the global Wikimedia account; [07](07-actors-and-accounts.md) §3.1): WikiLearn admits only Wikimedia logins, so the global Wikimedia account is the one key that joins a grade there to a holder here, and an instructor names the holder by it (§4.1). A holder who signed in with GitHub links a Wikimedia account before they can be certified.

**Names are random** ([0122](../decisions/0122-credential-registries.md) §5; [07](07-actors-and-accounts.md) §2.11): an account's name says nothing about the person, and the name a credential shows is the provider's display name, taken at the award (§3).

### 2.2 The profile page

*Sources: [0122](../decisions/0122-credential-registries.md) §6.*

**A registry's user pages are rendered, not stored** ([0122](../decisions/0122-credential-registries.md) §6; [10](10-pages-and-content-models.md) §3.4). `User:{name}` shows, from data at the time it is read: the account's name; its public links, each with the provider, the account's public page where the issuer has one, and whether it is the required link; and the credentials awarded to it (§3), current ones first, each with its achievement, date, expiry and status, and a link to its Open Badges document (§5). Nothing is written when a link or an award changes, so a profile page never goes stale and its history holds no bot edits. No user page in a registry can be created or edited, the holder's included; `User` subpages are refused with `ts-registry-userpage`. The same data is served as JSON-LD at `{base}/user/{id}` (§5.3).

**The site draws the page from the public profile.** `GET /actor/{key}` ([07](07-actors-and-accounts.md) §3.1), which takes a user name as well as a key, answers on a registry with `registry: {required_link}`, the issuer of `credentials.require_link` or `null`; where that is present the site draws `User:{name}` from the answer in place of a document page, and marks the link of that issuer as the one an award requires. Only the root title with no `action` is drawn this way: a name with no account, or one hidden from the reader, is an ordinary title with no page. The refusal of writes is `action=edit`'s and `action=move`'s, for a move from or to the namespace. The page shows no credentials until awards exist (§4), and the JSON-LD form is not served yet.

## 3. Credentials as entities

*Sources: [0122](../decisions/0122-credential-registries.md) §7, A8.*

**Two kinds of item** ([0122](../decisions/0122-credential-registries.md) §7). An **achievement** is an item that describes a credential that can be earned, such as *Wikimedia Enterprise API Readiness*: its label, description, criteria and the issuer's name for it. An **award** is an item that says one holder earned one achievement. Each kind is an ordinary item; what makes it one is the role its statements fill. A tenant names the properties that fill each role in its settings, `credentials.property.{role}`, so the registry fixes the roles and not the property IDs:

| Role | On | Datatype | Holds |
|---|---|---|---|
| `achievement` | award | item | The achievement earned |
| `recipient` | award | url | The holder's account IRI, `{base}/user/{id}` ([07](07-actors-and-accounts.md) §1.2) |
| `recipient-name` | award | string | The name the credential shows, with a qualifier naming the issuer it came from |
| `awarded` | award | time | When it was awarded |
| `expires` | award | time | When it lapses, if it does |
| `revoked` | award | time | When it was revoked, with a reason qualifier; absent while it stands |
| `request` | award | external-id | The request it carries out, as `{partition}/{offset}`; a designated identifier with a uniqueness index ([05](05-providers-and-ingest.md) §3.5) |
| `credential` | award | localMedia | The signed Open Badges document (§5), an upload in the tenant's own File namespace ([12](12-files-and-media.md) §7.1; [0122](../decisions/0122-credential-registries.md) A8) |
| `criteria` | achievement | url | What earning it requires |

**An award points at its holder; the holder's profile does not point at its awards.** One award is one record, signed once, and revoking it changes the award alone. The profile finds awards by looking up `recipient` (§2.2). The holder is named by the account IRI rather than the holder node of [07](07-actors-and-accounts.md) §3.1, which exists only while a link does.

**The name an award shows is the provider's display name at the award** ([0122](../decisions/0122-credential-registries.md) §3): the instructor picks it from the display names kept on the holder's links ([07](07-actors-and-accounts.md) §2.7), and the award records it with the issuer it came from, so a verifier reads "Jane Doe, as LinkedIn gives it". **A holder may also provide a name themselves,** as the preference `credentials.name` ([07](07-actors-and-accounts.md) §8.1), which `Special:Preferences` and `GET /account/preferences` offer only on a registry, and which is private until an award uses it; an award that shows it says so, with the source `self` in place of an issuer, and the profile and the Open Badges credential label it as provided by the holder. It is a snapshot either way: a later rename upstream, or a change to the holder's own name, does not change an award.

**A holder who vanishes** ([07](07-actors-and-accounts.md) §3.2) takes their awards with them: the issuer erases each award naming the account, with reason class `privacy`, as a step of the vanish. The erased records leave the gap [01](01-log-and-records.md) §5 describes, and the checkpoints still verify.

## 4. Awarding and revoking

*Sources: [0122](../decisions/0122-credential-registries.md) §8, §9.*

### 4.1 The request

*Sources: [0122](../decisions/0122-credential-registries.md) §8.*

**Deciding and doing are separate** ([0122](../decisions/0122-credential-registries.md) §8), as they are for tenants ([08](08-tenants-and-instances.md) §1.4): a person decides, by filing a **credential request**, and an issuer that holds the signing key carries it out (§4.2). The request is a `credential/request` log event in the tenant `log`, keyed `credential:{n}`, attested by an actor holding `ts-requestcredential` ([09](09-security-and-moderation.md) §2.2), and filed on `Special:AwardCredential` or through the API. Its `params` hold `act`, `award` or `revoke`, and the achievement; the rest is under `request`, which nothing projects: for `award`, the holder, named by their required link (the Wikimedia username the learning platform shows), the display name chosen and its issuer, and an expiry if any; for `revoke`, the award and the reason. Its comment part holds the public reason. Filing it is an ordinary write.

### 4.2 The issuer

*Sources: [0122](../decisions/0122-credential-registries.md) §9.*

**An issuer is a subsidiary with a signing key, in the `credential-issuer` group** ([0122](../decisions/0122-credential-registries.md) §9; [07](07-actors-and-accounts.md) §5.4), running `triplespace-cli credential issue`. It is a client of the API like any other, and should run on a host other than the instance's, so that the instance key and the issuer key are never held by one process: a compromised instance can then append but not sign as the issuer, and a compromised issuer can sign but not rewrite the log. The tenant sets `signing.require_for_bot`, and the issuer signs every write.

**Several issuers may run at once,** each its own subsidiary with its own key, for redundancy. Each reads the tenant's activity stream for requests and carries out every pending one it sees, with no lock or claim between them, because **carrying out a request is idempotent** (§4.3; [0122](../decisions/0122-credential-registries.md) §9): however many times a request is carried out, by one issuer or several, it leaves one award or one refusal.

### 4.3 Carrying out a request

*Sources: [0122](../decisions/0122-credential-registries.md) §8, §9, A8.*

**An issuer carries out a request as soon as it sees it,** after checking ([0122](../decisions/0122-credential-registries.md) §9):

1. that the request's actor holds `ts-requestcredential` at the request's offset;
2. for `award`: that the holder's account exists and has not vanished, that it holds the required link (§2.1), that the achievement is an item with no `recipient` statement, and that the name chosen is one the holder's links carry or the one the holder provided;
3. for `revoke`: that the award exists, is an award, and is not already revoked;
4. that no award or refusal already names the request; finding one, it is done.

For `award` it then makes **two signed writes** ([0122](../decisions/0122-credential-registries.md) A8). The first writes the award item, with every statement of §3 but `credential`. The second, once the award has its ID, uploads the award's Open Badges document (§5) as `File:Credential {award ID}.json`, such as `File:Credential Q1234.json`, and adds the `credential` statement naming it. One write cannot do both: the credential's status entry takes its position from the award's ID (§5.1), which the server mints, so the issuer cannot sign the credential before the award exists. For `revoke` it writes the `revoked` statement on the award. **The award is written with `create-or-add` matched on its `request` statement** ([05](05-providers-and-ingest.md) §3.5), and every value it carries is taken from the request, `awarded` being the request's time rather than the issuer's clock, so two issuers' awards for one request differ only in who signed them. In a credential registry a matched write to an award appends nothing and answers with the award as it stands, so the second of two issuers that race is told the request is carried out and writes no second award. The second write is idempotent by the file's title: an issuer whose upload finds the file there (`exists`, [12](12-files-and-media.md) §3.2) reads that as done, and the `credential` statement is added only where the award has none. An issuer that finds an award with no `credential` statement, its own or another issuer's that stopped between the two writes, finishes it. A `revoked` statement is added only where none exists, and a refusal is appended under the request's key with a base of the request's offset ([01](01-log-and-records.md) §7), so a second refusal of the same request is an edit conflict, which the issuer reads as done. A request that fails a check gets a `credential/refuse` log event under the same key, attested by the issuer, whose target is the request and whose `params.reason` gives the reason: `ts-not-entitled`, `ts-credential-recipient`, `ts-credential-link-required`, `ts-credential-achievement` or `ts-credential-name`. A request with neither an award nor a refusal is **pending**, and `Special:AwardCredential` lists the pending ones.

## 5. Open Badges 3.0

*Sources: [0122](../decisions/0122-credential-registries.md) §10.*

### 5.1 The credential

*Sources: [0122](../decisions/0122-credential-registries.md) §10, A8, A11, A13.*

**Every award carries an Open Badges 3.0 `OpenBadgeCredential`** ([0122](../decisions/0122-credential-registries.md) §10), a W3C verifiable credential in the 2.0 data model, which the issuer builds and signs when it writes the award. Its `issuer` is the registry's issuer profile (§5.2); its `credentialSubject` names the holder by account IRI, with the recipient name of §3 and the achievement; `validFrom` is `awarded` and `validUntil` is `expires`. Its proof is a Data Integrity proof by the cryptosuite `eddsa-rdfc-2022`, which Open Badges' own examples use, made with the issuer's Ed25519 signing key, over the credential expanded as JSON-LD with the Open Badges and VC contexts pinned as local copies, never fetched: the key that signs the award's record signs its credential too, under a separate signature over the credential's canonical form. The signed document is stored as an upload ([12](12-files-and-media.md)) named by the award's `credential` statement, so the credential a verifier fetches is the bytes the issuer signed, which the record's own signature also covers.

A verifier needs one valid proof, so a second proof by `eddsa-jcs-2022` could be added later without reissuing anything.

**What a proof covers** ([0122](../decisions/0122-credential-registries.md) A11). The canonical form is the document's JSON-LD expansion as N-Quads, one statement a line, sorted, with blank nodes named by RDFC-1.0 over SHA-256; the signature is over the SHA-256 of the proof options' canonical form, read under the document's contexts, followed by the SHA-256 of the document's. The pinned contexts are `https://www.w3.org/ns/credentials/v2` and `https://purl.imsglobal.org/spec/ob/v3p0/context-3.0.3.json`, and a document that names any other is refused. **A document with a term that none of its contexts defines is refused too**, by the signer and the checker alike: JSON-LD drops such a term in expansion without a word, so a proof would cover less than the document shows. A proof's value is the signature in multibase base58btc. Checking a document passes over proofs of other kinds and accepts the first by this cryptosuite, for the purpose `assertionMethod`, that verifies under the key its `verificationMethod` names; a proof that carries contexts of its own is accepted only where the document's begin with them. Whether that key was valid when the proof was made is for whoever resolves the key to say (§5.2).

**What the credential holds** ([0122](../decisions/0122-credential-registries.md) A13). Its `id` is its own route, `{base}/credential/{award ID}`, and its `name` is the achievement's label. The `issuer` is embedded as a `Profile` with the registry's name and address. The subject is an `AchievementSubject` whose `id` is the account IRI; the name the award shows is its `identifier`, one `IdentityObject` of `identityType` `name`, unhashed, and where that name came from (§3) is the credential's `description`, in words, since neither context has a term for it. The `achievement` is embedded as §5.2 serves it: its `id` the achievement's route, its `name` and `description` the item's label and description in the language the registry issues in, and its `criteria` the `criteria` statement's address as the criteria's `id`, an empty object where the item has none. `triplespace-credentials` builds the document from these values and knows nothing of entities; reading them from the award's statements is the issuer's work.

**Revocation is published as a Bitstring Status List** ([0122](../decisions/0122-credential-registries.md) §10), the one status method Open Badges 3.0 defines. Each credential carries a `credentialStatus` entry of type `BitstringStatusListEntry`, with `statusPurpose` `revocation`, naming a position in a list. **The position comes from the award's ID**: for the award `Q{n}`, list `n ÷ 131072` and position `n mod 131072`, the default list size, so nothing is allocated and issuers need not agree on anything. The entry's `id` is the list's IRI with `#{position}` ([0122](../decisions/0122-credential-registries.md) A13). Every award's credential names its list from the start, so revoking never reissues a credential; it adds the `revoked` statement, and the stored credential stays as signed. Expiry is the credential's own `validUntil`, not the list's business, and there is no suspension.

**A status list is a credential signed by an issuer, never by the instance key**, since a host that could sign it could revoke or reinstate any award. An issuer builds each list from the log, a bit set for every award with a `revoked` statement, signs it with `eddsa-rdfc-2022`, and stores it as an upload, `File:Credential status {n}.json` for list `n`, each signing a new version of that one file ([0122](../decisions/0122-credential-registries.md) A8); building one is deterministic, so any issuer may do it: the bits are 131,072, the first being the highest bit of the first byte, compressed with GZIP under a header that carries no time and no system, and written in multibase base64url ([0122](../decisions/0122-credential-registries.md) A13); a list names its issuer by IRI and its subject is the list's IRI with `#list`. Reading a list refuses one of fewer bits, or of more than 1 MiB once decompressed. Any issuer may build one, and two that do it at once write the same bits, the later version standing. A list is signed again after every revocation that touches it, and otherwise once a quarter of its validity has passed. Its `validUntil` is long, `credentials.status_validity` after signing, one year by default: an issuer that stops is noticed long before a list lapses, and a lapsed list makes a verifier report its credentials' status as unknown rather than valid. The route of §5.2 also reports an award's current status beside its credential, read from the log.

### 5.2 Documents the registry serves

*Sources: [0122](../decisions/0122-credential-registries.md) §10, §12, A9, A14; [0123](../decisions/0123-anchors-and-beacons.md) §9.*

| Route | Serves |
|---|---|
| `GET /credential/{id}` | The award's stored credential, as `application/vc+ld+json`, with a `Credential-Status` header, `valid`, `expired` or `revoked`, and the same in a JSON wrapper under `?status=1` |
| `GET /credential/achievement/{id}` | The achievement as an Open Badges `Achievement`, built from the item, unsigned |
| `GET /credential/issuer` | The issuer profile: the tenant's name and base, and each issuer subsidiary's current verification method |
| `GET /credential/status/{n}` | Status list `n`, the newest one an issuer signed, as `application/vc+ld+json` |
| `GET /credential/key/{key id}` | One verification method, a `Multikey` document for the key record of [07](07-actors-and-accounts.md) §5.4, so that a proof's `verificationMethod` resolves |

**The credential and the status list are read from the registry's uploads** ([0122](../decisions/0122-credential-registries.md) A9): the file the award's `credential` statement names, and `File:Credential status {n}.json`, each served as the bytes stored. Whatever cannot be served is answered alike, 404 `ts-no-credential`: a tenant that is no registry, an ID that is not a local item's, an award the caller may not read or that has no `credential` statement, a file the caller may not read or that is not a JSON document, and a list number not written in decimal with no leading zero. An award's status is read from its statements of every rank but deprecated: `revoked` where a `revoked` statement stands, whatever it holds, else `expired` where an `expires` statement's time has passed. An expiry that names no instant, such as a year alone, does not expire the award here; the credential's own `validUntil` is what a verifier checks. `?status=1` answers `{status, credential}` as `application/json`, the credential parsed from the stored bytes. It is to name the record that holds the credential as well, as `record`, the partition and offset of the upload that stored the signed bytes, so that a verifier can ask `GET /record/{partition}/{offset}/time` when those bytes existed without trusting the proof's own `created` or the instance's clock ([01](01-log-and-records.md) §4.6; [0123](../decisions/0123-anchors-and-beacons.md) §9; [0122](../decisions/0122-credential-registries.md) A14); this is not built. The `ETag` is the bytes' SHA-256 with the status, and every answer is `no-cache`, so a revocation shows on the next read and an unchanged answer costs a 304. Both answers carry `Access-Control-Allow-Origin: *` and expose `Credential-Status`, since a verifier is usually a page on another origin; a status list carries no `Credential-Status`.

A revoked or rotated issuer key stays resolvable, marked with when it was revoked, so that credentials signed before the revocation still verify.

### 5.3 The holder's profile

*Sources: [0122](../decisions/0122-credential-registries.md) §6, §10.*

`{base}/user/{id}` with `Accept: application/ld+json` serves the profile of §2.2 as JSON-LD: the account and its holder node with the linked accounts, as [07](07-actors-and-accounts.md) §3.1 projects them, and each current award by its credential route. The `rel="me"` links [17](17-federation-and-publication.md) §2.1 emits from public account links are emitted on the rendered page as well, so that a profile on another site that links back verifies.

## 6. Settings, permissions, routes and events

*Sources: [0122](../decisions/0122-credential-registries.md) §11, §12, §13, §14, §15, A11, A12.*

A registry's settings are `credentials.registry`, `credentials.require_link`, `credentials.status_validity` and the role map `credentials.property.*` ([23](23-configuration-and-registry.md) §3.2; [0122](../decisions/0122-credential-registries.md) §11), and `login.names = random` is an instance's ([07](07-actors-and-accounts.md) §2.11). Its one permission is `ts-requestcredential`, held by the `credential-staff` group; the `credential-issuer` group holds no permission of its own and is what the tenant's ACL on `edit` names ([09](09-security-and-moderation.md) §2.2; [0122](../decisions/0122-credential-registries.md) §13). Its routes are in [18](18-api.md) §3.2 and `Special:AwardCredential` in [21](21-special-pages.md) ([0122](../decisions/0122-credential-registries.md) §12). Its log events, `credential/request` and `credential/refuse`, are in [16](16-logs-feeds-and-notifications.md) §2.3 ([0122](../decisions/0122-credential-registries.md) §14). The Open Badges mapping, the canonical form and the proofs are in one crate, `triplespace-credentials`, which the issuer, a command of `triplespace-cli`, uses to build and sign credentials and the server uses to build the achievement, issuer and key documents and to check a stored credential before serving it, so the two never disagree ([22](22-crates-and-stack.md) §2.1; [0122](../decisions/0122-credential-registries.md) §15). The crate takes RDFC-1.0 from `oxrdf` and JSON-LD expansion from `oxjsonld`, of the family 22 §1.2 rule 5 names, rather than holding its own, and stays pure ([0122](../decisions/0122-credential-registries.md) A11).

**The check before serving** ([0122](../decisions/0122-credential-registries.md) A12). A stored credential or status list is served only if it is the kind the route serves, an `OpenBadgeCredential` for an award and a `BitstringStatusListCredential` for a list, and one of its proofs verifies (§5.1). The proof's `verificationMethod` must be `{tenant base}…/credential/key/{key id}`; the key must be a signing key of this tenant that was in force at the proof's `created`, registered by then and neither expired nor revoked yet; and its account must be in `credential-issuer` when the document is read, since otherwise anyone who may upload could replace a status list with one signed by a key of their own. Each proof is tried alone with the key it names, so the key that verifies is the one whose standing was checked. A document that fails is answered as a missing one (§5.2), with the reason in the server's log, and where the newest version of a status list fails no older version is served in its place. A proof's `created` is the issuer's own statement and is not compared with the time of the upload.
