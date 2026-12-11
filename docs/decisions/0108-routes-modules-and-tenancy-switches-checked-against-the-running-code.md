# 0108. Routes, modules and tenancy switches checked against the running code

- **Status:** Accepted
- **Date:** 2026-11-09
- **Updated:** 2026-12-10 (A1)
- **Author:** James Hare / Claude Opus
- **Uses:** [0105](0105-catalogues-checked-against-the-running-code.md)

## Context

[0107](0107-settings-and-log-events-checked-against-the-running-code.md) made one probe for every catalogue the code acts on, covering permissions, settings and log events. Its first run found a tenancy switch, `search.farm_wide`, read as a setting, so that Special:Version always reported it as its default. Its open questions asked whether the probe should also report the tenancy switches a run reads (Q2) and the routes and Action API modules a run serves (Q1). The route and module catalogues already had a *Built* column, derived from the OpenAPI contract and the paraminfo lists, but those say what is declared, not what a test run answered.

The module catalogue listed only the modules Triplespace adds or changes. Five modules the API serves unchanged (`action=help`, `action=query`, `meta=siteinfo`, `meta=tokens`, `meta=wikibase`) had no row, so a strict check of the modules served would have failed on them.

### Direction

James's direction, from the design discussion of 2026-11-09: **yes** to both of 0107's open questions, the routes and modules served (Q1) and the tenancy switches read (Q2).

## Decision

### 1. The routes and modules served are observed (amends 0012 §4; extends 0012 §5)

#### 1.1 Modules

*Current text: [18](../architecture/18-api.md) §2.3.*

#### 1.2 Routes

*Current text: [18](../architecture/18-api.md) §3.2.*

### 2. The tenancy switches read are observed (extends 0028 §1)

*Current text: [08](../architecture/08-tenants-and-instances.md) §5.1.*

### 3. Crates (extends 0005 §2)

*Current text: [22](../architecture/22-crates-and-stack.md) §2.1.*

## Consequences

- **The module catalogue lists every module served**, unchanged ones included, so that a module the API serves without a row fails CI. Five rows were added.
- **"Not observed" for routes and modules means "not exercised by a test run"**, beside the *Built* column's "declared": a route the contract serves that no test calls shows as not observed.
- **A tenancy switch read as a setting, or a misspelt switch, fails CI.** The ceilings of `bound = "ceiling"` settings are tenancy records too, catalogued in `settings.toml`, and count as listed; the `tenancy:locked` list is not a switch and is not reported.
- **The first runs found nothing unlisted** once the report compared route parameters regardless of their names, as the route catalogue's *Built* column does, and counted the ceilings: the eight routes and ten switches it first flagged were the check's mistakes, not the code's.
- ~~**Routes outside `rest.php/triplespace/v0`** (`api.php`, the site, the auth base, `/.well-known`) are not reported: the route catalogue covers only the REST API's.~~ *The route catalogue lists the dump routes and `/.well-known/tlog/`, and the server reports them (A1).*

## Open questions

- **Q1. Routes outside the REST API.** *Settled by James in the design discussion of 2026-11-09: yes. The site's routes, `/.well-known` and the auth base get a catalogue checked against the running code, as the REST routes are (§1.2); its file and columns, and how the server reports those routes to the probe, are left to the change that builds it.*

## Amendment log

### A1. The routes outside `rest.php` that the route catalogue lists are reported

- **Date:** 2026-12-10
- **Source:** Direct: Claude, while reporting the dump and tlog routes to the probe, 2026-12-10; unconfirmed
- **Change:** amends §1.2
- **Summary:** The server reports to the probe the routes it serves outside `rest.php` that `routes.toml` lists, the dump routes and `/.well-known/tlog/`, as `route` lines in that file's spelling, so that the attack battery's reads of them count and CI fails on one the catalogue lacks. Q1 left the catalogue's file and the way the server reports to the change that builds it, and the calls made are these. The file, for these routes, is `routes.toml` and no second one, since it already listed them (18 §3.2). The server serves `/.well-known/tlog/` as one wildcard, so the name reported is the route the path asks for, read as the handler reads it, and a path it serves nothing for is no route; the catalogue lacked four of the five, the checkpoint of one tree size, the segment manifest, the consistency proof and the key chain, which 17 §1.1 lists, and gains a row for them. A process has one observer of routes, held by `triplespace-api-action`, which that crate's routes and the REST crate's both report to; the REST crate's own observer is gone. A `HEAD` request is reported as the `GET` route that answers it, for the REST routes too, where it was reported as `HEAD` and so as a route the catalogue lacks. Still not reported, each waiting on a catalogue entry under Q1: `Special:EntityData`, `/entity/{id}`, `/.well-known/oauth-authorization-server`, the site's routes and the auth base. Chapter text: 18 §3.2; 22 §4.9.

Replaced text: 18 §3.2; 22 §4.9.

## References

- [0107](0107-settings-and-log-events-checked-against-the-running-code.md) Q1, Q2; [0105](0105-catalogues-checked-against-the-running-code.md) §1
