# 0110. Remote: a keyed type for pages and revisions on multi-site hosts

- **Status:** Proposed
- **Date:** 2026-11-15
- **Updated:** 2026-12-02 (A14)
- **Author:** James Hare / Claude Opus
- **Uses:** [0004](0004-identity-clusters-and-equivalence.md), [0017](0017-entity-id-grammar.md), [0029](0029-resolver-namespaces.md), [0038](0038-page-metadata-and-categories.md), [0054](0054-forking-a-mirrored-page.md)

## Context

Statements about Wikipedia articles, and citations of particular revisions, have nothing to point at. A page on another site is not an entity: a statement cannot be made about it, and it cannot be the value of a "cites work" statement, short of minting an item for each page. Derived statements cite the revision they came from by URL with `oldid` ([0071](0071-derived-statements-from-mirrored-pages.md) §6), which is a reference, not a value. Sitelinks reach only local pages once a page is served from a repository ([0052](0052-page-repositories-and-title-inheritance.md) §6, in [04](../architecture/04-entities-and-identifiers.md) §5.3).

Many pages already have stable identifiers that need no minting. A **host** that runs many sites gives each site a short name and numbers each site's pages and revisions: Wikimedia's database names (`enwiki`) with MediaWiki's page and revision IDs, and Miraheze's, are the cases in view. `enwiki` and page 12 is English Wikipedia's article *Anarchism*, whatever its title becomes; `enwiki` and a revision ID is one revision forever. Nothing in that pattern is particular to MediaWiki: any host that names its sites and numbers their pages and revisions fits it.

Four existing mechanisms were tried before the ADR was drafted, in the design discussion of 2026-11-12 to 2026-11-15:

- **A keyed type declared in an instance's configuration.** Not possible: a keyed type's grammar and normalizer are code, chosen by the type's name, and `keyed-types.toml` is embedded at build time ([0009](0009-keyed-entity-types-and-domain.md) §1). Notation schemes are allocated in the registry only, never by an instance ([0048](0048-notation.md) §2).
- **An entity source per site** ([0078](0078-entity-sources.md)). Possible without code, as `enwiki:P12` and `enwiki:R123`, but the upstream prefix must be letters, so the form cannot be `enwiki-p12`; it takes one source, one source number and one namespace per site; and a source's name shares the table of slugs with providers, so `enwiki` is refused once English Wikipedia's provider entry (pending in `registry/README.md`) is written.
- **A resolver** ([0029](0029-resolver-namespaces.md)). A resolver finds the item that carries a key; it would need an item per page, which is the minting this is meant to avoid. Its normalizers are code too.
- **A provider per site, with ranged page IDs** ([0052](0052-page-repositories-and-title-inheritance.md) §6). Those IDs exist only for sites the instance serves pages from, and they are numbers, not something an editor types.

A keyed type fits. A keyed entity exists because its key is valid, needs no create, carries statements, and is referred to by a data type of its own ([04](../architecture/04-entities-and-identifiers.md) §3.3). The first draft of this ADR made it a type for Wikimedia alone; James asked for it to be stated for any host.

### Direction

James's direction, from the design discussion of 2026-11-12 to 2026-11-15:

- **"There's a namespace, Wikimedia:, and an identifier in three parts: database slug, hyphen, "r" for revision or "p" for page, and then the number. Wikimedia is the upstream provider, and the database code, r/p, and ID come together to uniquely identify a page or revision."**
- **"I think this most fits the conventions of a keyed type."**
- **"What if we get rid of the domain fallback?"** An earlier form accepted a domain in place of the site's name; it is dropped, so the key is checked by its form alone.
- **"Draft the ADR for the Wikimedia keyed type using site aliases. Write a Python script to update the file based on the site matrix."**
- **"It's a pattern usable by any provider that hosts multiple websites and identifies pages and revisions. This includes Miraheze. It could include any non-wiki that happens to fit that pattern. Could you re-frame the ADR in provider-neutral terms?"**
- **"Rename to Remote."** (2026-11-16, of the working name `hosted`.)
- **"If content syncing is enabled for that wiki, it goes to the synced copy of that wiki page. Otherwise, it falls back to working like an entity page."** (2026-11-16, of what `Remote:` shows on a tenant that serves the site.)
- **"Semantically, Remote:examplewiki-p12 can only refer to examplewiki, and if you fork, you get a new entity."** (2026-11-16, of forks.)
- **"This is the concept of page statements (as opposed to entity statements). If a remote wiki page is synced, it should have local page statements (e.g. projections from categories), and so you can access the data for the page that way. When there is no synced wiki page, the data is the only thing."** (2026-11-16, of how the data of a synced remote page is reached.)
- **"I accept your recommendations for Q9, Q11, Q12."** (2026-11-16.)

## Decision

### 1. The `remote` keyed type (extends 0009 §1)

*Current text: [04](../architecture/04-entities-and-identifiers.md) §3.1, §3.11.*

### 2. Hosts

*Current text: [04](../architecture/04-entities-and-identifiers.md) §3.12.*

### 3. What a remote key names (extends 0048 §3; amends 0078 §2)

*Current text: [04](../architecture/04-entities-and-identifiers.md) §3.9, §3.11; [05](../architecture/05-providers-and-ingest.md) §6.2.*

### 4. Links come from a host's site list (uses 0026 §2)

*Current text: [04](../architecture/04-entities-and-identifiers.md) §3.11, §3.12.*

### 5. Wikimedia's site list is generated (extends 0026 §2)

*Current text: [06](../architecture/06-statements-and-properties.md) §4.3.*

### 6. Namespace and content model (extends 0008 §2, 0041 §3)

*Current text: [10](../architecture/10-pages-and-content-models.md) §1.4, §4.4.*

### 7. Crates (extends 0005 §2)

*Current text: [22](../architecture/22-crates-and-stack.md) §2.1.*

### 8. A remote key on a tenant that serves its site (uses 0052 §1, §6; uses 0054 §1)

*Current text: [04](../architecture/04-entities-and-identifiers.md) §3.11.*

### 9. A synced remote page carries page statements (amends 0052 §7; settles 0052 Q1)

*Current text: [13](../architecture/13-mirrored-pages.md) §1.7.*

## Alternatives considered

- **One keyed type per host,** `wikimedia:enwiki-p12` and `miraheze:…`. Each host would cost a keyed type, a namespace pair, a data type and an entity type variant, which is what [0048](0048-notation.md) set out to stop for vocabularies; and a property that cites a page would need one data type per host. One type with the host in the key, as a notation carries its scheme, costs a registry entry per host.
- **A notation scheme per host,** `notation:wikimedia:enwiki-p12`. It would cost no type at all. It was not chosen because a notation is a string, not the thing it names ([04](../architecture/04-entities-and-identifiers.md) §3.9): `notation:osm:amenity=cafe` is a tag and not the café. A "cites work" value, or a statement about an article, needs to be the page or revision itself, as a Domain is the domain.
- **One type for pages and another for revisions.** Two data types would let a property require a revision. The `p` or `r` in the key already tells them apart, and a property that must take one kind can say so with a constraint; one type keeps one namespace and one data type.
- **The host as a provider in `providers.toml`.** A provider mints entities that are mirrored and carries codes, numbers and issuers ([05](../architecture/05-providers-and-ingest.md) §1.5); a host here mints nothing that Triplespace stores, and needs only a name, a site grammar and how to link. It gets its own small registry, as notation schemes do.
- **A domain in place of the site's name** (`remote:wikimedia:en.wikipedia.org-p12`), or accepted as input and rewritten. Rewriting needs a site list, which changes and which tenants extend, so the same input could give different keys on different instances, while a keyed ID and its IRI must be the same everywhere ([04](../architecture/04-entities-and-identifiers.md) §3.5). Dropped (Direction).
- **The configuration-only routes and a provider per site,** set out in the Context.

## Consequences

- **A page or revision on any registered host can carry statements and be a value without an item being minted,** and a re-run ingest that names it is idempotent, as with any keyed type.
- **A new host costs one registry entry,** and a grammar in code only when its sites are named in a way no existing grammar admits. Miraheze is drafted as a candidate.
- **The key is checked by form, not existence.** `remote:wikimedia:enwikii-p12` is valid, as `domain:example.invalid` is. A site the host's site list does not name gets no link, and the UI says so; nothing is refused.
- **IDs are long, and typed short.** `remote:wikimedia:enwiki-p12` is the ID and `Remote:wikimedia:enwiki-p12` the title. Host names join the table of keyed-type, resolver and scheme names, so `wikimedia:enwiki-p12` typed into `/resolve` or search finds it.
- **A page can have two IDs on one tenant:** `remote:wikimedia:enwiki-p12`, and the provider-ranged page ID it has when the tenant serves English Wikipedia's pages (04 §5.3). They are different things, an entity and a page, and nothing joins them yet (Q5).
- **One more `wikibase-*` data type** that no Wikibase client knows, as [0041](0041-content-models.md) Q2 and [0048](0048-notation.md) Q4 already ask about.
- **The site aliases list every public Wikimedia wiki,** 1,029 of them, where nine were written by hand; `group` now reads `special` for Commons and Wikidata, which the hand-written seed had as `commons` and `wikidata`. Nothing reads `group`.
- **314 and 315 are allocated,** leaving 316–319 in the second block.

## Open questions

- **Q1. The name.** *Settled by §1.*
- **Q2. The label.** *Settled by A1.*
- **Q3. A namespace alias per host.** *Settled by A2.*
- **Q4. Who may register a host.** *Settled by A3.*
- **Q5. Remote keys and page repositories.** *Settled by §8.*
- **Q6. A revision's page.** *Settled by A4.*
- **Q7. Miraheze's site list.** *Withdrawn: James deferred Miraheze support on 2026-11-16; it stays a commented candidate in `hosts.toml`.*
- **Q8. Whether this ends 0048's rule of thumb.** *Settled by A5.*
- **Q9. Which repository serves a site.** *Settled by §8.*
- **Q10. Reaching the entity on a served site.** *Settled by §9.*
- **Q11. One set of data or two.** *Settled by §9.*
- **Q12. Category projections on a synced page.** *Settled by §9.*
- **Q13. Titles without serving the site.** *Settled by A11.*
- **Q14. Pasting a URL as a value.** Whether the value editor turns a pasted URL into a key. A `?curid=` or `?oldid=` URL converts with no lookup; a title URL needs the lookup of Q13 in reverse. The key's own grammar stays as it is, with no domain in it (§1).
- **Q15. Labels from other sources: auto-labels.** A11 gives a label an origin, and a fetched title is the first label that is neither stored nor computed from the key. James sees a general concept in it: a label derived from the entity's home site, as here, or from one of its own statements, such as a "title" property; the `origin` of `GET /labels` would say `property` for that one. It needs an ADR of its own. Open: whether such a label is a term, so that search, RDF and Wikibase JSON carry it, where a fetched label is display only today; which property supplies it, in what order, and what a property with several values or languages gives; and what Wikibase clients do with a label they did not write, which they may write back as stored.

## References

- [MediaWiki API: Sitematrix](https://www.mediawiki.org/wiki/Extension:SiteMatrix/API)
- [Manual:Page table, `page_id`](https://www.mediawiki.org/wiki/Manual:Page_table) and [Manual:Revision table, `rev_id`](https://www.mediawiki.org/wiki/Manual:Revision_table)
- [Help:Permanent link (`?curid=`, `?oldid=`)](https://www.mediawiki.org/wiki/Help:Permanent_link)
- [Miraheze](https://meta.miraheze.org/)
- [Wikimedia User-Agent policy](https://foundation.wikimedia.org/wiki/Policy:Wikimedia_Foundation_User-Agent_Policy)

## Amendment log

### A1. Labels are built from what the tenant knows

- **Date:** 2026-11-16
- **Source:** Direct: James, design discussion of 2026-11-16
- **Change:** amends §1
- **Summary:** Settles Q2. A remote key's labels are editable, as a keyword's are, and a stored label always wins. Chapter text: 04 §3.11.

Replaced text: 04 §3.11.

### A2. A host may name a title alias

- **Date:** 2026-11-16
- **Source:** Direct: James, design discussion of 2026-11-16
- **Change:** extends §2, §6
- **Summary:** Settles Q3. A host entry may carry `alias`, a title form that normalizes to the canonical `Remote:` title and takes no namespace number: `Wikimedia:enwiki-p12` is `Remote:wikimedia:enwiki-p12`. An alias colliding with a namespace name or alias or a site-alias interwiki prefix on the tenant is refused. Wikimedia's alias is `Wikimedia`; its interwiki prefix points to the Foundation's governance wiki, and the alias's talk titles avoid the interwiki prefix that `Remote talk:wikimedia:…` begins with. Chapter text: 04 §3.12; 10 §1.4.

### A3. Tenants may declare hosts

- **Date:** 2026-11-16
- **Source:** Direct: James, design discussion of 2026-11-16
- **Change:** amends §2, §3
- **Summary:** Settles Q4. Besides registry hosts, a tenant may declare a host as a `remote-host` config record, on the entity-source pattern: its name joins the tenant's table of names under the sources' rules, its keys mean something only on that tenant, its IRIs are under the tenant's base, its site grammar is a built-in one, and it can be promoted to the registry, keeping its keys' form and recording each old IRI as `owl:sameAs` the new. Chapter text: 04 §3.11, §3.12; 05 §6.2, §6.3; 23 §2.2.

Replaced text: 04 §3.12, §3.11, the Grammar row; 05 §6.2.

### A4. The `revision-of` role

- **Date:** 2026-11-16
- **Source:** Direct: James, design discussion of 2026-11-16
- **Change:** extends §1
- **Summary:** Settles Q6. Which page a remote revision key belongs to is said by a statement whose property plays the role `revision-of`, asserted by ingests on the revision key with the page key as value; on a tenant that serves the site it is to be projected as well, once synced pages' projected statements exist. Chapter text: 04 §3.11; 06 §1.2.

### A5. Remote is an umbrella over keyed types

- **Date:** 2026-11-16
- **Source:** Direct: James, design discussion of 2026-11-16
- **Change:** extends §3
- **Summary:** Settles Q8 with James's justification: Remote is an umbrella over what would be one keyed type per host, and what qualifies those things as keyed is that they are self-validating in identity, which is the test any new keyed type must pass. 0048's rule stands for terms. Chapter text: 04 §3.9.

### A6. The built label names the site first

- **Date:** 2026-11-29
- **Source:** Direct: James, design discussion of 2026-11-29
- **Change:** amends §1
- **Summary:** A remote key with no stored label is shown as the site, a colon, and then the page's title where the tenant knows it, or "page" or "revision" and the number where it does not: "en.wikipedia.org: Judith Butler", "en.wikipedia.org: page 148809", "enwiki: page 12" for a site the list does not name. James asked for the form `{domain}: page|revision {number}` in place of A1's "page ID 148809 (from en.wikipedia.org)", and confirmed the title form by the same pattern. A stored label still wins. Chapter text: 04 §3.11.

Replaced text: 04 §3.11.

### A7. One key-scheme role for every keyed type

- **Date:** 2026-11-29
- **Source:** Direct: James, design discussion of 2026-11-29
- **Change:** extends §1, §3
- **Summary:** One role, `key-scheme`, restricts the values of a property of any keyed data type that has schemes, in place of `notation-scheme` (0048 A6, 0003 A20). James asked whether remote could inherit the notation scheme system as one scheme system with a controlled grammar per use. The role, the write-path refusal (`ts-key-scheme`) and the editor that hides a property's only scheme are shared; each keyed type supplies the grammar of a scheme: a notation's scheme name, and for a remote key a host, optionally narrowed to one site and then to pages or to revisions (`wikimedia`, `wikimedia:enwiki`, `wikimedia:enwiki-p`). A kind across every site of a host is not expressible, which James accepted until someone needs it. The two registries stay separate files, since a host carries fields a notation scheme has not. Chapter text: 04 §3.9; 06 §1.2.

### A8. Surrogate counters follow the registry

- **Date:** 2026-11-29
- **Source:** Direct: James, design discussion of 2026-11-29
- **Change:** extends §1
- **Summary:** An instance has one surrogate counter for each keyed type its registry names, read from the registry and not from a list kept beside it, and an instance created before a type was registered gains that type's counter without a migration written for the type. Remote is the first type added to a registry that instances already run on. Chapter text: 04 §3.4.

### A9. The missing counters are created by `triplespace migrate`

- **Date:** 2026-11-29
- **Source:** Direct: Claude, while building the remote keyed type, 2026-11-29; confirmed by James, 2026-11-29
- **Change:** extends §1
- **Summary:** The counters A8 calls for are created when `triplespace migrate` runs, which names the ones it made, and not when the server starts, as was first proposed to James. Creating a sequence needs the right to create in the `log` schema, which the server's database roles do not hold (0013 §4), and `migrate` is already the step every upgrade runs with those rights. Until it has run, a write to a remote key fails for want of the counter. Chapter text: 04 §3.4.

### A10. The site's page crate builds the label and the link

- **Date:** 2026-11-29
- **Source:** Direct: Claude, while building the remote keyed type, 2026-11-29; confirmed by James, 2026-11-29
- **Change:** amends §4; extends §7
- **Summary:** `triplespace-ui-pages` builds a remote entity's label (A6) and its link, and depends on `scatter-keyed` for it: `scatter-keyed` parses the key and fills the host's URL template, and the site's base comes from `scatter-wikibase-model`'s site aliases. §4 had `scatter-wikibase-model` build the link, which it cannot without the host registry, and that crate does not depend on `scatter-keyed`. The link is drawn on the identity line in the place where another entity shows its concept IRI, so no skin template changes. Chapter text: 04 §3.11; 22 §2.1.

Replaced text: 04 §3.11.

### A11. A page's title is read from its site and is a fetched label

- **Date:** 2026-11-30
- **Source:** Direct: James, design discussion of 2026-11-29 and 2026-11-30
- **Change:** amends §1; extends §2
- **Summary:** Settles Q13. A remote key with no stored label is shown by its page's title without the tenant serving the site: the instance reads the title from the site's Action API and keeps it in the label cache of 0070 §4 (0070 A14), for `entities.label_ttl`. James wanted the title inferred from the page ID by an automated process, and chose a server-side lookup over the reader's browser asking the site, which would send every reader's address there and do nothing without JavaScript. A host entry gains `api_url`, `{base}/w/api.php` for Wikimedia. A rename is learned when the entry expires, which James took as the baseline. The requests are on by default with no setting of their own, as the label cache's are, and carry only page and revision numbers. A revision key shows its page's title and its own number, "en.wikipedia.org: Judith Butler (revision 1234567)". On how the title reaches the site, James chose it as the entity's label over a separate `titles` map: it fills the role a label has, as if an item had been made for the article, and its provenance is said by an `origin` on every label of `GET /labels` (0012 A97), `fetched` here. The site's name stays before a fetched title and a stored label is shown as written; the title is in its site's language whatever the reader's chain. Chapter text: 04 §3.11, §3.12; 05 §5.6; 18 §3.2.

Replaced text: 04 §3.11.

### A12. A purge reads a remote page's title again

- **Date:** 2026-11-30
- **Source:** Direct: James, design discussion of 2026-11-30
- **Change:** extends §1
- **Summary:** `action=purge` on an entity drops the cached titles of the remote pages and revisions it is, or names in its statements, and asks their sites again, at most as many as the label cache asks for in one call. James proposed purge as the way to refresh a title that a rename has left stale, over the entry's lifetime alone (A11), and chose both targets: the remote entity's own page, and a page that cites it, which is the one a reader is looking at. Chapter text: 04 §3.11; 11 §4.6.

### A13. A property's only scheme is filled in, and scheme statements are checked

- **Date:** 2026-11-30
- **Source:** Direct: Claude, while building key-scheme enforcement, 2026-11-30; unconfirmed
- **Change:** extends A7
- **Summary:** Where a property has exactly one key scheme, the Action API reads a value that is not a whole key as the rest of one, so `remote:148809` is stored as `remote:wikimedia:enwiki-p148809`; a whole key is never reinterpreted. Proposed to James on 2026-11-30 with four other calls and built on his "Let's build SCA-620", which named none of them singly: the check runs in the Action API and in change-set validation, which fills nothing in; a scheme statement is checked and stored in canonical form, refused with `ts-key-scheme-invalid`; a deprecated scheme statement restricts nothing; and a property page's notice that no scheme is set is left for later. Chapter text: 04 §3.9.

### A14. A synced remote page shows what inverse properties project onto its key

- **Date:** 2026-12-02
- **Source:** 0116 §2
- **Change:** extends §9
- **Summary:** A synced page's page statements are its remote entity's, so the statements inverse properties project onto the remote key are among them, and need no category membership. Chapter text: 13 §1.7; 06 §7.2.
