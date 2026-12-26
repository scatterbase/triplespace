# 0128. Actors and credentials reach a response through checked types

- **Status:** Accepted
- **Date:** 2026-12-18
- **Updated:** 2026-12-25 (A13)
- **Author:** James Hare / Claude Opus
- **Uses:** [0007](0007-actor-identity.md), [0023](0023-moderation.md), [0117](0117-rollback.md), [0122](0122-credential-registries.md)

## Context

09 §6.3 hides an account's name everywhere a reader outside the group would see it, and [0118](0118-enforcement-below-the-handler.md) §4 made redaction "one function over a row, used by every list". For actors the code does not hold that:

- **The hide check is a free function each caller applies.** `acl_read::hidden_actors` returns a set of keys, and fifteen call sites in five crates each test it and then null what they think they should. `Viewer::hidden_names`, which does the same from the viewer, has no caller.
- **No function that returns an actor takes the viewer.** `queries::actors` returns raw names and keys (`name`, `names`, `display_names`, `name_here_or_shared`, `key_of`), and its header says that whether a name may be shown is the caller's to decide.
- **A redacted row still carries the key.** The feed clears a hidden actor's name and keeps `actor.key` beside a `hidden` flag, so every serializer must remember the flag; the jobs list nulls the name alone.
- **About 54 places in the two API crates write an actor's fields by hand** (`user`, `userid`, `by`, `owner`, `operator`, `subsidiaries`).

The review of 2026-12-18 found `GET /actor/{name}` answering a hidden account's name with its key, where 0122 A7 says a hidden account and a missing one answer alike (fixed by hand in PR 530). Reading the code for this ADR found two more of the kind, untested: `prop=imageinfo` takes uploaders' names from `display_names` with no hidden-name check (it tests the revision's own hidden bit only), and `action=rollback` takes the reverted actor's name from `name_here_or_shared` unchecked and writes it into the new record's summary.

For credentials, 25 §5.1 says a credential's `id` is its own route and its status position comes from the award's ID, and 25 §6 lists what is checked before a document is served: its kind, its proof, the issuer's key. The check (`credential.rs`, `check` and `issuer_key`) does those three and never compares the document with the route, so an issuer-signed status list from before a revocation, uploaded again, un-revoked its awards, and one award's statement could name another holder's file (review of 2026-12-18; fixed by hand in PR 530). `Stored`, the type the routes serve, has public fields and no mark of having been checked; `triplespace-credentials` already has the builders of the two route IRIs (`Registry::credential`, `Registry::status_list`), and the check does not use them.

Both are the shape [0118](0118-enforcement-below-the-handler.md) §1 named: a function hands out data without asking who is asking, or what it is for, so a route is right only if its author remembered.

### Direction

James's question, after the daily review of 2026-12-18: **"Are there architectural changes you would make that would prevent these kinds of leaks and gaps?"** To the four changes proposed in reply, of which this is the third: **"Draft the ADRs"**.

## Decision

### 1. An actor reaches a response only as the viewer may see it (extends 0118 §3, §4)

*Current text: [09](../architecture/09-security-and-moderation.md) §9.3, §9.9.*

### 2. A credential is served only once bound to its route (uses 0122 §10, §12)

*Current text: [25](../architecture/25-credential-registries.md) §5.4.*

## Alternatives considered

- **Extend the marker battery (0118 §12 rule 4) to hidden accounts.** It already plants an account whose name is hidden, and it looks for IDs as tokens (0118 A17). It would have caught the `/actor` answer only if the fixtures probed that route by the hidden name, and it cannot catch a name copied into a new record. Worth doing as well; it proves the rule, and the type makes the rule hard to break.
- **Bind the credential at write time only.** An award's issuer signs the document with its `id` set, so a check at upload would refuse a wrong one. It would not refuse a stale status list that is itself well-formed, which needs a comparison with the file's other versions at read time, so the check stays where the document is served.

## Consequences

- **A hidden actor's key cannot reach a serializer,** since the value that reaches it holds none, and a lookup by a hidden name cannot answer differently from a lookup by no name.
- **The fifteen hide checks become one,** in the viewer, and `Viewer::hidden_names` gets its callers.
- **A credential document cannot be served unless it is the document of the route that serves it.**
- **Cost.** The actor type touches the most code of the four ADRs: the 54 hand-written fields and about 20 name lookups in request paths, and the feed's row type. The credential type is small: one module, two routes, the check PR 530 writes, moved into a constructor.
- **Migration.** `ShownActor` and the viewer's two functions land first, beside the old ones; the serializers move a surface at a time; the raw name functions become system readers last, when nothing on a request's path calls them.
- **PR 530, now merged, fits without change.** Its check that a document's `id` is its route and that no other stored version of a status list is newer is what the constructor of 25 §5.4 does; under this ADR it moves there. Its `/actor` fix becomes what `Viewer::actor_named` returns.

## Open questions

- **Q1. Whether a record's own attestation shows the key of a hidden account.** *Settled by A6.*

## References

- The daily review of 2026-12-18, and PR 530.
- `docs/audits/access-control-2026-12-08.md`.

## Amendment log

### A1. A record names no actor hidden from anyone

- **Date:** 2026-12-20
- **Source:** Direct: Claude, while building the fixes for the daily review of 2026-12-20, 2026-12-20; unconfirmed
- **Change:** corrects §1
- **Summary:** A record that names another actor in its text, such as a rollback's summary, takes the name as a reader who may see no hidden name sees it, not as its writer does, because the log shows the record to every reader: a name hidden from anyone stays out, even when the writer may see it. §1's text, written on 2026-12-18, said the writer's view; 0117 A6, written the next day, and `action=rollback` say a name hidden from anyone is not written, and the two disagreed when a member of the suppression group rolls back an edit. The rest of §1 is unchanged. This follows 0117 A6 as it stands, which James has not confirmed. Chapter text: 09 §9.9.

Replaced text: 09 §9.9.

### A2. The checked credential types as built

- **Date:** 2026-12-22
- **Source:** Direct: Claude, while building 0128 §2, 2026-12-22; unconfirmed
- **Change:** extends §2
- **Summary:** `ServedCredential` and `ServedStatusList` are built in `triplespace-credentials`, and the two routes serve nothing else. Three calls were made. The crate is pure, so its one check takes the store's facts as inputs: the standing of each key a proof names, which the routes' module reads for the key IDs the crate lists, and the instance's reader of a time, so that the crate holds no second one. A proof's `verificationMethod` is held to the IRI `Registry::key` builds, where the module's own check accepted any path under the tenant's base that ended like a key's route. And a credential's `credentialStatus` may be a list that holds the award's entry among others, since the data model allows several and the rule is that the award's own is there; a credential with none, or with another award's, is refused. Check 3 is new: a credential stored without the status entry its award's ID gives is no longer served, which the issuer has always written. Chapter text: 25 §5.4.

Replaced text: 25 §5.4.

### A3. `ShownActor` and the viewer's makers, before the lists use them

- **Date:** 2026-12-22
- **Source:** Direct: Claude, while building 0128 §1, 2026-12-22; unconfirmed
- **Change:** extends §1
- **Summary:** `ShownActor` is built in `triplespace-projections`, with `Viewer::actor`, `Viewer::actors` and `Viewer::actor_named` as its only makers, and four callers use them; the lists, the Action API's serializer and the other callers are not moved. Three calls were made. A named actor holds its key and an optional name, since an actor can have a row with no name, or no row; §1 said the key and the name. The name is the tenant's row's, else the instance's, which is what a look-up by name already resolves through; two of the callers moved read the tenant's row alone before. And `Viewer::actor_named` takes what `GET /actor/{name}` takes, a name or a key, so a key that names a hidden account answers as none too, as that route already did. The makers read the hidden names with a statement on each call, as `acl_read::hidden_actors` does; the viewer's index does not hold them. Chapter text: 09 §9.3, §9.9.

Replaced text: 09 §9.3, §9.9.

### A4. An actor for every reader, and what to show for one with no name

- **Date:** 2026-12-22
- **Source:** Direct: Claude, while building 0128 §1, 2026-12-22; unconfirmed
- **Change:** extends §1
- **Summary:** `Viewer::actors_for_every_reader` is a fourth maker of `ShownActor`, and `ShownActor::display` gives the name, else what the actor's source called it, else the key; blocks, `action=rollback` and `prop=imageinfo` now read actors through the type. Two calls were made. §1's last rule asks for a `ShownActor` built for a reader who may see no hidden name, and no viewer stands for that reader, so the request's viewer makes it with a function of its own, at its own time and tenant, rather than a second viewer being built to ask. And a named actor also holds the raw value of 0007 §4, because `prop=imageinfo` and a thread show it for a surrogate; `name` still answers the account's name alone, which is what the REST API's `actor_json` writes. Chapter text: 09 §9.9.

Replaced text: 09 §9.9.

### A5. The remaining callers ask the viewer, and a job's account is a `ShownActor`

- **Date:** 2026-12-22
- **Source:** Direct: Claude, while building 0128 §1, 2026-12-22; unconfirmed
- **Change:** extends §1
- **Summary:** Every caller outside the owning crate that tested the hidden names itself now asks its viewer, and `acl_read::hidden_actors` is private to `triplespace-projections`. A job's account is written by `actor_json` from the reader's `ShownActor`, so `GET /jobs` and `GET /jobs/{id}` answer `actor: null` for a hidden account where they gave its key with no name; the client's `actor` is optional, the site shows the hidden marker with no link, and the OpenAPI file says so. Five calls were made. `Viewer::hidden_names` stays public, for a reader that withholds something for its author and writes no actor (a bundle's record parts, a diff's attribution, an imported post's fields): asking for a `ShownActor` there would read names nobody shows. `Viewer::for_actors` makes a viewer with no index, for the thread readers, which are handed the principal and the index apart; it goes when they take the viewer. A notification's and a job's names are the tenant's row's, else the instance's, as every `ShownActor`'s is, where they were the tenant's alone. A bundle and a thread test a hide at their viewer's instant and not at each read's, which hides for longer and never shows sooner, since a restriction only lapses. And the key on a job's row still decides whose the job is, so an account whose own name is hidden from it reads its job whole and sees no account on it. The feed is left: its rows carry a key and a flag that both APIs' serializers read, and Q1 asks what its record's own actor shows. A defect of A3 was found and corrected on the way: `Viewer::actors` gave a key asked for more than once no name, so an account with more than one autoblock in force lost its name in `list=blocks`, and a thread, which asks for each post's author, would have shown a repeated author by key. Chapter text: 09 §9.9.

Replaced text: 09 §9.9.

### A6. A record's own actor is a `ShownActor`, and the feed's rows hold one

- **Date:** 2026-12-23
- **Source:** Direct: James, design discussion of 2026-12-23
- **Change:** extends §1
- **Summary:** A record's own actor is shown as every other actor is: a hidden account's key is never written, in an attestation or anywhere else, and the alternative, leaving a record's attestation to the record's own hidden bit, is not taken. The key was public beside the name until the account was hidden, so whoever kept an old answer or a dump maps it back to the name; and a stable key ties the account's records together for a reader who kept nothing. Three things follow, decided with it. An event about a hidden account names no target, where 0023 A26 had it titled by the key. A feed asked for by a hidden account, as a target set or a filter, answers as one asked for by no account, since its rows would say what each of them withholds. And a reader outside the ACL's group can no longer tell that two hidden rows are one account's, which is the intent. Built with it: the feed's row holds an `Option<ShownActor>`, `None` for an erased attestation, hidden for an account hidden for everyone, for one an ACL hides from the viewer and for a record whose own actor is hidden; both APIs' serializers read it and so have no key to write. `ShownActor` carries the kind and the IRI a row gives. One call was Claude's, while building, and is unconfirmed: `ShownActor::in_fixture` makes a named actor with no viewer asked, for a test's row, since a test outside the owning crate could otherwise build no row with an actor. Chapter text: 09 §9.9.

Replaced text: 09 §9.9.

### A7. The Action API writes `user`, `userid` and `userhidden` in one function, and a raw name is an account's own

- **Date:** 2026-12-23
- **Source:** Direct: Claude, while building 0128 §1, 2026-12-23; unconfirmed
- **Change:** extends §1
- **Summary:** The Action API's `write_user` is the one function from a `ShownActor` to `user`, `userid` and `userhidden`, with `anon` and `temp`, and the feed lists, `prop=revisions`, `action=compare` and `prop=imageinfo` write them through it; an actor withheld on its record and a hidden one give the same answer. Four calls were made on the way. A block on an address named its setter by a raw name and number: it now takes the setter from the viewer and answers `byhidden` for a hidden one, as a block on an account does. A blocked account's own `blockinfo` leaves `blockedby` and `blockedbyid` out where the account may not see who set the block. An uploader in `prop=imageinfo` is named as a feed names an actor, so the raw value shows for an anonymous or imported surrogate alone, where it showed for any actor with no name. And the raw-name reader of `queries::actors` is `own_name`, for the account a session is being opened for, by a sign-in or by an invitation's code, which is told its own name as the session's identity is; nothing else calls it. The fields that name the account a write was asked about (`action=block`, `userrights`, `renameuser`) and `by` are still written where they are made. Chapter text: 09 §9.9.

### A8. The REST API writes an actor in one shape

- **Date:** 2026-12-23
- **Source:** Direct: James, design discussion of 2026-12-23
- **Change:** extends §1
- **Summary:** Every `actor` the REST API writes is an object of the key and the name, or `null` for an actor hidden from the reader, and no route writes a bare key; the alternative, a key-only form kept for the routes that had one, was not taken. Built with it: a revision's author in `GET /entity/{id}/changes/…` and `/compare` is written by `actor_json` from the reader's `ShownActor`, so a diff names its author where it gave a key; a subsidiary in `GET` and `POST /account/subsidiaries` and in a registered signing key's answer, the account an approved request made, and the caller in `GET /account` are objects too. Three calls were Claude's, while building, and are unconfirmed. The caller's own accounts (itself, a subsidiary it operates, an account its own request has just made) are written by `own_actor_json`, in the same shape with no viewer asked, as A7 has an account told its own name: an operator must be able to manage a bot whose name an ACL hides from it. The client's `ActorRef` reads a bare string as a key with no name, so that the site's recorded answers, which hold a revision's author that way, still read. And the instance's routes whose actor may be another tenant's account (a tenancy request's and a primary offer's, a backup key's, a credential request's) still write a key, since the viewer shows an actor by one tenant's rows. Chapter text: 09 §9.9.

### A9. Every account a response names is a `ShownActor`: in a write's answer, on a job's row and in the instance's routes

- **Date:** 2026-12-23
- **Source:** Direct: Claude, while building 0128 §1, 2026-12-23; unconfirmed
- **Change:** extends §1
- **Summary:** The three places §1 was not built are built, and each took calls of Claude's, all unconfirmed. In the Action API, `write_user` takes the names an answer uses, so the account a write was asked about and who set a block are written by it. `action=block`, `action=unblock`, `action=userrights` and `action=renameuser`, reached by an account's ID where the caller may not see its name, make the write and answer `userhidden` alone, where `block` and `userrights` wrote the row's name and number; reached by a hidden name there is no such account, which `renameuser` now answers too. An answer with no flag for a hidden account (`blockedby`, `list=users`) leaves the account out. The other accounts a row names are actors as well: a feed row's `operator` and `requested_by` and a job's were bare keys, and are `{key, name}` or `null` in the REST API and `operator`, `operatorid` or `operatorhidden` under `rcprop`, `ucprop` and `rvprop=operator`, which gave the key and now give the name, as `usprop=operator` does; a job's parameters are told without those keys. The instance's routes write who filed a tenancy request, made a primary offer, registered a backup key set or filed a credential request as an actor, and a credential request's `facts.holder` is `null` for a holder hidden from the issuer. For those routes the viewer shows an account with no row on the serving tenant or the instance by its key alone, with no name, and as hidden where another tenant of the instance has an `actor` ACL on it whose read restriction is in force, whatever group the reader holds here; the name was not read from the account's own tenant, whose rule for who sees it cannot be asked of a reader with no groups there. A job's row holds a `ShownActor` and whether the job is the reader's own, which the key decides where the row is read; a write reads the key through `queries::jobs::held`. The functions of `queries::actors` a request reaches return keys and no names. Three things were left: a feed row's own `actor` keeps the fuller shape of 16 §3.1, with `{hidden: true}` and an empty object for an erased attestation, so A8's one shape has that exception, written by a second function beside `actor_json`; `meta=userinfo` gives a subsidiary its own operator's key from the session; and a name inside text or a title, the nested `user` of MediaWiki's REST file answer and the `agent` of a notification are written where they are made, from a `ShownActor`. Chapter text: 09 §9.9; 16 §3.1.

### A10. A hidden account's key is in no parameter of an event, and no filter singles it out

- **Date:** 2026-12-24
- **Source:** Direct: Claude, while building 0128 §1, 2026-12-24; confirmed by James, 2026-12-24
- **Change:** extends §1
- **Summary:** Three leaks of a hidden account's key that a code review found in the feed are closed, as A6 decided for the row's own fields. An event's parameters are searched at any depth and a string that is the key of an account hidden from the reader is written as null: a job's operator, the account a nuke was of, and the account a hidden log event was about. A feed that leaves an account's rows out, and one of the events about an account, are asked for by that account as a feed of its rows is, so each answers a reader who may not see the account as one asked for by no account. The feed's own exclusion of the reader's rows, for what is new on a watchlist, is a filter of its own and asks about no account. One call is open: any string in the parameters that equals a hidden account's key is taken out, whatever field holds it, which is broader than the three fields found and cannot miss a fourth. Chapter text: 09 §9.9, §6.3.

Replaced text: 09 §6.3, the paragraph on an event about a hidden account.

### A11. A feed withholds an account another tenant hides, as every other answer does

- **Date:** 2026-12-24
- **Source:** Direct: James, design discussion of 2026-12-24
- **Change:** extends §1
- **Summary:** The activity feed and recent changes show an account with no row on the serving tenant or the instance as A9 has the viewer show it: hidden where another tenant of the instance hides its name. The feed had asked only the serving tenant's ACLs and the instance's, so such an account showed by its key in a row's fields and in an event's parameters, and a feed asked for by it answered; the alternative, hiding per tenant in the feed alone, was not taken, since one account would then be hidden in a record's answer and shown in the feed that lists the record. Chapter text: 09 §9.9.

### A12. A thread's posts write their author and editors from the viewer's actors

- **Date:** 2026-12-25
- **Source:** Direct: Claude, while fixing what a review of the branch found, 2026-12-25; unconfirmed
- **Change:** extends §1
- **Summary:** A thread's answer writes each post's author and editors from the viewer's `ShownActor`s, so a hidden account's key is on none of its posts. The thread's body had written the key each record held in `attributedTo` and `editedBy`, and had asked the viewer only for an imported post's fields: an account hidden after it posted kept its key in every read of the thread, of a revision of it and of the talk page that lists it, while the feed showed the same post as hidden, against A6. Two calls were made with it. A post by a hidden account is written as one whose author a `record` ACL hides, `userhidden` with `attributedTo` null, and a hidden editor is `null` among `editedBy`, so a reader cannot tell which of the two hid it, as a feed's row does not say. And a reader the ACL's group includes is shown the account with no flag, as the Action API shows it. An imported post's fields now follow the actor its post is written with, where they asked `Viewer::hidden_names`. A review of the branch found the gap. Chapter text: 09 §9.9.

Replaced text: 09 §9.9.

### A13. A feed that leaves a hidden account's rows out leaves nothing out

- **Date:** 2026-12-25
- **Source:** Direct: Claude, while fixing what a review of the branch found, 2026-12-25; unconfirmed
- **Change:** amends §1
- **Summary:** A feed whose filter leaves out an account hidden from the reader is run without that filter: it holds the account's rows, by nobody, as the feed with no filter does, and as the same request does for a key that is no account's. A10 had it answer empty with the feeds of the account's rows and of the events about it. For those two an empty answer is what a key that is no account's gets, so it says nothing; for the filter that leaves rows out it is not, since leaving out a key that is no account's returns the whole feed, so the empty answer told a reader who held any key whether it was a hidden account's. "As one asked for by no account" (A10) now holds for each way of asking: a feed of nobody's rows is empty, and a feed that leaves nobody's rows out is whole. The alternative, an empty answer for a key that is no account's too, was not taken: it would change what `rcexcludeuser` and `exclude_actor` answer for a mistyped name, and a reader could still tell a hidden key from one of an account with rows. Which accounts a feed is asked for by, and which of them are hidden, is now settled before the query is built, since the filter is part of the query. Chapter text: 09 §9.9.

Replaced text: 09 §9.9.
