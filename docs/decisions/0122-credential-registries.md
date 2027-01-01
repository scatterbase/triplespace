# 0122. Credential registries

- **Status:** Proposed
- **Date:** 2026-12-15
- **Updated:** 2026-12-31 (A22)
- **Author:** James Hare / Claude Opus
- **Uses:** [0016](0016-permissions-and-access-control.md), [0039](0039-files-and-media.md), [0085](0085-settings-and-preferences.md), [0102](0102-strict-names-from-the-provider.md), [0111](0111-creating-a-tenant-by-request.md)

## Context

James is launching a paid certification, *Wikimedia Enterprise API Readiness*, beside a free
course on WikiLearn. WikiLearn runs Open edX and admits only Wikimedia OAuth logins. The paid
coursework, the capstone and the final exam are a module that only a paid cohort can see; an
instructor grades them there. What WikiLearn does not do is say, afterwards and to anyone, that a
given person holds the credential. That is the part James asked Triplespace to do.

Triplespace already had most of what a registry of credentials needs. The log is append-only and
its checkpoints are signed by the instance key (01 §4.2), so an award cannot be backdated or
quietly withdrawn once a checkpoint covers it, and witnesses make that hold even against the
operator. Inclusion proofs let a third party check one record without the log (01 §8.4).
Subsidiaries may hold Ed25519 signing keys whose private half the instance never sees, and a
signature in the attestation part says that the key's holder wrote the record (07 §5.4; 01 §2.4).
Account links are opt-in, re-authenticated and public (07 §3.1), and bindings are private
(07 §2.1).

Four things were missing. Only Wikimedia served login, and the profile handling assumed
MediaWiki's `sub`. A person's account could be linked only to a Wikidata account. A primary
account holds no signing key, so a credential an instructor wrote by hand would be attributed by
session and unsigned. And nothing produced a credential in a form that wallets, employers and
other badge platforms read.

The name a certificate shows was a question of its own. A common name can be claimed by anyone
who shares it, which is why the registry ties each holder to accounts they have proved they
control; but the name a verifier reads is still the weakest claim on the page, so it should come
from a provider and say which.

### Direction

James's direction, from the design discussion of 2026-12-15:

- **"Even if it's missing things like exams and submitting coursework, it can handle the component of verifying that a certain person received a certain credential."**
- **"People can log in with Wikimedia, GitHub, or LinkedIn. The common feature is tying authentication to a public profile. You can associate multiple accounts to bolster your profile and this is encouraged. Usernames are randomly generated. User pages are automatically generated based on connected identities and awarded credentials. In general, users don't have editing privileges."**
- **"Once an instructor grades it, they then go into the certification platform and award the credential to the customer. The certification is an entity and it is attached to the user profile via statement. Then an endpoint (ideally using some standard) is set up that provides information about the user, associated public profiles, and valid credentials."**
- **"Either way it's just the server signing things, which should be enough to avoid forgery."** (on whether to implement Scatterbase's two-party signing)
- **"I like the form idea; new tenant creation has a similar concept where requests are carried out by a separate process."**
- **"I would allow multiple subsidiaries (multiple instances of the same signing script) for redundancy."**
- **"If they overlap perfectly than that's great, but if there needs to be a separate attestation for Open Badges then that's fine."** (on signing Open Badges with the subsidiary's key)

## Decision

### 1. A tenant may be a credential registry

*Current text: [25](../architecture/25-credential-registries.md) §1.*

### 2. GitHub and LinkedIn as login issuers (extends 0088 §1)

*Current text: [07](../architecture/07-actors-and-accounts.md) §2.7; [25](../architecture/25-credential-registries.md) §2.1.*

### 3. The provider's display name is kept (amends 0088 §2)

*Current text: [07](../architecture/07-actors-and-accounts.md) §2.7; [25](../architecture/25-credential-registries.md) §2.1.*

### 4. Links to GitHub and LinkedIn accounts (extends 0007 §7)

*Current text: [07](../architecture/07-actors-and-accounts.md) §3.1; [25](../architecture/25-credential-registries.md) §2.1.*

### 5. Random names (uses 0102 §1, §6)

*Current text: [07](../architecture/07-actors-and-accounts.md) §2.11; [25](../architecture/25-credential-registries.md) §2.1.*

### 6. A registry's user pages are rendered, not stored (extends 0008 §6)

*Current text: [10](../architecture/10-pages-and-content-models.md) §3.4; [25](../architecture/25-credential-registries.md) §2.2, §5.3.*

### 7. Credentials are entities

*Current text: [25](../architecture/25-credential-registries.md) §3.*

### 8. Award requests (uses 0111 §1)

*Current text: [25](../architecture/25-credential-registries.md) §4.1, §4.3.*

### 9. The issuer (extends 0024 §4)

*Current text: [07](../architecture/07-actors-and-accounts.md) §5.4; [25](../architecture/25-credential-registries.md) §4.2, §4.3.*

### 10. Open Badges 3.0

*Current text: [25](../architecture/25-credential-registries.md) §5.1, §5.2, §5.3.*

### 11. Settings (uses 0085 §1)

*Current text: [25](../architecture/25-credential-registries.md) §6.*

### 12. API and UI

*Current text: [25](../architecture/25-credential-registries.md) §5.2, §6.*

### 13. Permissions (uses 0016 §4)

*Current text: [25](../architecture/25-credential-registries.md) §6.*

### 14. Log events

*Current text: [25](../architecture/25-credential-registries.md) §6.*

### 15. Crates

*Current text: [25](../architecture/25-credential-registries.md) §6.*

## Alternatives considered

- **Scatterbase's two-party signing, with a recipient signature.** Rejected: recipients bring no
  keys to a web service, and the account links already bind an award to its holder. What two
  parties buy here is had by keeping the issuer's key off the instance host (§9): the instance key
  and the issuer key are then held by different processes, so neither alone can both mint an
  award and rewrite the log.
- **Instructors write awards from their own accounts.** Rejected: a primary account holds no
  signing key (07 §5.4), so the award would be unsigned.
- **Awards as statements on a profile entity.** Rejected in favour of one entity per award
  pointing at its holder (§7): an award is then one signed record, revoked on itself, and the
  profile never changes.
- **Strict names.** Rejected for registries: a login under strict names holds one identity
  (07 §2.10), and holders are encouraged to link several.
- **Holding the paid course on WikiLearn and the credential there too.** Open edX issues its own
  certificates, but WikiLearn is run by the Wikimedia Foundation, cannot carry this registry's
  hooks, and holds no signing key of Scatter's.

## Consequences

- **A registry is an ordinary tenant.** Everything a credential needs is an entity, a log event, a
  subsidiary or a setting; nothing beneath the claim level knows credentials exist.
- **A compromised instance host cannot mint a credential that verifies,** and a compromised issuer
  cannot backdate one or remove one, as long as the issuer runs off the instance host.
- **Issuers are redundant.** Several issuer subsidiaries may run at once; an award names the
  request it carries out, so a request is carried out once.
- **The learning platform is outside.** Grading, the exam and access to the paid module stay in
  Open edX; the registry learns of a pass only through a request an instructor files.
- ~~**New login issuers cost code.** GitHub's profile is not OpenID Connect, so the issuer registry
  needs a field map, which its parser does not accept yet (pending allocation).~~ *The parser
  accepts the field map, and a new issuer is a registry entry (A2).*

## Open questions

- **Q1. Taking a request when two issuers race.** *Settled by §9: carrying out a request is idempotent.*
- **Q2. Open Badges status.** *Settled by §10: a Bitstring Status List, positioned by award ID and signed by issuers, with a long expiry.*
- **Q3. Linking the global Wikimedia account.** *Settled by §4: the global account is linked by its username, the central ID staying on the binding.*
- **Q4. A registry's own name for a holder.** *Settled by §7: a holder may provide one, labeled as provided by the holder.*
- **Q5. A shared credentials crate.** *Settled by §15: `triplespace-credentials`.*
- **Q6. The cryptosuite.** *Settled by §10: `eddsa-rdfc-2022`.*
- **Q7. The terms of the pinned Open Badges context.** `triplespace-credentials` compiles in a copy of 1EdTech's context file, `context-3.0.3.json`, since a proof must not depend on a fetched one (A11). The W3C's context is under the W3C Software and Document License; the Open Badges file is part of a 1EdTech specification, whose terms are 1EdTech's own. Is redistributing it unchanged inside a GPL-3.0-or-later program within those terms, or should the build take it from a path the operator supplies?
- **Q8. An issuer who does not run the registry.** The design assumes the party that issues is the party that operates the instance. A credential's proof does not depend on that: the issuer command is a client holding its own key (§9), and the server can neither forge a credential nor alter one. Four things an issuer takes on the server's word would become things a separate operator could abuse. Which key is the issuer's: the server builds the issuer profile and the key documents a verifier resolves (§10, §12), so it could publish a key of its own under the issuer's name. Which status list is current: the issuer signs each list, but the server chooses the one it serves, and the rule that it is never an older one (A19) is the server's own. What a request says: the issuer's checks run on the holder's name, links and request as the server gives them, and staff file requests unsigned (§8). Who is an issuer: the operator decides membership of `credential-issuer`, and a key's document is served only while its account is in the group (A20). Should a registry support an issuer whose identity is rooted outside it (a key published on the issuer's own domain, or key registrations that are signed and anchored under [0123](0123-anchors-and-beacons.md) §1), requests signed by the issuer's own staff, and a status list's freshness a verifier can check without trusting the server? Not a priority while issuer and operator are the same.

## References

- [Open Badges Specification v3.0](https://www.imsglobal.org/spec/ob/v3p0), 1EdTech, 2024.
- [Verifiable Credentials Data Model v2.0](https://www.w3.org/TR/vc-data-model-2.0/), W3C.
- [Data Integrity EdDSA Cryptosuites v1.0](https://www.w3.org/TR/vc-di-eddsa/), W3C.
- [WikiLearn](https://meta.wikimedia.org/wiki/WikiLearn), Wikimedia Foundation.

## Amendment log

### A1. Edit is restricted on the tenant, not on its local graph

- **Date:** 2026-12-17
- **Source:** Direct: James, review of the certification project plan, 2026-12-17
- **Change:** amends §1
- **Summary:** A registry restricts `edit` by its `tenant` ACL, to the `credential-issuer` group, rather than by an ACL on its local graph. James: "an edit restriction on the target reflects how the Triplespace tenant issuing the credentials will work—most users won't be able to edit." The tenant is the target that encloses everything in it, and its ACL is served today, while graph ACLs are deferred (09 §4.6); this changed 25 §1.

Replaced text: 25 §1.

### A2. An issuer may name a scope; how a provider's own subject and display name are read

- **Date:** 2026-12-17
- **Source:** Direct: Claude, while building the profile field map, 2026-12-17; confirmed by James, 2026-12-17
- **Change:** extends §2, §3
- **Summary:** Three calls made while building (07 §2.7). (1) An issuer's `oauth` table may name a `scope`, which the authorization request carries; `linkedin` names `openid profile`, without which LinkedIn's userinfo does not answer, and `wikimedia-central` and `github` name none, so what they are asked is unchanged. §2 gave the field map and no scope. (2) A provider's own subject is trimmed and kept as given, and refused when empty, over 255 bytes, or holding white space or a control character, so that a malformed profile cannot become an actor key. (3) The display name is kept trimmed, without control characters and cut to 255 characters, and cleared when a later profile gives none. Not yet run against GitHub's or LinkedIn's live endpoints: whether LinkedIn accepts the PKCE parameters the client always sends is unverified.

### A3. A random name is drawn when the account is made

- **Date:** 2026-12-17
- **Source:** Direct: Claude, while building random names, 2026-12-17; unconfirmed
- **Change:** amends §5
- **Summary:** Four calls made while building (07 §2.11). (1) The name is drawn when the account is made, and `Special:CreateAccount` shows no name beforehand: it says the name will be drawn and offers the button. §5 had the page show the drawn name; showing it first means holding it for the visitor or taking it back from them, and taking it back would let a person choose among drawn names. (2) Where the tenant reviews new accounts, the name is drawn when the request is filed. (3) The mode applies to the accounts people register; a subsidiary's name is still chosen by its operator, and the first administrator's by `instance create`, since an issuer subsidiary and an owner have to be nameable. (4) `Holder-` is reserved whether or not the mode is on, as the provider prefixes are.

Replaced text: 07 §2.11.

### A4. Drawn names begin `Account-`, and are placeholders

- **Date:** 2026-12-17
- **Source:** Direct: James, review of random names as built, 2026-12-17
- **Change:** amends §5
- **Summary:** A drawn name is `Account-` and eight base32 characters, not `Holder-`, and the reserved prefix is `Account-`. The name is a placeholder: it is shown where the site needs a username to function and nowhere by special effort, which confirms the first call of A3, that `Special:CreateAccount` does not show it before the account is made. James: "In general there isn't a need to show the randomly generated username since it's more of a placeholder. It should be shown in contexts where you are required to show a username for the site to function. But you don't need to go out of your way to show it." Nothing else in the registries or the code is named `Account-`. This changed 07 §2.11 and `login.names` in the settings registry.

Replaced text: 07 §2.11.

### A5. The link record, the link flow and its routes

- **Date:** 2026-12-17
- **Source:** Direct: Claude, while building account links, 2026-12-17; confirmed by James, 2026-12-17
- **Change:** amends §4
- **Summary:** Six calls made while building (07 §3.1). (1) A `link-account` record names its account by `foreign`, the actor key, or, with no `foreign`, by `issuer` and `username`, for an issuer whose login subjects are central IDs; both forms carry optional `username` and `name`. James chose this shape of three put to him on 2026-12-17, over publishing the central ID and over a username in the key position; the field names and bounds are the call. (2) Which form an issuer takes is `subject = "central"` in its `oauth` table, and the account's page is that table's new `page` template. (3) A link is made through a binding: an identity bound to another login is refused, and one bound to no login becomes a sign-in method of the holder's login in the same act, refused under strict names. §4 said the link is made through a provider the holder has a binding with; this lets a holder who signed in with GitHub link a Wikimedia account in one round trip, at the cost that the linked account can then sign in. (4) One live record stands for a link: a changed username or display name erases the record and writes it again, at the next login with that provider or the next link request, so that unlinking erases all there is. Appending a second record was the alternative, and would leave dropped names in history. (5) `POST /account/links` takes a form and answers `303` to the provider, as `/auth/{issuer}/start` does, and the flow has its own purpose, `account-link`; `DELETE /account/links/{target}` takes the foreign actor key or `{issuer}:{username}`, where the route catalogue had `{actor}`. (6) Every issuer the tenant offers for login can be linked. Not built by this entry's code: the RDF of a link, the prompt after an account is created, the Wikidata link of 0007 §7 step 2, and the public profile route. This changed 07 §3.1, 03 §4.5 and §4.16, `issuers.toml`, `routes.toml` and the `link-account` payload contract.

Replaced text: 07 §3.1.

### A6. The prompt for links and the holder's own name, as built

- **Date:** 2026-12-17
- **Source:** Direct: Claude, while building the link prompt and the holder's name, 2026-12-17; confirmed by James, 2026-12-17
- **Change:** extends §4; amends §7
- **Summary:** Four calls made while building (07 §3.1, §8.1; 25 §3). (1) The prompt for links is a page and links nothing by itself: after an account is created on a registry the site sends the holder to `Special:Account` with a notice, in place of the page they came from, and `action=createaccount` answers `tslinkprompt: true`. Linking the account they signed in with is then one press, not a consequence of signing up, since a link is public and only the holder's own request makes one. (2) The authentication that stands in for authenticating again is read as the one sign-in method of that issuer the account's login gained under five minutes ago; `POST /account/links` for that issuer then writes the link without a trip to the provider. A method added by a link request counts the same way. (3) An account made with a password is prompted too, where the registry allows passwords, though nothing links without the provider; an account created for someone else is not. (4) The holder's own name is the preference `credentials.name`: one line of at most 1000 bytes, as every string preference is, on the Interface tab, the tenant account's own and not the farm account's, and offered by `Special:Preferences` and `GET /account/preferences` only where `credentials.registry` is on. It replaces "in their account settings". Nothing reads it yet: the award that shows it is §7's.

Replaced text: 25 §3.

### A7. The public profile shows links, and a hidden account has none

- **Date:** 2026-12-17
- **Source:** Direct: Claude, while building the public profile route, 2026-12-17; confirmed by James, 2026-12-17
- **Change:** extends §4
- **Summary:** Two calls made while building `GET /actor/{key}` (07 §3.1). (1) An account whose name is hidden from the reader answers `actor-not-found`, the answer for an account that does not exist, and not a profile with the name left out: its links would name the person the hide covers. An operator or a bot whose name is hidden is left out of another account's profile. (2) A link on the profile has the shape `GET /account` gives the holder, `target` included, since the target is in the public record already. The RDF of a link is still not built: nothing in the code projects the metadata graph's accounts yet (0007 §7), and a link's triples wait on that.

### A8. A local file, two writes, and names from the award's ID

- **Date:** 2026-12-17
- **Source:** Direct: James, design discussion of 2026-12-17, decided (1)–(3); the file names in (2) and (3) and the rule in (4) are Claude's, while planning file uploads; confirmed by James, 2026-12-17
- **Change:** amends §7, §9, §10; extends §1
- **Summary:** Four changes found while planning the uploads a registry needs. (1) The `credential` role is `localMedia`, not `commonsMedia`: the document is an upload in the tenant's own File namespace, which is what `localMedia` names (12 §7.1). (2) An award is carried out in two signed writes, not one change set: the award item first, then the upload of its credential and the `credential` statement. The credential's status entry takes its position from the award's ID, which the server mints, so the credential cannot be signed before the award exists. The file is `File:Credential {award ID}.json`, so a second issuer's upload finds it there and reads that as done, which keeps carrying out a request idempotent. (3) A status list is `File:Credential status {n}.json`, each signing a new version of the one file. (4) An issuer that finds an award with no `credential` statement finishes it, whoever began it, so an issuer that stops between the two writes leaves nothing undone. A registry tenant also allows the `json` file type (0039 A18). The chapter text is 25 §1, §3, §4.3, §5.1.

Replaced text: 25 §3, §4.3, §5.1.

### A9. How the stored credential and status list are answered

- **Date:** 2026-12-17
- **Source:** Direct: Claude, while building `GET /credential/{id}` and `GET /credential/status/{n}`, 2026-12-17; confirmed by James, 2026-12-17
- **Change:** extends §10, §12
- **Summary:** Six calls on how the two routes that read stored bytes answer. (1) Anything they cannot serve is one answer, 404 `ts-no-credential`: a tenant that is no registry, an ID that is not a local item's, an award the caller may not read or with no `credential` statement, a file the caller may not read or that is not a JSON document, and a list number not written as an issuer writes it, in decimal with no leading zero. (2) An award's status is read from its statements of every rank but deprecated: `revoked` where a `revoked` statement stands, whatever it holds, else `expired` where an `expires` statement's time has passed; an expiry that names no instant, such as a year alone, does not expire the award here, the credential's own `validUntil` being what a verifier checks. (3) `?status=1` answers `{status, credential}` as `application/json`, the credential parsed from the stored bytes. (4) The `ETag` is the bytes' SHA-256 with the status, and every answer is `no-cache`, so a revocation shows on the next read while an unchanged answer costs a 304. (5) Both answers carry `Access-Control-Allow-Origin: *`, exposing `Credential-Status`, since a verifier is usually a page on another origin. (6) A status list has no `Credential-Status` header. The chapter text is 25 §5.2.

### A10. How a registry's user page is drawn and its writes refused

- **Date:** 2026-12-17
- **Source:** Direct: Claude, while building the rendered user page, 2026-12-17; confirmed by James, 2026-12-17
- **Change:** extends §6
- **Summary:** Five calls made while building (25 §2.2; 10 §3.4). (1) The site draws the page, from `GET /actor/{key}`: the API's own page reads (`action=parse`, `action=query`) still say a registry's user page does not exist, since no page does. (2) So that the site can ask by the title, `GET /actor/{key}` takes a user name as well as a key, as `/activity?actor=` does, and on a registry answers `registry: {required_link}`, which is also how the site knows the title is a profile. (3) Only the root title with no `action` is drawn; a name with no account, or one hidden from the reader, is an ordinary title with no page, and a subpage is too. (4) Writes are refused in `action=edit` and `action=move`, a move from or to the `User` namespace included; import, revert and rollback are not checked, since a registry has no stored user page for them to act on unless it had some before the setting was turned on. (5) The page shows links only: its credentials wait on awards (§7, §8), and the JSON-LD form at `{base}/user/{id}` on the accounts' RDF (A7). Where the profile cannot be read, the site shows the title as an ordinary page's and no error.

### A11. The canonical form comes from the `oxrdf` family, behind a check for undefined terms

- **Date:** 2026-12-17
- **Source:** Direct: James, review of the `eddsa-rdfc-2022` spike, 2026-12-17, decided (1); (2)–(6) are Claude's, while building `triplespace-credentials`, 2026-12-17; confirmed by James, 2026-12-18
- **Change:** amends §15; extends §10
- **Summary:** `triplespace-credentials` takes JSON-LD expansion from `oxjsonld` and RDFC-1.0 from `oxrdf`'s `rdfc-10` feature, with `sha2`, beside `serde_json` and `ed25519-dalek`, and stays pure. (1) A spike held the two crates to the W3C's `eddsa-rdfc-2022` vectors and to pyld's canonical form of an Open Badges award and a status list: the first vector's canonical forms, hashes and signature are reproduced byte for byte, and so are pyld's forms. Writing our own would mean owning JSON-LD context processing and expansion, some seven thousand lines in `oxjsonld`, most of which the two contexts a credential names exercise; `oxjsonld` is of the family 22 §1.2 rule 5 names and adds three crates to the build. (2) A document with a term none of its contexts defines is refused, found by expanding it a second time under a catch-all vocabulary put first: `oxjsonld` has no safe mode, and Data Integrity asks one of a signer. The same check turns a fault of `oxjsonld` 0.2.8 into a refusal: a node with two types that each bring a scoped context gets only the last, which the W3C's second vector shows. No node of a registry's credentials has two such types. (3) Base58btc, for a proof's value and a `Multikey`, is written in the crate rather than taken from one. (4) `oxjsonld` and `oxttl` each pin one release of `oxrdf`, so the three move together, here to `oxrdf` 0.3.6, and `getrandom` moves to 0.4 with it. (5) Checking a document accepts the first proof by this cryptosuite for `assertionMethod` that verifies, with the key given by the caller for the proof's `verificationMethod`, and leaves the key's validity at that time to the caller; contexts are a value passed in, the pinned set being Verifiable Credentials 2.0 and Open Badges 3.0.3. (6) The vectors are a sample set, `docs/samples/vc-di-eddsa/`. The crate holds the canonical form, the proof and `Multikey` so far; the Open Badges mapping and the status lists are not built. The chapter text is 25 §5.1, §6.

Replaced text: 22 §2.1.

### A12. What the server checks before it serves a stored credential

- **Date:** 2026-12-18
- **Source:** Direct: Claude, while building the check of a stored credential, 2026-12-18; unconfirmed
- **Change:** extends §10, §15
- **Summary:** Five calls made building the check. (1) A stored document is served only if it is the kind the route serves (`OpenBadgeCredential` for an award, `BitstringStatusListCredential` for a status list) and one of its proofs verifies by `triplespace-credentials`, which also refuses a term its contexts do not define (A11). (2) The proof's `verificationMethod` must be `{tenant base}…/credential/key/{key id}`, the key a signing key of this tenant, in force at the proof's `created` (registered by then, not expired, not yet revoked), and its account in `credential-issuer` when the document is read. Without the last, anyone who may upload could replace a status list with one signed by a key of their own. (3) Each proof is tried alone, with the key its own `verificationMethod` names, so the key that verifies is the one whose standing was checked. (4) A document that fails is answered as a missing one, 404 `ts-no-credential`, with the reason in the server's log; where the newest version of a status list fails, no older version is served in its place. (5) A proof's `created` is the issuer's own statement and is not compared with the upload's time, so a proof dated in the future passes. Not done: a bound on the work of canonicalising an uploaded document, which `oxrdf` does not offer. The chapter text is 25 §6.

### A13. What an award's credential and a status list hold

- **Date:** 2026-12-18
- **Source:** Direct: Claude, while building the Open Badges mapping and the status lists in `triplespace-credentials`, 2026-12-18; confirmed by James, 2026-12-18
- **Change:** extends §10; amends §15
- **Summary:** `triplespace-credentials` builds an award's `OpenBadgeCredential`, an achievement's `Achievement` and a status list's credential from plain values, and the calls it took are these. (1) The crate is given the values the roles hold, already read, and has no edge to the Wikibase crates: reading an award's statements is the issuer's and the server's. (2) The name an award shows is the subject's `identifier`, one `IdentityObject` of `identityType` `name`, unhashed, which is where Open Badges puts a recipient's name; where the name came from is the credential's `description`, a sentence the caller words, because neither context has a term for it and a term of our own would need a third context that verifiers fetch. (3) The credential's `name` is the achievement's label. An achievement's `criteria` is the `criteria` statement's address as the criteria's `id`, and an empty object where the item has none, Open Badges requiring the member; its label and description are given in one language, the contexts having no language maps for them. (4) A status entry's `id` is the list's IRI with `#{index}`, the list's subject is the list's IRI with `#list`, and a list names its issuer by IRI where an award embeds the profile. (5) A list's GZIP header carries no time and no system, so the same bits give the same text; reading one refuses fewer than 131,072 bits and more than 1 MiB once decompressed. GZIP is `flate2` and base64url is `base64`, both in the workspace already, which the crate map gains as edges. The issuer profile's verification methods are not built. The chapter text is 25 §5.1.

Replaced text: 22 §2.1.

### A14. A credential's answer names the record that holds it

- **Date:** 2026-12-18
- **Source:** 0123 §9
- **Change:** extends §12
- **Summary:** `GET /credential/{id}?status=1` is to answer with `record` beside `status` and `credential`: the partition and offset of the upload that stored the signed bytes, whose time bounds `GET /record/{partition}/{offset}/time` gives, so that a verifier need not trust the proof's `created` (25 §5.2; 01 §4.6). Not built.

Replaced text: none.

### A15. A request's members, and the issuer's checks in one place

- **Date:** 2026-12-18
- **Source:** Direct: Claude, while building the issuer's checks in `triplespace-credentials`, 2026-12-18; confirmed by James, 2026-12-18
- **Change:** extends §8, §9, §15
- **Summary:** Five calls made building the first part of the issuer. (1) The checks of 25 §4.3 are a pure decision in `triplespace-credentials`: the caller reads the request, the holder, the achievement and what already names the request, and is told whether the request is done, refused and why, or to be carried out, so the issuer and the server share one reading of the rules. (2) The members under a request's `request` are named: `holder`, `name`, `name_source` (a login issuer, or `self`) and `expires` for an award; `award` and `reason` for a revocation. (3) What already names the request is looked at before the actor's entitlement, so a request once answered stays answered. (4) A revocation of an ID that is no award's had no reason among the five; it is refused with a sixth, `ts-credential-award`. An award already revoked is done, not refused. (5) A request lacking the members its `act` needs is not a refusal: the API is not to file one, and an issuer that meets one reports it. The issuer itself, filing a request and the server's use of these checks are not built. The chapter text is 25 §4.1, §4.3.

Replaced text: none.

### A16. Qualifier roles, random request IDs, one award write after the upload, and a route for issuers

- **Date:** 2026-12-18
- **Source:** Direct: James, review of the issuer's first part, 2026-12-18, choosing among options put to him; the loser's stray file in (3) is Claude's reading of the consequence, which A17 removes
- **Change:** amends §9; extends §7, §8, §11, §12
- **Summary:** Four decisions. (1) The role map gains two roles, `name-source` and `revocation-reason`, the qualifier properties of `recipient-name` and `revoked`, as settings `credentials.property.name-source` and `credentials.property.revocation-reason` (25 §3). (2) A request's key is `credential:{n}` with `n` random, 128 bits in z-base-32, so a registry needs no sequence of its own (25 §4.1). (3) An award is one signed write, made after its credential is uploaded: the issuer reserves the award's ID (0024 A33), signs and uploads the credential under it, then creates the award complete with its `credential` statement. This replaces the two writes of A8, whose reason, that the server mints the ID, no longer holds. An award never exists without its credential; the issuer that loses a race, or stops after its upload, leaves a signed file that names no award, which no credential route serves and which it asks to have deleted (25 §4.3). (4) An issuer reads pending requests, and the facts its checks need that are not public, from `GET /credential/requests`, answered to members of `credential-issuer`: the holder's account, links and provided name, and the requester's entitlement at the request's offset (25 §4.3). The route, the two settings' use and the issuer are not built.

Replaced text: 25 §4.3.

### A17. The award's ID is minted when the request is filed

- **Date:** 2026-12-18
- **Source:** Direct: James, design discussion of 2026-12-18, choosing convergence over a composite write and over a credential held in the award's own record
- **Change:** amends §8, §9
- **Summary:** A request to award carries the ID its award is to have, minted from the tenant's ordinary sequence when the request is filed and written in the request's `params`. Every issuer carries the request out under that ID: it uploads `File:Credential {ID}.json` and creates the item, and either write that finds another issuer's already there is done, so two issuers that race leave one file and one award, and an issuer that stops after its upload is finished by the next run. An issuer reserves nothing; the server accepts a create under a pending request's ID from any member of `credential-issuer` (0024 A36). This removes the stray file A16 left with the issuer that lost a race, and its deletion. It is not atomic: a file may exist for a time before its award does, served by no credential route. The alternatives were one call that commits the upload and the award together, a new write mechanism, and holding the credential in the award's record, which would undo A8. A refused request leaves its number unused. The chapter text is 25 §4.1, §4.3 and 07 §5.4.

Replaced text: 25 §4.3.

### A18. The request routes, and what building them settled

- **Date:** 2026-12-18
- **Source:** Direct: Claude, while building the credential request routes, 2026-12-18; confirmed by James, 2026-12-18, who changed calls (4) and (5) and decided call (6)
- **Change:** amends §9; extends §7, §8, §12
- **Summary:** Three routes carry requests: `POST /credential/requests` files one, `GET /credential/requests` lists them, and `POST /credential/requests/{id}/refusal` is an issuer's refusal. Six calls were made building them. (1) Filing checks the right and the request's shape only; a request whose holder, link or name fails is filed and refused by an issuer, as 0111 has it for tenants. (2) The list is read by holders of `ts-requestcredential` as well as by issuers, without the facts, so that the site can show what became of a request. (3) The `entitled` fact is what filing established: the server files only for a holder of the right, so the route answers true for every request whose actor is still attested, and does not re-evaluate rights at a past offset, which no projection keeps. (4) Where `credentials.require_link` is `none`, `holder` is the account's actor key, a registry's account names being placeholders. (5) A request to award reads as `awarded` once the item its ID names exists and its `request` statement names the request, as `{partition}/{offset}` with the partition written as the record route names it, so that a stray item at that number closes nothing; that only an issuer can create that item (0024 A36) is not built. (6) A refusal is the issuer's own signed record, as §9 has every write of an issuer: the issuer composes the refusal's event, with its own time, and signs it with the comment; the server appends those bytes, filling nothing in, after verifying the signature against them, refuses a time more than five minutes from its clock, and under `signing.require_for_bot` refuses an unsigned refusal from a subsidiary. The signature check of 0015 §1, until now made only on entity writes, is opened to any record a client composes. A request stays attested and unsigned, since staff file from a browser session with no key; the issuer's signature on the award is what vouches for the outcome. A refusal is appended only while the request is the newest record under its key, and a second one answers `refused: false`, in place of an edit conflict on a base offset. In the body, a revocation's reason is `revocation_reason`, `reason` being the public comment. The chapter text is 25 §4.1, §4.3.

Replaced text: 25 §4.3.

### A19. A stored document is served only by its own route, and a status list never older than one stored

- **Date:** 2026-12-18
- **Source:** Direct: Claude, while fixing the findings of the daily review of 2026-12-18, 2026-12-18; confirmed by James, 2026-12-19
- **Change:** extends §10, §15
- **Summary:** Two calls added to the check before serving (A12). (1) A stored document's `id` must be the IRI of the route that serves it, `{tenant base}…/credential/{award ID}` for an award and `{tenant base}…/credential/status/{n}` for list `n`, as A13 builds them, under either REST base the route is served at, as (2) of A12 reads a proof's key; without it, an award's `credential` statement could name another holder's file, or one list's file hold another list, and either would be served. (2) A status list is refused, answered as a missing one with no older version in its place, where an older version of its file passes the same check and gives a later `validFrom`: otherwise anyone who may upload could store a list an issuer signed before a revocation and undo it. Only older versions that claim a later `validFrom` are verified, so a list re-signed in order costs no extra proof check; an older version whose bytes are erased or gone counts for nothing; and a list whose `validFrom` equals the newest stored one's is served, since two issuers that sign at once write the same bits. The alternative weighed for (2) was a stored high-water mark per list, which needs a table and a writer, where the file's own versions already hold the answer. 25 §6.

Replaced text: none.

### A20. An award is a create under its request's ID, and the documents the registry builds

- **Date:** 2026-12-18
- **Source:** Direct: Claude, while building the issuer's award write and the issuer documents, 2026-12-18; unconfirmed
- **Change:** amends §9; extends §10, §12
- **Summary:** Four calls. (1) An award is written with an ordinary signed create under the ID its request names, not with `create-or-add` matched on its `request` statement: since A17 the ID is what ties the write to the request, and a signed write covers one record whose bytes the client states, which the job path's match does not give. (2) An issuer whose create finds the award already written is answered `ts-credential-awarded` with the ID, or `editconflict` where two creates crossed, and nothing is appended; this stands in for a matched write that answers with the award as it stands. (3) The issuer profile lists a `Multikey` for each key in force of each member of `credential-issuer`; a key's own document is served, revoked or not, while its account is a member, and not after it leaves, as A12 has it for a credential the key signed. (4) An achievement is built in `site.language`; an item with no label in it, or with a `recipient` statement, is answered as missing. The three documents are `application/ld+json`. Whether a third-party verifier resolves `verificationMethod` on the profile under the Open Badges contexts alone has not been tested. The chapter text is 25 §4.3, §5.2.

Replaced text: 25 §4.3.

### A21. The issuer command

- **Date:** 2026-12-18
- **Source:** Direct: James, design discussion of 2026-12-18, for calls 1 to 4; Direct: Claude, while building the issuer command, 2026-12-18, for calls 5 to 11; unconfirmed
- **Change:** amends §9, §13; extends §8, §10, §15
- **Summary:** Eleven calls. James chose: (1) the issuer stays a command of `triplespace-cli`, which takes `triplespace-client` and `triplespace-credentials`; the crate map already lets the binaries depend on any crate. (2) It signs in with the secret of one of its subsidiary's API keys, as a bot password, over `https`. (3) `GET /credential/requests` answers an issuer with the registry under `registry`: base, name, content language, the role map and the status lists' validity, so the issuer reads no setting. (4) The issuer signs the bytes the server would append, which `ts-bad-signature` returns, once it has checked that they say what it meant and no more, rather than repeat the server's normalising. Made while building: (5) `credential-issuer` holds `upload`, `reupload` and `reupload-own`, where §13 gave it nothing: a new subsidiary holds none of them, and an issuer that cannot upload cannot issue. (6) The issuer polls the request list, every 30 seconds by default, rather than read the activity stream. (7) The list's facts say, for a pending revocation, whether the award stands, is revoked or is no award, and give each link's login issuer by name. (8) An award's statement IDs are drawn from the request and the role, and its label is the achievement's label and the name shown. (9) An issuer signs a status list for any list that has an award and is not served yet, and reads the revoked awards from the requests' states, so an award revoked by other means than a request is not in the list. (10) The base of a registry's documents is `{tenant base}/w/rest.php/triplespace/v0`, where the credential routes are served, for the three documents the registry builds (A20) and for what the issuer builds, so every IRI resolves and a credential's `id` is its own route; the profile's `url` stays the registry's address, and the list gives both, as `base` and `site`. An issuer gives a status list no `validFrom` earlier than the standing list's. (11) The signing key file is 64 hexadecimal digits, written by `credential key --generate` and never overwritten. An upload carries no `ts-signature`, under `signing.require_for_bot` too: the proof in the file is what vouches for it. The chapter text is 25 §4.2, §4.3, §5.1, §6.

Replaced text: 25 §4.2, §6.

### A22. A proof is not held against the time its key was registered

- **Date:** 2026-12-31
- **Source:** Direct: Claude, while building the fixes of the 2026-12-31 review, 2026-12-31; unconfirmed
- **Change:** amends §10 (A12)
- **Summary:** A stored credential or status list is served whatever its proof's `created` says beside the time its key was registered; that the key is registered, had not expired or been revoked at `created`, and is an issuer's now, is asked as before. A12 asked that the key be registered by `created`. The first is read from the issuer's clock and the second is the log's time, which can be ahead of every clock after a restore or a migration (0013 A137): a document signed with a new key was then answered as missing until it was signed again after the clocks had caught up. The issuer profile already counts a key as in force from its record on (25 §5.2). What is given up is the refusal of a proof dated before its key's registration, which kept nobody out: `created` is the signer's own statement (A12, call 5), so whoever holds the key could write a later time. The other choice is to hold the upload's time against the registration's, both the log's, which would still refuse a document uploaded before its key was registered. Chapter text: 25 §6.

Replaced text: 25 §6.
