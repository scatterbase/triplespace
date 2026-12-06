# 0115. Publishing the shared crates

- **Status:** Proposed
- **Date:** 2026-11-22
- **Updated:** 2026-12-06 (A9)
- **Author:** James Hare / Claude Opus
- **Uses:** [0042](0042-template-expansion-and-parsoid.md), [0097](0097-versioning-and-skins.md)

## Context

[0005](0005-crate-organization.md) §6 kept every crate in this workspace and planned for Scatterbase to take the `scatter-*` crates as Git dependencies pinned to a commit, the crates moving to a repository of their own when Scatterbase first depended on them. [0097](0097-versioning-and-skins.md) §3 gave each `scatter-*` crate its own version and a public-API contract checked by `cargo-semver-checks` "against its last published version once it has one". By November 2026 no crate had been published, and every one was `publish = false`.

A survey of the 26 `scatter-*` crates that day found that a few were of use beyond Triplespace and Scatterbase, and that four things stood in the way of publishing any of them:

- **The registry files.** Eight crates embed `docs/registry/*.toml` with `include_str!("../../../docs/registry/…")`. `cargo package` packages only what is under a crate's directory, so a published crate would not build.
- **Path dependencies.** Workspace crates name each other by `path` alone, which crates.io refuses; every crate a published crate depends on has to be published too.
- **Triplespace in the public API.** Provider-prefixed IDs (`WDQ42`), tenant-relative IDs (`QQQ5`), keyed types, Triplespace's CSS classes, and public functions that consult a built-in default registry, in crates whose names promise something general.
- **The vendored `parse-wiki-text-2`** in `scatter-wikitext`, a path dependency with Triplespace's patches.

`scatter-wikitext-expand` had none of the last three: its dependencies were `serde` and `toml`, it embedded one registry file, and its public API was MediaWiki's preprocessor with an `ExpandHost` trait. The names it and the other candidates would take were free on crates.io.

### Direction

James's direction, from the design discussion of 2026-11-22:

- **"Let's work on publishing scatter-wikitext-expand and a plan for untangling the rest in your 'strong candidates' table so they can be more publishable."** The candidates were `scatter-wikitext-expand`, the Wikibase model stack (`scatter-providers`, `scatter-normalize`, `scatter-wikibase-model`, `scatter-wikibase-rdf`) and `scatter-wikitext` with `scatter-talk`.
- Asked how a published crate should carry its registry files, he chose **symlinks** into `docs/registry/` over a checked copy or moving the files into the crates.
- Asked what replaces the plan of a separate repository, he chose **publishing to crates.io from this workspace**.
- Asked for the first version, he chose **0.1.0 now**, publishing the slice as it is.
- Asked who publishes, he chose **himself, by hand**, with a workflow on tags left for later.

On Q1, the vendored `parse-wiki-text-2`, later the same day:

- **"I think it would be more straightforward to just fork outright and publish our fork as 0.1.0"**, rather than offering the patches upstream first or asking to co-maintain upstream.
- Asked what becomes of chapter 22's "changes are offered upstream where they are general", he chose **making offering upstream optional**.
- **"I pick the name "scatter-wikitext-parse". Let's keep the crate MIT-0."**

Then, offered the four steps that finish this work (the pull request for the fork, Q10, Q11 and Q2, each as recommended):

- **"Do all four steps to finish the publishing work"**.

Offered the changes proposed for the fork itself (a step budget instead of a timeout, the positions `scatter-wikitext` searched the source for, a fuzz target for the parser alone, and the stale fuzz lock file), confirming 0115 A1 in the same message:

- **"Before merging, I want you to make your additional proposed changes and then include them in the pull request"**.

Offered further work on the parser (a linear rewind, checking that the expander and the parser read calls alike, and moving bold and italic, tag balancing and paragraphs into the parser), confirming 0033 A37 in the same exchange:

- **"Work on 3, 4, 5"**.

After `scatter-wikitext` was published, on Q3:

- **"Let's bump the patch version and work on scatter-talk"**.

After `scatter-talk` was published, offered Q6:

- **"It seems like scatter-normalize should be split into a "core" crate and an "extension" crate. In general, where we have a crate that mixes core Wikibase with Triplespace's extensions to Wikibase, there should be a base crate that does pure Wikibase and then Triplespace's Wikibase extensions."**
- Asked how the extension crates are named, he chose **named by what they hold**, over a `-ext` suffix or the `triplespace-` prefix.
- Asked whether the extension crates are published, he chose **both** the base and the extension.
- Asked what `scatter-normalize`'s base holds, he chose **the general normalizers, value keys and resolvers**.
- Asked whether the principle is a standing rule or settles only Q6 to Q8, he chose **a standing rule**.

After `scatter-normalize` and `scatter-keyed` were published, on Q4:

- **"Keep scatter-vocab as one crate. It's already a combination of many different vocabularies"**.

On Q7, `scatter-wikibase-model`, after its entity IDs were found to be read inside serde's deserialization of Wikibase JSON, where a grammar cannot easily be passed in:

- Asked how the base should handle IDs, he chose **opaque IDs and an extension trait**: the base's `EntityId` keeps Wikibase's own shapes and carries other well-formed IDs as written, and Triplespace's forms move to a trait in an extension crate. Over a grammar passed into parsing, and the model made generic over its ID type.
- Asked how the extension crates are named, he chose **two crates**, `scatter-wikibase-ids` and `scatter-wikibase-fusion`.
- Asked how it is delivered, he chose **in phases**: first the fusion keys, the search document, badges and value IRIs; then the ID forms and keyed data types.

For the second phase, after its reach was measured (about 530 uses in 18 crates):

- Asked where Triplespace's canonicalization of IDs (`wdq42` to `WDQ42`, `QQQ5` to `Q5`) happens once the base stops doing it, he chose **at input boundaries**: wherever Triplespace reads IDs from users, through `scatter-wikibase-ids`, while stored JSON is read by the base as written.
- Asked how the base serializer gets `numeric-id` and the implied entity type for IDs that are not Wikibase's own shape, he chose **an `IdScheme` hook** passed in with the output form, as `ValueIriMap` reaches the hasher.
- Asked how it is delivered, he chose **two parts**: first the extension trait, with dependents moved to it and behaviour unchanged; then the base made pure Wikibase.

After the first part and the first step of the second (the base knowing no registry), told that moving canonicalization out of the ID type would make the crates purer but Triplespace less resilient, and offered to stop there and publish:

- **"This sounds like the best option"**.

On Q5, offered two ways for `scatter-wikibase-ids` and `scatter-wikibase-fusion` to be published although both use `scatter-providers` (publish it too, or have the two crates take provider information through a small trait):

- **"I like the idea of doing both of these: publish scatter-providers as an opinionated crate, and then provide a trait interface for alternatives"**.
- Asked whether anything should move out of `scatter-providers`, and told that only the Wikidata code in `scatter-wikibase-fusion` needed it beyond the trait, he chose to get that code through the trait too, and to leave the rest of `scatter-providers` as it is.
- Asked to confirm that the trait's provider code by slug is `None` unless an implementation gives it, and that the `scatter-providers` implementation sits behind a feature on by default, he confirmed both.

On Q8, told that only `IriScheme` in `scatter-wikibase-rdf` reads the provider and keyed registries, and that the base would take entity IRIs through a trait:

- Asked where Triplespace's implementation of that trait lives, he chose **`scatter-wikibase-ids`, behind an optional `rdf` feature**, over a new extension crate or `triplespace-rdf`, since that crate holds how Triplespace names entities and a concept IRI is a name.
- Asked how mirrored statements named as their upstream names them cross into the base, he chose **the caller resolves first**: the base takes the resolved nodes, and `scatter-wikibase-ids` gives the function that resolves them from the provider registry.

## Decision

### 1. Shared crates are published to crates.io from this workspace (amends 0005 §6)

*Current text: [22](../architecture/22-crates-and-stack.md) §3.4, §3.6.*

### 2. A published crate carries its registry files as symlinks (extends 0033 §12)

*Current text: [22](../architecture/22-crates-and-stack.md) §3.6; [23](../architecture/23-configuration-and-registry.md) §4.1.*

### 3. What a crate needs before its first publication

*Current text: [22](../architecture/22-crates-and-stack.md) §3.6.*

### 4. `scatter-wikitext-expand` is the first, at 0.1.0

*Current text: [22](../architecture/22-crates-and-stack.md) §3.6.*

### 5. `scatter-wikitext-parse`: the parser, forked and published at 0.1.0 (amends [0033](0033-backend-stack.md) §9.1, §16; settles 0033 Q3)

*Current text: [11](../architecture/11-rendering-templates-and-modules.md) §1.2; [22](../architecture/22-crates-and-stack.md) §3.3, §3.4, §3.6, §4.6.*

### 6. A renderer's own classes take a configured prefix

*Current text: [10](../architecture/10-pages-and-content-models.md) §5.2; [11](../architecture/11-rendering-templates-and-modules.md) §1.2.*

### 7. CI checks every publishable crate

*Current text: [22](../architecture/22-crates-and-stack.md) §3.6.*

### 8. `scatter-wikitext-expand` is a wasm crate

*Current text: [22](../architecture/22-crates-and-stack.md) §3.6.*

### 9. `scatter-talk` is published after `scatter-wikitext`

*Current text: [22](../architecture/22-crates-and-stack.md) §3.6.*

### 10. A crate mixing core Wikibase with Triplespace's extensions is a pair (extends [0005](0005-crate-organization.md) §3)

*Current text: [22](../architecture/22-crates-and-stack.md) §1.2.*

### 11. `scatter-normalize` is split, and `scatter-keyed` holds the keyed types

*Current text: [04](../architecture/04-entities-and-identifiers.md) §3.8, §3.10, §3.12; [19](../architecture/19-site-ui.md) §5.4; [22](../architecture/22-crates-and-stack.md) §3.6; [23](../architecture/23-configuration-and-registry.md) §4.1, §4.3.*

### 12. `scatter-vocab` stays one crate

*Current text: [22](../architecture/22-crates-and-stack.md) §3.6.*

### 13. `scatter-wikibase-model` is split into a base, `scatter-wikibase-ids` and `scatter-wikibase-fusion`

*Current text: [03](../architecture/03-storage-caches-and-search.md) §11.3; [06](../architecture/06-statements-and-properties.md) §6.3; [22](../architecture/22-crates-and-stack.md) §3.6.*

### 14. `scatter-providers` is published as Triplespace's provider model, and the extensions take providers through a trait

*Current text: [22](../architecture/22-crates-and-stack.md) §3.6.*

### 15. `scatter-wikibase-rdf` takes entity IRIs through a trait, and Triplespace's are in `scatter-wikibase-ids`

*Current text: [22](../architecture/22-crates-and-stack.md) §3.6.*

## Alternatives considered

- **A checked copy of each registry file inside the crate**, with a checker that fails when it differs from `docs/registry/`. It works on every platform, but it is a second copy to regenerate after every registry edit.
- **Moving the registry of record into the crates**, with `docs/registry/` linking to or generated from them. It would reverse the rule that `docs/registry/` is the source, which the documentation site, the catalogues and independent implementations read.
- **A build script** that copies from `docs/registry/` into `OUT_DIR` when it is there. It still needs a packaged copy for the build from crates.io, so it is the checked copy with more machinery.
- **A repository of their own for the `scatter-*` crates**, as 0005 §6 planned. Publishing does not need it, and it would split every change that crosses the line between the shared crates and the product into two pull requests.
- **Publishing from CI on a tag.** Deferred, not rejected: the first publications are few and James wants to make them himself.

## Consequences

- **A published crate's public API is a contract** under Cargo's SemVer rules (0097 §3), and `cargo-semver-checks` applies to it from its first publication.
- **A registry edit can be a crate release.** A file a published crate embeds is the default it ships; changing it changes what the next version of the crate does, and is versioned with it (22 §3.5).
- **The repository has symlinks**, its first. A checkout on Windows needs `core.symlinks`; without it the crate's test fails rather than the crate building with the wrong text.
- **The rustdoc of a published crate cites ADRs and chapters** that a reader on docs.rs has not seen; the README says where they are published.
- **The untangling of the other candidates is not decided here.** It is the open questions below, each with a recommendation, for James to decide one by one.

## Open questions

The plan for the other strong candidates. Each depends on the questions before it in the order of Q9.

- **Q1. The vendored `parse-wiki-text-2`.** *Settled by §5.*
- **Q2. `scatter-wikitext`'s CSS classes.** *Settled by §6.*
- **Q3. `scatter-talk`.** *Settled by §9.*
- **Q4. `scatter-vocab`.** *Settled by §12.*
- **Q5. `scatter-providers`.** *Settled by §14.*
- **Q6. `scatter-normalize`.** *Settled by §11.*
- **Q7. `scatter-wikibase-model`.** *Settled by §13.*
- **Q8. `scatter-wikibase-rdf`.** *Settled by §15.*
- **Q9. The order.** *Settled by §4, §5, §9, §11 and §12–15: the wikitext line, then `scatter-normalize` with `scatter-keyed`, then the Wikibase model with its extensions and `scatter-providers`, then the RDF base with `scatter-vocab`, as recommended.*
- **Q10. Checks in CI for published crates.** *Settled by §7.*
- **Q11. `scatter-wikitext-expand` on the wasm list.** *Settled by §8.*

## References

- [The Cargo book: `cargo package`](https://doc.rust-lang.org/cargo/commands/cargo-package.html) and [publishing on crates.io](https://doc.rust-lang.org/cargo/reference/publishing.html).
- [`cargo-semver-checks`](https://github.com/obi1kenobi/cargo-semver-checks).

## Amendment log

### A1. The class prefix is `wt-` by default

- **Date:** 2026-11-22
- **Source:** Direct: Claude, while building the class prefix, 2026-11-22; confirmed by James, 2026-11-22
- **Change:** extends §6
- **Summary:** `ConfigSource::default()` gives `class_prefix` the value `wt-`, so a caller outside Triplespace gets `wt-chip` and `wt-repeat`, and Triplespace's configuration sets `ts-`. Q2's recommendation named only Triplespace's prefix. An empty default was not taken because `chip` and `repeat` alone would collide with a host page's own classes, and `ts-` because it names Triplespace in a crate meant to know nothing of it. Chapter text: 11 §1.2.

### A2. Bold and italic move into the parser; tag balancing and paragraphs stay

- **Date:** 2026-11-22
- **Source:** Direct: Claude, while building the parser's structure, 2026-11-22; confirmed by James, 2026-11-22
- **Change:** extends §5
- **Summary:** MediaWiki's rules for bold and italic are in `scatter-wikitext-parse`, as its `quotes` module, and `scatter-wikitext` uses them; balancing HTML tags and making paragraphs stay in `scatter-wikitext`. James asked for all three to move. The apostrophe rules read only the runs of a line and are wikitext's own, of use to any reader of the parser's output. Tag balancing and paragraphs are HTML tree construction (which elements close a paragraph, implied end tags, reopening formatting elements, `tree::Builder`), which a renderer needs and a parser of wikitext does not, so moving them would put an HTML tree builder in the parser. Chapter text: 22 §3.6.

### A3. The base keeps canonicalizing IDs until the write path has one place to do it

- **Date:** 2026-11-23
- **Source:** Direct: Claude, while building 0115 §13's second phase, 2026-11-23; overturned by James, 2026-11-23 (A4)
- **Change:** extends §13
- **Summary:** The second phase's second part is done in two steps. The first is done: provider hashing moved to `scatter-wikibase-ids` (`hasher_for`), and `IdParseError` carries a provider's or keyed-type registry's reason as text, so `scatter-wikibase-model` knows neither registry and depends on neither. The base's `EntityId` still canonicalizes Triplespace's forms (case, the tenant-relative `QQQ5`) and still classifies them for `numeric-id` and the implied entity type, and the keyed data types are still in the model, because client JSON is read into the model by serde in many places across the API and no one place on the write path sees every ID a client writes: `validate_all` is not called outside its crate. Stopping the base's canonicalization before such a place exists would store `wdq42` or `QQQ5` as written, or reject them. The next step is that place, a canonicalizing pass over decoded operations that every write path runs, and then the base change, the `IdScheme` hook and the keyed data types as James chose. Chapter text: 22 §3.6.

### A4. The base keeps its shape rules, and is published

- **Date:** 2026-11-23
- **Source:** Direct: James, design discussion of 2026-11-23
- **Change:** amends §13
- **Summary:** The second phase stops where it is: `scatter-wikibase-model` knows no provider or keyed-type registry, Triplespace's reading of IDs, their validation and provider hashing are in `scatter-wikibase-ids`, and the base keeps its shape rules (case canonicalization, the three-letter and colon ID forms carried as data, the tenant-relative `QQQ5`, the three keyed data types known by name), documented in its README as harmless to anyone else. Canonicalizing in the ID type keeps it on every path that makes an ID, where canonicalizing at each place Triplespace reads input would depend on each such place remembering to, and a missed one would store `wdq42` as written; the crates are purer the other way, but Triplespace is less resilient. It replaces the plan of A3 and of the Direction's answers on canonicalizing at input boundaries and on an `IdScheme` hook. The base is published at 0.1.0. `scatter-wikibase-ids` and `scatter-wikibase-fusion` both depend on `scatter-providers`, which Q5 recommends never publishing, so they wait on Q5. Chapter text: 22 §3.6.

Replaced text: 22 §3.6.

### A5. `Namespaces::with_wiki_path`

- **Date:** 2026-11-23
- **Source:** Direct: Claude, while building the `scatter-wikibase-rdf` split, 2026-11-23; confirmed by James, 2026-11-23
- **Change:** amends §15
- **Summary:** `Namespaces::triplespace` becomes `Namespaces::with_wiki_path` in the base, since the layout it names (articles at `{base}wiki/`) is Wikidata's as well as Triplespace's; the three callers pass the tenant's base as before. Chapter text: 22 §3.6.

Replaced text: none; §15 is new in this change.

### A6. `ProviderModel::upstream_concept`

- **Date:** 2026-11-23
- **Source:** Direct: Claude, while building the `scatter-wikibase-rdf` split, 2026-11-23; confirmed by James, 2026-11-23
- **Change:** amends §15
- **Summary:** `ProviderModel` gains `upstream_concept`, a foreign ID's concept base and upstream ID, `None` by default, which `TriplespaceIris` names foreign IDs and their properties' predicates from. A provider type whose IRI template puts anything after the upstream ID, which no registered provider has, is then named under the instance's base, where before only its predicates were. Chapter text: 22 §3.6.

Replaced text: none; §15 is new in this change.

### A7. Requirements on published crates name published versions

- **Date:** 2026-11-23
- **Source:** Direct: Claude, while preparing the publication of `scatter-wikibase-rdf`, 2026-11-23; confirmed by James, 2026-11-23
- **Change:** extends §7
- **Summary:** The bump after the publication of `scatter-providers`, `scatter-wikibase-model`, `scatter-wikibase-ids` and `scatter-wikibase-fusion` raised their requirements in `[workspace.dependencies]` to 0.1.1 along with their versions. `cargo publish --workspace --dry-run` passed, since it lets workspace crates satisfy each other from their paths, and the publication of `scatter-wikibase-rdf` failed on `scatter-wikibase-model = "^0.1.1"`. The requirements go back to 0.1.0, and the *Publishable crates* job first checks that every requirement a publishable crate has on another that crates.io already has is met by a published version. A bump raises a crate's own `version`, never its requirement. Chapter text: 22 §3.6.

Replaced text: in 22 §3.6, "**CI checks every publishable crate on every pull request**, in the *Publishable crates* job (`tools/publish_check.py`): `cargo publish --workspace --dry-run` packages each crate".

### A8. The first breaking release: `scatter-providers` 0.2.0

- **Date:** 2026-11-23
- **Source:** Direct: James, 2026-11-23, choosing to release `scatter-providers` 0.2.0 when the entity source's namespace (SCA-460) added a public field to `EntitySource`, with `EntitySource` made `#[non_exhaustive]` so later fields do not break it again. The constructors `EntitySource::new` and `SourceNamespace::new`, and the wording of the exception, Claude, while building it, 2026-11-23; unconfirmed
- **Change:** extends §7
- **Summary:** A breaking change to a published crate raises its minor under 0.x, and its requirement in `[workspace.dependencies]` with it, since Cargo's path dependency must meet the requirement; this is the one exception to A7. The *Publishable crates* job's requirement check then fails until James publishes the new version, and the published crates that require the old one (`scatter-wikibase-ids`, `scatter-wikibase-fusion`) take the new one at their next release. `EntitySource` and `SourceNamespace` are `#[non_exhaustive]` and are built outside the crate with `new` and their public fields. Chapter text: 22 §3.6.

Replaced text: in 22 §3.6, "which names the oldest published version that works)".

### A9. A requirement is checked against the oldest version it allows

- **Date:** 2026-12-06
- **Source:** Direct: James, 2026-12-06, asking for the publish check to catch a lower bound that is too low. Building the package against the oldest allowed versions, and raising the requirement on `scatter-wikibase-model` to 0.1.1, Claude, while building it, 2026-12-06; confirmed by James, 2026-12-06
- **Change:** extends §7
- **Summary:** `scatter-wikibase-fusion` 0.2.1 calls `StatementId::name_based`, which `scatter-wikibase-model` 0.1.1 adds, while the workspace required `scatter-wikibase-model` 0.1.0: the dry run passed, since it builds against the sibling's path. The *Publishable crates* job now packages each crate that requires another publishable crate and checks it, with every feature on, against the oldest published version each requirement allows. A requirement in `[workspace.dependencies]` is raised for a version that adds what a dependent uses, as for a breaking one (A8), and the requirement check fails until James publishes that version: the requirement on `scatter-wikibase-model` is 0.1.1, which waits on its publication. The check also stops reading an HTTP 403 from the index as "not published". Chapter text: 22 §3.6.

Replaced text: in 22 §3.6, "builds it from its package, so a path-only dependency, a file outside the crate's directory or a package that does not build fails the pull request rather than James's publication; then `cargo semver-checks`".
