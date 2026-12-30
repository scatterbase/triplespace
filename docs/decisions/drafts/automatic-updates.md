# Draft: Automatic updates

- **Status:** Draft
- **Date:** 2026-12-30
- **Author:** James Hare / Claude Opus
- **Uses:** [0013](../0013-postgres-storage.md), [0018](../0018-tenants.md), [0033](../0033-backend-stack.md), [0057](../0057-web-tier.md), [0077](../0077-special-version.md), [0097](../0097-versioning-and-skins.md), [0125](../0125-hybrid-signatures.md)

This draft has no number and decides nothing. It describes the choices for building automatic
updates into Triplespace and what each costs. James's stated direction is marked where an
option matches it, but the draft does not settle any choice. Once the choices are made, it
takes the next free number, the chosen text goes into the chapters (22 §3.5 and 23 §3.6 at
least), and the options not chosen move to *Alternatives considered*.

## Context

**An instance's exposure grows with its supply chain.** Triplespace ships three binaries and an
OCI image ([22](../../architecture/22-crates-and-stack.md) §4.10). Each links a large tree of
Rust crates, and the site carries npm packages to the browser. The repository's own side is
kept current: Dependabot proposes dependency updates weekly, and `advisories.yml` proposes
fixes for Rust advisories daily (22 §3.4). Nothing carries those fixes from a release to the
instances running it. Today an instance updates only when its operator acts.

**The version already says what an update costs the operator** (22 §3.5;
[0097](../0097-versioning-and-skins.md) §7):

- A **patch** is a drop-in replacement that can be rolled back.
- A **minor** needs only a restart, keeps existing configuration and installed skins working,
  and can be rolled back to the minor before it.
- A **major** needs the operator to act, or takes away something they relied on: a setting
  removed or renamed, a record major written by default, a REST, template-contract or token
  major, a dropped implemented contract, or a new required service.
- Under 1.0 the leftmost non-zero number is the compatibility boundary, so `0.Y` behaves as a
  major and `0.Y.Z` as a minor or patch.

The product starts at `0.1.0`, carried by its first publication.

**Some facts bound what an update can safely do:**

- **Migrations only go forward.** Each crate embeds its SQL, a runner applies it in build
  order, and an edited migration is refused
  ([03](../../architecture/03-storage-caches-and-search.md) §1.4). Undoing a schema change
  means restoring the database.
- **The log is append-only, and a reader refuses a record at a payload major it does not
  read** ([0097](../0097-versioning-and-skins.md) A19). After a release writes records in a
  new record major, the previous binary can no longer serve the log. A database restore can
  roll that back; a binary rollback cannot.
- **The server and the web tier are deployed separately**, and each tolerates the other's
  version ([20](../../architecture/20-web-tier.md) §4).
- **Installed skins declare what they need.** A skin's `skin.toml` names the template-contract
  and token majors, or the Plain version, it was written for. The binary refuses to load a
  skin whose requirements it does not meet ([19](../../architecture/19-site-ui.md) §5.10).
- **A build knows whether its tree was modified.** The component manifest carries a
  `modified` flag, which `Special:Version` shows
  ([21](../../architecture/21-special-pages.md) §5.3, §5.4; 22 §7.1).
- **Triplespace already signs and witnesses logs**: checkpoints, keys and witnesses
  ([01](../../architecture/01-log-and-records.md) §4.2–§4.3), and hybrid signatures
  ([0125](../0125-hybrid-signatures.md)).

### Direction

James's direction, from the design discussions of 2026-11-30 and 2026-12-30:

- **"I think automatic software updates should be a built in Triplespace feature. Many modern
  web applications implement this, and given how extensive Triplespace's supply chain already
  is, it seems like a necessary security feature."** (2026-11-30)
- **"Auto-update is an opt-out feature—you can opt out at the point of creation, and you may
  opt in later if you want. But it is turned on by default."** (2026-11-30)
- **"Naturally they would be head (for beta testing), patch, minor, major. Given that we are
  still in major version 0, I feel like head would be the only one actually implemented at
  this point."** (2026-11-30)
- **"The 'safe' option is opt-out auto-update for minor versions. However, I feel this
  ultimately just delays the update problem. At some point a new major will release, and the
  old major will stop getting security patches, and then we have a whole bunch of sitting
  ducks. My thinking is that auto-updating on major versions should be safe so long as the
  instance is using Triplespace without third-party modifications, because in that case we can
  ensure a migration path. Any instance with third-party mods would still have the option for
  minor/patch auto-updates."** (2026-11-30)
- **"Write a draft ADR describing the different options"** (2026-12-30)

## The choices

Each choice is lettered, and its options are numbered. The direction names four modes (head,
patch, minor, major). This draft splits them into two settings: **B**, which builds an instance
follows, and **C**, how far it moves on its own. `head` picks a source of builds, while
patch, minor and major set a limit, so one setting cannot express "beta builds, but nothing
breaking." Options are not exclusive unless a choice says so; G and H in particular list
safeguards that combine.

### A. The default, and who changes it

- **A1. On by default; opted out at creation, changeable both ways later.** (The direction.)
  `instance create` takes a flag that turns it off. The setting is deployment configuration,
  read by `figment` as `server.*` is (23 §3.6), because it changes the binary and not a
  tenant's content. Every new instance that keeps the default gets fixes without anyone
  acting.
- **A2. Off by default; offered at creation.** Behaves the way an operator expects of server
  software. Most instances never turn it on, which leaves the exposure this feature is for.
- **A3. Notify by default; applying is opt-in.** The instance checks for releases and says so
  on `Special:Version`, in `triplespace status` and `instance check`, and to the instance's
  administrators. This costs little, but the instance stays as exposed as its operator is
  inattentive.

On a farm, all three are instance settings: one binary serves every tenant
([08](../../architecture/08-tenants-and-instances.md) §1.1), so a tenant cannot opt out alone.
Whether tenant administrators are told of an upcoming update is part of G3.

### B. Which builds an instance follows (the channel)

- **B1. `head`: every commit on `main` that passes CI.** (The direction, for now.) Main is
  kept fit to publish (22 §3.5), but a head build is unpublished: the instance reports a
  version a patch above the last release, and the commit on `Special:Version` identifies it.
  This is the only option that works before the first publication. As a default for
  production instances it makes every new instance a beta tester. Builds must be produced and
  signed for every commit, not only at release.
- **B2. `stable`: published releases only**, the `vX.Y.Z` tags of 22 §3.5. This is the usual
  default. It needs a release pipeline that publishes binaries and images regularly, and
  before 0.1.0 there is nothing to follow.
- **B3. B2, plus a `next` channel of release candidates.** This is a middle tier between
  head and stable for operators willing to test a release before it is general. It adds a
  prerelease form to the versioning rules, which 22 §3.5 does not have today.

A possible sequence is B1 now as an explicit opt-in, with the default switching to B2 at the
first publication. Because that switch changes what existing instances follow, it is a
decision in its own right (Q1).

### C. How far an instance moves on its own (the ceiling)

The ceiling is read against the compatibility boundary of 22 §3.5. Under 1.0, `minor` means
`0.Y.Z → 0.Y.Z'` and `major` means `0.Y → 0.Y'`. **Before 1.0 every breaking release is a
major for this purpose**, so whichever option is chosen for majors governs updates now, not
only after 1.0.

- **C1. `minor` for everyone.** No update crosses a breaking boundary unattended, and rollback
  always works (22 §3.5). This is the "safe" option, and as the direction says it only delays
  the problem: once a line stops getting fixes, every instance left on it is exposed (I).
- **C2. `major` for an unmodified instance, `minor` for a modified one.** (The direction.) It
  rests on Triplespace being able to guarantee a migration path for what it ships, and on D
  defining "unmodified" mechanically. It changes what a major is: 0097 §7 defines a major as
  something that needs the operator to act. For an unattended major to work, each major
  release must also carry the operator's action: rename settings in configuration, migrate,
  and refuse to update when it needs something it cannot provide itself, such as a new
  required service. That amends or extends 0097 §7, and makes "can be applied unattended" a
  release requirement checked in CI.
- **C3. `major` for every instance that passes a preflight.** As C2, but a modified instance
  is not excluded outright. It is checked against the target release instead (D3), and held
  back only where something fails.
- **C4. `patch` only.** The narrowest option. Under 1.0, features and breaking changes both
  raise the minor (22 §3.5), so patches are rare and this setting moves almost nothing.

Whichever is chosen, every lower ceiling stays available, and `off` turns updating off
without turning off the notices of A3.

### D. What counts as "modified"

C2 needs a definition the binary can evaluate. Triplespace can be changed in two different
ways, and they behave differently under an update.

**A modified source tree cannot be updated by replacing the binary.** An operator who patched
the code built their own binary, so a release binary does not contain their changes. For such
an instance, neither a patch nor a major can be applied automatically. The update can only be
announced (A3), or handed to a build the operator runs (E4). The direction's "minor/patch
auto-updates" for modified instances therefore holds for **add-on** modifications, not for
**source** modifications.

- **D1. A build is unmodified when it is a published release**: its manifest's `modified`
  flag is clear, and its commit matches a signed release (or a signed head build under B1).
  This is cheap and exact, and catches source modifications only.
- **D2. D1, and no installed skin that stands alone.** A skin that extends Plain carries only
  stylesheets, and its declared Plain version says whether it survives an update. A skin that
  stands alone implements the template contract with its own templates
  ([19](../../architecture/19-site-ui.md) §5.10), and a template-contract major breaks it. D2
  treats such a skin as a third-party modification.
- **D3. A preflight against the target release**, rather than a property of the instance.
  Before updating, the updater asks whether the target release:
  - meets every installed skin's and message bundle's declared requirements,
  - accepts the instance's configuration, with renamed keys mapped and none removed that
    are set,
  - needs a service the deployment lacks.

  An instance that passes is updated whatever it has installed. One that fails is held at
  its ceiling and told why. This is closer to how the binary already treats skins, and extends
  naturally to other add-ons. It depends on every add-on declaring its requirements, which
  skins do today.

**What no definition can see:** clients of the instance's REST and Action APIs, bots and
scripts, and readers used to the interface. A major can break those on an instance that is
unmodified by any definition. The REST API's major is visible in `api_version`
(20 §4), but its clients are not. This argues for G3's notice period whichever of D is chosen.

### E. Who applies the update

How an update is applied depends on how the instance is deployed, and Triplespace has two
packagings (22 §4.10).

- **E1. The server replaces itself.** It downloads the release, verifies it, stages it
  beside the running binary, runs migrations and restarts. This suits a binary under systemd.
  It does not work in a container, where the image, not the process, is the unit that
  changes.
- **E2. A `triplespace update` command run on a timer.** The command line does the work of
  E1, outside the server process; a systemd timer or cron runs it, and the installer sets the
  timer up when the setting is on. The server process never writes its own binary.
- **E3. An update feed that deployment tools consume.** For the OCI image, Triplespace
  publishes signed tags, `stable`, `0.Y` and `X` (a moving tag per ceiling), and documents
  how Compose, Kubernetes or an image watcher follows them. The instance itself only notifies
  (A3) and runs migrations when the new image starts (`triplespace migrate`, 03 §1.4).
  Triplespace does not control when the update lands.
- **E4. A hook for operators who build from source.** The updater runs an operator-named
  command (rebase, build, test) instead of downloading a binary. This is the only automation
  available to a source-modified instance.

These are not exclusive: E2 and E3 together cover both packagings. With the server and the
web tier deployed apart (20 §4), the server should be updated first, because the web tier
already hides what the API lacks.

### F. When an update runs

- **F1. As soon as it is seen.** This is fastest for a security fix. A bad release reaches
  every instance at once.
- **F2. A staged rollout, decided by the instance.** Each instance computes its delay from a
  hash of its instance key and the release, spreading updates over hours for a patch and days
  for a major, with no server needing to track instances. A release flagged as a security fix
  can shorten the spread.
- **F3. A soak period for majors.** No instance takes `X.0.0` automatically. Automatic
  majors start at a later patch (`X.0.2`, say) or after a fixed number of days, so operators
  who update by hand and head testers find the problems first.
- **F4. A maintenance window** the operator sets, defaulting to the instance's quiet hours.

### G. Making an unattended major recoverable

A failed major is the dangerous case: its migrations cannot be undone, and after a
record-format major the old binary cannot read the log (Context).

- **G1. A database snapshot before every migrating update**, and an automatic restore when
  the post-update health check fails. On a small instance, `pg_dump` or a filesystem snapshot
  is cheap. At Wikidata scale (22 §6) it is not: the snapshot becomes an operator-provided
  hook (a storage snapshot, a replica promoted), and with no hook configured, majors are not
  applied automatically.
- **G2. Health check and binary rollback for updates that do not migrate**, which covers
  patches and minors without a snapshot.
- **G3. A notice period for majors.** The instance announces the major on `Special:Version`,
  to administrators and to tenant administrators, with a date. The operator can defer it once,
  for a bounded time. This is also the only protection for the external clients D cannot see.
- **G4. A deferral of the record-format switch.** A release that introduces a record major
  keeps writing the old one until the update is confirmed healthy and the snapshot window
  passes. Until then, the previous binary can still serve the log. This changes when a new
  release starts writing a new record major ([0097](../0097-versioning-and-skins.md) §4) and
  would be logged against it.

### H. Trusting the update channel

An updater that every instance obeys is itself part of the supply chain: a compromised
release, signing key or download host reaches every instance that has updates on.

- **H1. Signed releases, verified against keys pinned in the binary**, with hybrid signatures
  as the log uses ([0125](../0125-hybrid-signatures.md)). The signing key is kept off the
  build infrastructure, so compromising CI alone does not produce an accepted release.
  Pinned keys rotate only through a release signed by the old key.
- **H2. H1, and a release log.** Every release is appended to a public append-only log with
  witnessed checkpoints, using Triplespace's own log machinery (01 §4.2–§4.3). An instance
  accepts a release only once it appears in a checkpoint it can verify. A release made
  secretly for a few instances becomes visible to everyone.
- **H3. H1, and reproducible builds verified by a second builder.** Builds are already meant
  to be reproducible ([21](../../architecture/21-special-pages.md) §5.4 records the commit date
  rather than the build time). This makes a builder's signature mean that someone else got
  the same bytes.
- **H4. A kill switch.** The release feed can withdraw a release, and instances that have not
  yet applied it skip it. With F2 this limits a bad release to the instances whose delay had
  already run out.

**Checking for releases discloses something.** Polling a feed tells its host an instance's
address, and its version if the request includes it. A static feed with no instance
identifier keeps disclosure to what any HTTP request reveals, and a configurable feed URL lets
an operator mirror it. Triplespace has no telemetry today, and the updater should not
introduce it.

### I. How long a line is supported

The direction's "sitting ducks" are instances left on a line that no longer gets fixes, either
because they opted out or because D held them back.

- **I1. Only the latest line is supported.** This is natural before 1.0. It makes C1 and
  held-back instances fall out of support at every breaking release.
- **I2. The previous major gets security fixes for a fixed period** after the next major,
  made on `release/X.Y` branches (22 §3.5). This gives held-back and opted-out instances a
  bounded time to move. It costs a second line of backports.
- **I3. Escalating warnings either way.** As the end of support approaches, the instance says
  so on `Special:Version`, in `instance check`, and to administrators. After the end,
  `instance check` fails in `server.mode = production`, though the server still starts.

## Consequences

- **Updates become a release requirement, not just a feature.** Under C2 or C3, every
  breaking release must ship an unattended migration path, and CI must test the update from
  the previous line against a populated instance, not only a fresh install.
- **0097 §7 changes under C2 or C3.** A major would no longer mean "needs the operator to
  act" for an unmodified instance. The record-format rule (0097 §4) changes under G4.
- **New deployment settings** in 23 §3.6 (the channel, the ceiling, the window, the snapshot
  hook, the feed URL), and an `instance create` flag.
- **Releases must exist before stable updates do.** B2 needs a publishing pipeline producing
  signed binaries and images. B1 needs one producing signed builds for every commit.
- **New status in three places.** `Special:Version`, `triplespace status` and
  `instance check` report the update state: current, held back and why, deferred until when,
  out of support.

## Open questions

- **Q1. What happens at the first publication.** Whether instances that followed `head` by
  default are moved to `stable` by a release, or stay on `head` until their operator changes
  it.
- **Q2. What a third-party modification is.** Patched source only (D1), standalone skins too
  (D2), or whatever fails a preflight (D3). Whether there will be add-ons other than skins and
  message bundles (an extension mechanism) that would need to declare requirements too.
- **Q3. Where releases are published and signed.** The feed host, the release-signing key's
  custody, and whether the release log of H2 is run by Scatter or by the witnesses that
  already serve instance checkpoints.
- **Q4. Wikidata-scale majors.** Whether a large instance can ever take a major unattended,
  or whether G1's snapshot hook is required there and majors otherwise stop at notice.
- **Q5. How long the previous major is supported** under I2, once there is a 1.0.

## References

- [0097](../0097-versioning-and-skins.md) §4, §7, §8, §18, A19; chapter 22 §3.4, §3.5, §4.10,
  §6
- [0013](../0013-postgres-storage.md) and chapter 03 §1.4: migrations
- [0057](../0057-web-tier.md) and chapter 20 §4: independent deployment
- [0077](../0077-special-version.md) and chapter 21 §5.3–§5.4: the build row and the `modified` flag
- Chapter 19 §5.10: skin manifests and requirements
- [0125](../0125-hybrid-signatures.md) and chapter 01 §4: signatures, checkpoints and witnesses
- The update frameworks this draft borrows from: The Update Framework (TUF) for signed,
  rotatable release metadata; Sigstore and Go's checksum database for a transparency log of
  releases; Chrome's and Firefox's staged rollouts; unattended-upgrades on Debian for timers
  and origin pinning
