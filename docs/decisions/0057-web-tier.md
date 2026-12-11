# 0057. The web tier

- **Status:** Proposed
- **Date:** 2026-10-03
- **Updated:** 2026-12-10 (A25)
- **Author:** James Hare / Claude Opus
- **Uses:** [0003](0003-statement-ui.md), [0039](0039-files-and-media.md), [0045](0045-table-content-model.md), [0047](0047-special-pages.md), [0053](0053-mirrored-pages.md), [MediaWiki API contract](../api/mediawiki-compat.md)

## Context

[0034](0034-frontend-stack.md) renders every page on the server, in `triplespace-ui`, and embeds the frontend's assets in the one binary. Its §1.5 has the renderer call "the API crates' handler layer in-process", so rendering lives inside `triplespace-server` and scales with it. [0033](0033-backend-stack.md) §1 makes one binary and Postgres the whole of a small instance.

An instance that serves readers at volume, or that must stay up while one machine fails, wants page rendering on machines of its own: rendering is CPU-bound and stateless in principle, while the API holds database pools, the write path and the evaluator of [0056](0056-security-model.md). Rendering in-process ties the two together.

Four facts constrain how they come apart:

1. **Sessions are per tenant host** (0056 §1): `HttpOnly`, `SameSite=Lax` cookies and a CSRF token on every write. A UI on another origin would need credentialed CORS and cookies scoped across hosts, which 0056 does not allow.
2. **Every response is redacted for its viewer** ([0012](0012-api-requirements.md) §1.5), and 0012 §1.4 already requires that the UI use only the public API.
3. **0034 §5's fragment routes** sit under `rest.php/triplespace/v0`, though the web tier would own their renderers, and `GET /page/{id}/render` there collides with the render manifest of [0042](0042-template-expansion-and-parsoid.md) §12.
4. **The server's proxy trust** (0056 §10 line 5) names trusted proxies, but the first server does not yet check the peer address against them, and does not read `X-Forwarded-For`. A web tier in front of the server is such a proxy, and in a shared Kubernetes cluster its addresses are the whole pod range.

The implementation plan is the project document `web-frontend-plan.md` of 2026-10-03, whose decisions this ADR records.

### Direction

James's direction, from the design discussion of 2026-10-03:

- **"I want a stateless web frontend that I can deploy separately from the Triplespace server (e.g. in a high availability setup). The frontend interacts with the API."**
- **"Yes, same host for UI and server. The in-process option for triplespace-server is good. Web servers can cache public API responses in memory or on a specified Valkey server."**
- **"Let's do option D."** Asked where fragments are served from: a prefix of the web tier's own, under `rest.php/triplespace/v0` with a proxy rule, by the API server, or as MediaWiki's `action=render` on the page's own URL with a region parameter (D).
- **"Your recommendation for Q2 and Q4 are good. For Q3, it should be TLS unless it's an address on a private network or something like "api.svc" where it's an internal address."** Q2 was the OAuth consent page (§13); Q4 the stability of region names (§8).
- **"Your recommended solution for Q1 is good, including for 0042. I like the resolved address rule for Q3."** Q1 was how the response cache meets `action=purge` and erasure (§5, §14).
- **"I think address trust by default with keys as an option is good."** Asked how the API should decide whose `X-Forwarded-For` to believe (§10).

## Decision

### 1. Principles (amends 0034 §1)

*Current text: [20](../architecture/20-web-tier.md) §1.1.*

### 2. Two ways to run the site (amends 0033 §1, §17; extends 0033 §12; amends 0034 §2, §8)

*Current text: [20](../architecture/20-web-tier.md) §1.2.*

### 3. The routing table

*Current text: [20](../architecture/20-web-tier.md) §2.1.*

### 4. Talking to the API

*Current text: [20](../architecture/20-web-tier.md) §2.2.*

### 5. The response cache (extends 0014 §2)

*Current text: [03](../architecture/03-storage-caches-and-search.md) §10.2.*

### 6. A page's own cacheability (extends 0014 §6)

*Current text: [03](../architecture/03-storage-caches-and-search.md) §10.3, §12.4.*

### 7. Forms without JavaScript (extends 0012 §4)

*Current text: [20](../architecture/20-web-tier.md) §3.1.*

### 8. Fragments: `action=render` on the page's own URL (amends 0034 §5, §11; extends 0010 §12, §13)

*Current text: [20](../architecture/20-web-tier.md) §3.2.*

### 9. Independent deployment (extends 0012 §4)

*Current text: [20](../architecture/20-web-tier.md) §4.*

### 10. Proxy trust and the deployment boundary (amends 0056 §10; extends 0056 §15; extends 0015 §3)

*Current text: [20](../architecture/20-web-tier.md) §5.1, §5.2, §5.5.*

### 11. Health and observability (uses 0033 §13)

*Current text: [22](../architecture/22-crates-and-stack.md) §4.7.*

### 12. Crates (amends 0005 §2, Consequences; extends 0005 §3, §7)

*Current text: [22](../architecture/22-crates-and-stack.md) §1.2, §2.1, §3.1.*

### 13. The OAuth pages (amends 0025 §1, §3, §5, §8, §9)

*Current text: [07](../architecture/07-actors-and-accounts.md) §2.4, §7.2, §7.4.*

### 14. Purging (amends 0042 §10, §14)

*Current text: [11](../architecture/11-rendering-templates-and-modules.md) §4.6.*

## Alternatives considered

- **A separate UI origin** (`ui.example.org`). Clean to deploy, but it needs credentialed CORS and session cookies across hosts, which 0056 §1 rules out, and it doubles every tenant's hostnames.
- **The web tier only, with no embedded site.** Every instance would then need two processes and a proxy that splits paths, against 0033 §1's small instance.
- **The web tier reading Postgres replicas directly.** Fast, but it puts the web tier inside the boundary of 0056 §10 with the whole of `view` readable, and it would duplicate the evaluator and redaction that the API applies.
- **Fragments under a prefix of the web tier's own** (`/ui/fragment/…`). Workable, but it invents a URL scheme where MediaWiki already has one.
- **Fragments under `rest.php/triplespace/v0`, with a proxy rule sending them to the web tier.** One namespace served by two tiers, with a regular expression in every proxy's configuration, and an OpenAPI contract describing routes the API does not serve.
- **Fragments rendered by the API server.** During a rolling deploy a fragment and the page it lands in come from different releases, and the API binary takes on the templates and the Codex builder.
- **A response cache that honours `s-maxage`, like a proxy.** Cheaper per request, but beneath a CDN that is purged by tag it undoes the purge: the CDN's next miss is answered from the stale copy and cached again.
- **Pushing purges to every web replica.** Saves the revalidation round trip, but couples the web tier to the instance's Valkey and its purge path, and a replica that misses a message while reconnecting serves stale pages. Kept as Q5.
- **Forwarder keys as the only proxy trust.** Robust on shared networks, but unfamiliar to operators who expect a trusted-proxy list, and unnecessary where only the instance's services share the network.

## Consequences

- **Page rendering scales on its own.** Web replicas are added or removed without touching the API, the database or the sessions.
- **A small instance is unchanged:** one binary, Postgres, and the site served by the server.
- **Redaction cannot diverge between the site and the API,** because the site is an API client with the viewer's credentials; a third-party client can show everything the site shows (0012 §1.4).
- **Each page costs several internal round trips** that the in-process design of 0034 avoided, and the response cache saves work rather than round trips. Parallel calls, batched `action=query` and HTTP/2 keep-alive are the mitigations.
- **No cache beneath the CDN can undo a purge or an erasure,** because the web tier revalidates everything a purge can change.
- **The web tier's statelessness is checked, not promised:** by the dependency rule of §12 and by running the end-to-end suite across two replicas with no affinity.
- **Fragments keep MediaWiki's address.** A MediaWiki tool calling `action=render` on a document page gets what it expects, and REST v0 loses its three `…/render` routes.
- **Proxy trust by address must be fixed in the first server** before any proxy, web tier or not, is put in front of it.
- **OAuth flows survive an API pool,** because their pending state is no longer held in one process.

## Open questions

- **Q1. Purging the response cache by tag.** *Settled by §5 and §14.*
- **Q2. The OAuth consent page.** *Settled by §13.*
- **Q3. Transport security between the tiers.** *Settled by §4.*
- **Q4. `action=render` regions as a contract.** *Settled by §8.*
- **Q5. Pushing purges to the web tier.** If revalidation round trips show up in measurements, the API could publish purged tags on a Valkey channel that every web replica follows; whether that is worth the coupling and the risk of a missed message.
- **Q6. Trusting proxies by certificate.** Where a service mesh gives each workload a certificate (Envoy's `x-forwarded-client-cert`), the API could trust a hop by its certificate identity, as a third option beside addresses and forwarder keys.
- **Q7. A stable response across a restriction.** `meta=siteinfo` and `meta=allmessages` asked for alone are kept by the web tier for up to a minute without asking (A16), as what no purge changes. Two things a `read` ACL does change them. A public tenant made private: a reader without credentials is refused its content at once, and for up to a minute the frame of the page that says so is drawn from the public answer, with the wiki's namespaces and interface overrides. An `Interface` page restricted, or its namespace: its override leaves the API's answers at once and the web tier's frame up to a minute later, which A16 accepted for an override edited or deleted and did not weigh for one made confidential. A25 closed the opposite case, a private tenant made public. Should these answers carry `max-age` at all, at the cost of one more request to the API on every page the web tier builds for a reader without credentials; or should the web tier drop them when it reads a purge of the tenant's tag (Q5)?

## References

- [Manual:Parameters to index.php](https://www.mediawiki.org/wiki/Manual:Parameters_to_index.php), for `action=render` and `action=purge`
- [Manual:$wgCdnServers](https://www.mediawiki.org/wiki/Manual:$wgCdnServers), MediaWiki's list of trusted proxies, which the right-to-left rule of §10 follows
- [Caddy: `trusted_proxies`](https://caddyserver.com/docs/caddyfile/options#trusted-proxies) and [`reverse_proxy` headers](https://caddyserver.com/docs/caddyfile/directives/reverse_proxy#headers)
- [RFC 7239](https://www.rfc-editor.org/rfc/rfc7239), the `Forwarded` header, which has the same trust question
- Project document `web-frontend-plan.md` (2026-10-03), the implementation plan

## Amendment log

### A1. Right-to-left reading is defence in depth

- **Date:** 2026-10-09
- **Source:** Direct: James, design discussion of 2026-10-09
- **Change:** extends §10
- **Summary:** The right-to-left reading of forwarded headers is the API's defence when 0056 §10 line 6 does not hold, that is, when the edge has not stripped the client's inbound `X-Forwarded-*` before appending its own. A conforming edge produces `X-Forwarded-For: C, E`; the example in §10, with the forged `F` surviving, shows defence in depth, not the expected input. (PENDING F18)

### A2. The web tier may hold its cache's Valkey password

- **Date:** 2026-10-09
- **Source:** Direct: James, design discussion of 2026-10-09
- **Change:** amends §10
- **Summary:** This ADR (the newer) stands over 0056 §10 line 12 (0056 A11): the web tier may hold, beyond the forwarder key, the password of the Valkey its response cache uses (§5), which may be the instance's L1 Valkey; "no credential of the instance's beyond an optional forwarder key" is qualified by that one, and 0056 §10 line 12 is qualified the same way. (PENDING F19)

Replaced text: §10 of this ADR.

### A3. Current text relocated to the architecture chapters

- **Date:** 2026-10-09
- **Source:** 0050 §14
- **Change:** relocates §1–§14

### A4. The page budget: the in-process transport and exact `Cache-Tag`s

- **Date:** 2026-10-09
- **Source:** Direct: James, design review of 2026-10-09
- **Change:** amends §1, §6; extends §4, §8
- **Summary:** A page has a budget of four API calls to first byte, met by a bulk-labels route and a `GET /entity/{id}/page` bundle (0012, 0010) and, in the embedded server, by the in-process transport: with `server.ui = embedded` a page's sub-requests enter the API router as `tower` calls, the session is resolved once when the page request arrives and the principal is handed to every sub-request, and the sub-requests are exempt from the `read` rate counter, which counts the page itself, so a page of four calls costs one count; visibility, ACLs and redaction run on every sub-request as over HTTP, and `triplespace-web` has no such exemption. A composed page's `Cache-Tag`s are exact and bounded: a tag for each of its subjects and for every page in its render manifest, and nothing else; label dependencies are not tagged, since a large item draws labels from thousands of entities and a tag per label source would exceed every proxy's header limit and let a mirror sync purge the whole site, so label staleness is bounded by `s-maxage`. The About panel of an entity page has a response of its own with its own short `max-age`, since its counters change without the entity's version changing. The ledger names §2; the sections that carry the text are §1, §4, §6 and §8. (REVIEW G41)

Replaced text: 20 §1.1; 03 §10.3, §12.4.

### A5. The response cache keys by the negotiated language

- **Date:** 2026-10-17
- **Source:** 0085 §2.2
- **Change:** extends §6
- **Summary:** With the interface language negotiated from `Accept-Language`, the web tier's public cache keys a composed page by the negotiated interface language, not by the raw header, so negotiation does not split the cache by every browser's header; `Vary: Accept-Language` stays for downstream proxies. The chapter text is 03 §10.3.

### A6. An act a challenge guards needs JavaScript

- **Date:** 2026-10-17
- **Source:** 0087 §5
- **Change:** amends §7
- **Summary:** Creating an account, filing an account request, an anonymous save that would create a temporary account, and a login after repeated failures work without JavaScript only where no challenge applies. Where one does, the act is refused with an explanation, never queued, as James directed: the page says what the wiki asks of the browser and why, and that the person may turn JavaScript on, ask an administrator to create the account, or wait out a failed-login window. The chapter text is 20 §3.1.

Replaced text: 20 §3.1.

### A7. The issuer flow stays on the API

- **Date:** 2026-10-18
- **Source:** 0088 §5
- **Change:** extends §7
- **Summary:** The browser posts an issuer's button straight to the API's `POST /auth/{issuer}/start`, the provider returns to the API's callback, and the API redirects to the `returnto` the web tier passed, so the provider's code never reaches the web tier. The chapter text is 20 §3.1.

### A8. Routing at the auth base

- **Date:** 2026-10-18
- **Source:** 0089 §1
- **Change:** extends §3
- **Summary:** At the auth base the routing table is unchanged in shape: the API answers its authentication modules and the `/auth/` routes, the web tier the auth host's four special pages and the site's assets, and every other path is a 404 in a plain frame, since the auth host holds no wiki. The chapter text is 20 §2.1.

### A9. The skin in the build ID; `api_version` as a semantic version

- **Date:** 2026-10-29
- **Source:** 0097 §5, §15
- **Change:** extends §6, §8; amends §9
- **Summary:** The build ID that a composed page's `ETag` hashes and that a component sends as `X-Triplespace-UI-Build` names the skin that drew the page and its version as well as the binary's build, so a skin upgrade or a change of skin is build skew. The chapter text is 03 §10.3 and 20 §3.2 and §4.

Replaced text: 20 §4.

### A10. Stopping on `SIGTERM`, and the build ID a component sends

- **Date:** 2026-11-15
- **Source:** Direct: Claude, while building two of the gaps the implementation-claims audit found in the web tier (SCA-288), 2026-11-15; unconfirmed
- **Change:** extends §8, §11
- **Summary:** Two parts of this ADR are built as written, with these calls. (1) §11: on `SIGTERM` the web tier stops accepting, finishes what is in flight, and exits with status 0, as it already did on an interrupt; `triplespace-server` stops the same way, since an orchestrator sends it the same signal whether or not it serves the site. (2) §8, A9: the build ID a component is handed and sends back as `X-Triplespace-UI-Build` is `{binary's build}+{skin} {version}`, the one a page's `ETag` already hashed; until now a component was handed the binary's build alone, so a region request was never skew for a change of skin. Chapter text: 22 §4.7; 20 §3.2.

### A11. The first `action=purge`: tags queued, no render epoch yet

- **Date:** 2026-11-30
- **Source:** Direct: James, design discussion of 2026-11-30
- **Change:** amends §14
- **Summary:** `action=purge` is built for local pages and entities without a render epoch: it queues the target's `Cache-Tag` in the purge queue with the reason `purge` and no record, and on an entity reads again the titles of the remote pages it shows (0110 A12). James asked for purge to be built so that a stale title could be refreshed, and accepted leaving the epoch out: it exists to lapse a server-side render cache, which nothing serves from yet, and an `ETag` is a hash of the response until then. `forcelinkupdate` and `forcerecursivelinkupdate` are accepted and answered with a warning; a foreign title waits for mirrored pages. The confirmation page on the page's own URL is built with it, with no token on its form. A row of the purge queue may now name no record. Chapter text: 11 §4.6.

Replaced text: 11 §4.6.

### A12. A return URL on another origin is refused at the Action API's door

- **Date:** 2026-12-03
- **Source:** Direct: James, design discussion of 2026-12-03 (SCA-402)
- **Change:** amends §7
- **Summary:** `action=clientlogin` and `action=createaccount` answer `FAIL` with `ts-oauth-returnurl` for a `loginreturnurl` or `createreturnurl` on another origin, where §7 said any `returnto` off the request's own origin is ignored. The code already refused, and a test holds it (`external_identity.rs`); the text is brought to it. The reason: the Action API's door hands `state` back to the tool that began the flow through the return URL, so ignoring a foreign one leaves a flow the tool cannot finish, and a clear refusal serves it better. The site's door (`POST /auth/{issuer}/start`) is unchanged: its `returnto` is a title, never a URL. Chapter text: 18 §2.3; 20 §3.1.

Replaced text: 18 §2.3; 20 §3.1.

### A13. The page's scope: what a sub-request shares, and when it stops

- **Date:** 2026-12-05
- **Source:** Direct: Claude, while building the in-process transport's one session and its `read` exemption (SCA-397), 2026-12-05; unconfirmed
- **Change:** extends §4
- **Summary:** The embedded site resolves the tenant and the session when a page request arrives, counts the page once in the `read` class, and serves both to every sub-request the page makes, with three calls. (1) The tenant the host names is shared as the session is, since each sub-request would otherwise read the tenant list again. (2) A sub-request that is not a `GET` or a `HEAD` may change the session itself, so the sub-requests after it look the session up again: a page that logs the viewer out draws nothing afterwards for the session it ended. (3) The site's own files under `/ui/` are neither counted nor resolved for. Chapter text: 20 §2.2.

### A14. The embedded call's headers, a fixed upstream host, `web.mode` and the asset base

- **Date:** 2026-12-05
- **Source:** Direct: Claude, while building `web.mode`, `web.upstream_host` and `web.assets_from` (SCA-398), 2026-12-05; unconfirmed
- **Change:** extends §2, §4, §9
- **Summary:** Four calls made while building the three settings. (1) The in-process call forwards the page request's headers unchanged, where it had forwarded a fixed list; "unchanged" leaves off only what describes the page request's own body or asks for a conditional or partial answer (hop-by-hop headers, `Content-*`, `If-*`, `Expect`, `Range`, `Accept`, `Accept-Encoding`). (2) With `web.upstream_host = fixed` the web tier sends `Accept-Language` and `User-Agent` only (no cookie, credential, forwarded header or forwarder key), the reader is anonymous, the API-version check is skipped, and an entity page is drawn from `wbgetentities` where the Triplespace REST routes are absent. (3) `web.mode` defaults to `production`, where a fixed upstream host, an admin listener on the public listener's address, and a forwarder key file readable by group or others each refuse the start; in `development` each is a warning. (4) Under `web.assets_from` pages link the build's hashed files at the base, the Content Security Policy admits its origin for scripts, stylesheets and fonts only, and `/ui/assets/` redirects (307) to the base for a file the build does not hold. Chapter text: 20 §1.2, §2.2, §4.

### A15. How the web tier knows it is at the auth base

- **Date:** 2026-12-05
- **Source:** Direct: Claude, while building the web tier's routing at the auth base (SCA-399), 2026-12-05; unconfirmed
- **Change:** extends §3
- **Summary:** The web tier takes no setting naming the auth host and compares no `Host` itself, since only the API judges forwarded headers (§10): `meta=siteinfo&siprop=triplespace` reports `at_auth: true` at the auth base, and the site, which asks `siteinfo` for every page, then serves `Special:UserLogin`, `Special:CreateAccount`, `Special:Account` and `Special:UserLogout` (by path or `title=`, subpages included) and gives every other path a 404 in the plain frame: the shipped theme, no navigation, search or personal links, `no-store`. The files a page links are served as anywhere, the skin's and theme's (`/ui/skins/`, `/ui/theme/`) with `/ui/assets/`, since the four pages could not be drawn without them. The API does not report `at_auth` yet: it answers nothing at the auth base until 0089 §7's modules are served there, so today a path at the auth base gets the API's plain-text 404 from the embedded site and the unavailable page from `triplespace-web`. Chapter text: 20 §2.1.

### A16. The response cache as built: bounds, defaults, what is stable, and the notice cookie

- **Date:** 2026-12-05
- **Source:** Direct: Claude, while building the response cache, `max-age` and the notice cookie (SCA-400), 2026-12-05; unconfirmed
- **Change:** extends §5
- **Summary:** Calls made while building §5. (1) `web.cache` defaults to `memory`; a web tier with `web.upstream_host = fixed` uses none. (2) Bounds the text did not give: a body over 1 MiB is not kept, the in-process cache holds 64 MiB of bodies, and an entry unused for an hour is dropped in either backend. (3) The key's host is the one the browser named; a request that is itself conditional does not consult the cache. (4) `web.cache.max_ttl` above 60 seconds is refused at startup, not lowered. (5) The Valkey is reached at a `redis://` URL, without TLS for now; `production` refuses one with no password file unless the URL names a literal internal address or carries the password, since a name is not resolved for this check; an unreachable Valkey or a refused password stops the start. (6) "The registries and message bundles" are, today, `meta=siteinfo` and `meta=allmessages` asked for alone, and `GET /version`: `allmessages` joins `siteinfo` because `siteinfo` already carries the wiki's interface overrides, so an override edited or deleted is up to 60 seconds late in the web tier's frame either way. `GET /settings/schema` stays revalidated, since it reports values. (7) The notice cookie is `tsnotice`, `HttpOnly`, `SameSite=Lax`, 20 seconds; the page that shows it clears it and is `private, no-store`; its first code is `saved`, after a document page's edit form. The account pages' `tsnotice` query parameter, which the API's redirects set, stays as it is. Chapter text: 03 §10.2; 20 §1.2.

### A17. A page's tags are its subjects', under a cap that drops the caching and never a tag

- **Date:** 2026-12-05
- **Source:** Direct: Claude, while bounding the `Cache-Tag`s of every page kind (SCA-401), 2026-12-05; unconfirmed
- **Change:** extends §6
- **Summary:** Two calls. (1) Against the running API an entity page, its history and a search result still carried a tag for every entity the subject's values name, up to the 200 the API puts on its own responses (0004 A27), since the page took every tag of every response it used. The web tier now keeps, of a response's `entity:` tags, those of the entities the response was asked for; a cluster formed or dissolved around a value reaches the page at `s-maxage`, as a label does. (2) The stated cap is 128 tags and 4096 bytes. Over it the page is `private, no-cache` with no tags, since a truncated list would hide a kept page from a purge. `region=row/{id}` waits on Table pages. Chapter text: 03 §10.3.

### A18. Reading `api_version` without a tenant, the version the site is built against, and the release before's files

- **Date:** 2026-12-05
- **Source:** Direct: Claude, while building `api_version` as a semantic version, `/readyz` and the previous release's assets (SCA-403), 2026-12-05; unconfirmed
- **Change:** extends §9
- **Summary:** Four calls. (1) `/readyz` has no tenant's host, and `siteinfo` and `GET /version` both need one, so the API reports `api_version` in a `Triplespace-Api-Version` header on `/healthz`, whose body stays `ok`. An API that sends no such header predates it and is reported as older than the tier. (2) The site is built against `0.1.0`, the level it has required until now, and not `0.7.0`, the API's own: the recorded parity corpus is of level 6 and the site hides what an API lacks by capability, so the minor rises when the site stops working without something. (3) The release before's files are a second embedded folder, `ui/dist-previous`, filled by `tools/keep_previous_assets.sh` when a release is cut and served where this build has no file of the name. No release procedure runs the script yet. (4) The `action=parse` fallback has nothing to fall back from: no page renders wikitext in the browser, the edit form previews through `action=parse` every time, and `action=parse` reports no renderer version yet. The comparison is built with the first preview that uses `scatter-wasm`. Chapter text: 20 §4.

### A19. The web tier's request IDs, spans and metrics as built

- **Date:** 2026-12-05
- **Source:** Direct: Claude, while building the web tier's tracing spans and metrics (SCA-404), 2026-12-05; unconfirmed
- **Change:** extends §11
- **Summary:** Calls made while building §11. (1) A request with no `X-Request-Id`, or with one that is not a token of at most 128 letters, digits, `-`, `_`, `.` and `:`, is given an ID by the tier; the response carries the ID back. (2) A span carries the method, the path without its query, the request ID, the status and the time. Spans and events are written to standard error at `web.log_level`, a new setting, `info` by default; the OTLP exporter of 0033 §13 is not wired. (3) The metrics are served at `GET /metrics` on `web.admin_listen` in the Prometheus text format, under the names `web_page_duration_seconds{kind}`, `web_page_api_calls{kind}`, `web_api_calls_total{outcome}` and `web_response_cache_requests_total{result}`; the rates are left to the scraper. (4) The page kind is one of a closed set the site's router marks on the response, so that it can label a metric. (5) The calls counted and traced are those that reach the API, beneath the response cache. `triplespace-web` gains `tracing`, `tracing-subscriber`, `metrics` and `metrics-exporter-prometheus`. Chapter text: 22 §4.7; 20 §1.2.

### A20. The response cache's Valkey over TLS

- **Date:** 2026-12-05
- **Source:** Direct: Claude, while building TLS to the response cache's Valkey, 2026-12-05; unconfirmed
- **Change:** extends §5
- **Summary:** A16 left the cache's Valkey reachable in plain text only. Calls made while adding TLS. (1) A `rediss://` URL in `web.cache.valkey_url` means TLS, through the `redis` crate's rustls support on the workspace's aws-lc-rs provider, so no second TLS stack is linked. (2) The certificate is verified against the system's roots; `web.cache.valkey_ca_file` names a PEM authority to verify against instead, for a Valkey whose certificate a private authority signed. There is no client certificate and no way to skip verification. (3) In `production` mode a Valkey whose URL does not name a literal internal address is refused unless reached over TLS, as well as needing its password file: a password alone would cross the network in the clear, with every cached body. (4) A URL that carries a password is refused in `production` mode wherever it points, where A16 let it stand in for the password file: the URL is on the command line or in the environment, and secrets come from files (§2). In `development` mode (3) and (4) are warnings. (5) The test of both backends gains a third run against a Valkey over TLS, named by `TRIPLESPACE_TEST_VALKEY_TLS_URL` and `TRIPLESPACE_TEST_VALKEY_CA_FILE` and skipped without them; `tools/dev_env.sh` starts one with a certificate it makes, and CI does the same.

Replaced text: 03 §10.2 (the URL that carries its password); 20 §1.2 gains the setting.

### A21. Closing the gaps an audit of §1, §2, §4 and §8 found

- **Date:** 2026-12-05
- **Source:** Direct: Claude, while closing the gaps a statement-by-statement audit of the web tier found (SCA-652), 2026-12-05; unconfirmed
- **Change:** amends §4, §8; extends §2
- **Summary:** Calls made where the code and the text disagreed, or the text left a choice. (1) **`X-Forwarded-Proto`.** The tier relayed the header and sent none where none arrived. It now sends `http` then: its listener is plain HTTP, so that is the scheme the browser used to reach it, and the API believes it only from a hop it trusts. (2) **HTTP/2.** The text said pooled HTTP/2; over plain `http` to an internal address the tier speaks HTTP/1.1 with keep-alive, since HTTP/2 without TLS's negotiation has to be assumed of everything between the two. The text now says so, and the code is unchanged. (3) **Errors name no URL.** An unreachable API was reported, and logged, with the request's URL and query; the URL is now left out. (4) **Full URLs in fragments.** The text said a fragment's links are full URLs and they were paths. A fragment's `href`, `src` and `action` attributes that are paths now gain `general.server`; pages are unchanged, and a component that swaps a fragment in gets links to the same pages. (5) **A document page's fragment** ignored `region` and the build header; a region named there is now `400`, and another build's component gets `409`, as on an entity or a thread. (6) **A missing or confidential target.** The text said a fragment answers exactly as its page would; the code answers with the page's status and an empty body, alike for both, which keeps what 0056 §5 asks and spares a component a framed error page. The text now says that, and the code is unchanged. (7) **The admin listener** was compared with the public one as written, so `localhost:8081` beside `127.0.0.1:8081` passed; they are now compared as resolved, by port and address, with every-address matching any.

Replaced text: 20 §2.2 (the transport; `X-Forwarded-Proto`); 20 §3.2 (errors; links); 20 §1.2 gains the listener comparison.

### A22. A table's row as a region, and purges counted

- **Date:** 2026-12-05
- **Source:** Direct: Claude, while building `region=row/{id}` and the rate class of `action=purge` (SCA-652), 2026-12-05; unconfirmed
- **Change:** amends §8, §14
- **Summary:** (1) **`region=row/{id}`** is built: one listed row of a `Table` page's grid, drawn by the template the grid draws each row with. The ID is matched as the table writes it, without regard to case. A row the table does not list, a row of a page that is no table, and a row with `oldid`, since an old revision is drawn as its text, are unknown regions, `400`; a table that is not there answers as its page does. A21 said a document page has no regions; it has this one. (2) **A row is read as the whole grid is,** every row's entity with it, and only the one row is drawn. That costs what the page does, and buys what §8 asks: the row carries the grid's `Cache-Tag` and validator and cannot drift from it. Reading the one row's entity alone would be cheaper and would give it tags of its own. (3) **A region's `ETag`** was said to be its page's. On an entity it is. On a document page the fragment's is that of the content alone, since the page also reads what is the viewer's, such as the watch control; the text now says so, and the code is unchanged. (4) **A purge is counted in the `parse` class,** one act for each target named, before any target is looked at, so the count tells a caller nothing of what it may read. Over the limit the answer is the Action API's `ratelimited` with `retry-after` in the error, at status `200` as module errors are, where the `read` class answers `429`. A purge of a foreign title still waits on mirrored pages.

Replaced text: 20 §3.2 (errors; caching); 11 §4.6 (who may purge).

### A23. A reader over the rate limit is answered `429`, with the API's wait

- **Date:** 2026-12-07
- **Source:** Direct: James, 2026-12-07 (a rate-limited reader is answered `429` with `Retry-After`); the wait where the API names none and how the refusal is told from a route's own are Claude's, while building it, 2026-12-07; confirmed by James, 2026-12-07
- **Change:** extends §4
- **Summary:** `triplespace-web`'s requests are counted against their reader's `read` limit like any client's (§4), and the API refuses one over it with `429` and `Retry-After` (07 §6.3). The site read that refusal as an answer it could not read: the page was "The site is unavailable" under `502`, the status of a fault waiting will not mend, with no `Retry-After`. Now a page any of whose requests the rate layer refused, the frame's own or one made after them, is `429` with the API's `Retry-After`, `no-store`, and a page that says to wait that many seconds; where the refused request was the frame's, in the plain frame. (1) Where the API names no wait the page gives 30 seconds, the wait of the page for an API that is away. (2) The rate layer's refusal is a `429` that is the Action API's `ratelimited` error (`MediaWiki-API-Error`) or, on any other path, plain text; a route's own `429` (sending codes, exports) is a JSON answer with its own code and wait and stays its caller's to read. Found by the permission battery through the web tier, whose `cache` section read 18 such pages as wrong answers. Chapter text: 20 §2.2.

Replaced text: none; 20 §2.2 gains a paragraph.

### A24. A composed page carries its tenant's tag

- **Date:** 2026-12-08
- **Source:** 0014 A36
- **Change:** amends §6
- **Summary:** A page the web tier composes carries its tenant's `Cache-Tag`, `tenant:{slug}`, beside its subjects' and its render manifest's, because every API answer it used carries it and the page keeps every tag but the `entity:` tags of entities it is not about. A namespace's, a graph's or the tenant's `read` ACL queues that tag, so a composed page under the restriction leaves the CDN at once rather than at `s-maxage`. Chapter text: 03 §10.3, §12.4. Replaced text: 03 §10.3.

### A25. What a private tenant answers an outsider is not stable

- **Date:** 2026-12-10
- **Source:** Direct: Claude, while adding sections to the attack battery (SCA-694), 2026-12-10; unconfirmed
- **Change:** amends §5
- **Summary:** `meta=siteinfo` and `meta=allmessages` asked for alone carry no `max-age` when a private tenant answers a reader outside it: that answer is revalidated like any public one. A16 classed both as what no purge changes, and the reduced answer of a private tenant is made by the tenant's `read` ACL and unmade when it is lifted. The web tier kept it for up to a minute, and for that long after a tenant was made public its site told a reader without credentials that no page of it existed, while the API served them. The battery's `cache` section reads a page straight after the tenant is made public; it met this once the sections of SCA-694 made the run long enough for the kept answer to be the private one. The public answer keeps its `max-age`; what that costs across a restriction is Q7. Chapter text: 03 §10.2.

Replaced text: 03 §10.2.
