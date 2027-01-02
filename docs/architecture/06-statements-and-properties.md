# 06. Statements and properties

This chapter describes what a statement means on a Triplespace instance once it is stored: the semantic roles that let shape detection, resolvers and constraints refer to a property without knowing its ID, property constraints and where their violations appear, resolver namespaces, sitelinks as normalized URLs and the pages they pair with items, the pages that carry statements of their own, and badges. It assumes the log and change-set records of [01](01-log-and-records.md), the resolved view of [02](02-graphs-rdf-and-query.md), the `view` tables of [03](03-storage-caches-and-search.md) and the entity IDs, clusters and value normalizers of [04](04-entities-and-identifiers.md). The statement itself is canonical Wikibase JSON in source form: its ID keeps Wikibase's `<EntityId>$<UUID>` form ([04](04-entities-and-identifiers.md) §2.1) with the entity ID its source wrote, and the entity part is rewritten to the consumer's preferred form in responses ([04](04-entities-and-identifiers.md) §4.9, §4.12); its `unit`, `globe` and `calendarmodel` are prefixed entity IDs, expanded to IRIs on output ([04](04-entities-and-identifiers.md) §4.7); statements with the same key fuse in the resolved view ([04](04-entities-and-identifiers.md) §4.8); a `wikibase-notation` property's scheme is [04](04-entities-and-identifiers.md) §3.9. How statements are drawn and edited is [19](19-site-ui.md); the API routes that read and write them are [18](18-api.md).

## 1. Semantic roles

*Sources: [0003](../decisions/0003-statement-ui.md) §7; [0082](../decisions/0082-source-form-and-the-shared-view.md) §5.2.*

Property IDs differ between Wikibases, so shape detection and the rank rules refer to **roles**. Each instance maps its own properties onto those roles. A role binding is a `config` record of kind `role` ([23](23-configuration-and-registry.md) §2.2), and the kind has **an instance-scope record beside the tenant records**. The instance record binds the roles that shared rows are computed under: the constraint checker computes shared-row violations under it (§2.4), and the adapters read it and never a tenant's, so that a provider's key map or role list means one property on every tenant ([04](04-entities-and-identifiers.md) §4.6; [05](05-providers-and-ingest.md) §8.8, §8.11). A tenant's record binds roles for its own statement UI, resolvers and constraints on its own data, and may add a local property beside a mirrored one for a role (§1.1); it may not rebind a role the instance record binds, and a tenant-scope write that tries is refused with `ts-instance-policy` ([04](04-entities-and-identifiers.md) §4.10). Where a tenant's bindings differ from the instance's, the difference produces overlay rows for what it touches, which on a Wikidata mirror is everything, so in practice a tenant on a farm does not rebind the constraint roles.

### 1.1 The roles of the statement UI

*Sources: [0003](../decisions/0003-statement-ui.md) §7.*

| Role | Used by | Wikidata property |
|---|---|---|
| `time-point` | Series shape, sort order | P585 point in time |
| `time-start` | Timeline shape | P580 start time |
| `time-end` | Timeline shape | P582 end time |
| `deprecation-reason` | The deprecated fold's labels; "Mark as deprecated…" | P2241 reason for deprecated rank |
| `reference-work` | Footnote titles | P248 stated in |
| `series-ordinal` | Numbered lists | P1545 series ordinal |

- **Mirrored properties.** On an instance that mirrors Wikidata, mirrored properties carry the `WDP` prefix, so the map reads `WDP585`, `WDP580` and so on.
- **Local and mirrored forms together.** One role can have both a local and a mirrored property: for example, `P12` and `WDP585` can both be `time-point`.
- **Constraints as hints.** Wikidata properties declare allowed and required qualifiers as property constraints (P2302). When a group has no statements, or only one or two, these constraints can seed the table's columns before any data exists. They are hints only: once there is enough data, detection on that data wins.
- **Linked forms.** If a local and a mirrored property are linked by `equivalent-property`, a role map can name either one ([0004](../decisions/0004-identity-clusters-and-equivalence.md) §6, in [04](04-entities-and-identifiers.md) §4.6).

### 1.2 Roles bound by other ADRs

*Sources: [0003](../decisions/0003-statement-ui.md) §7; [0048](../decisions/0048-notation.md) §4; [0110](../decisions/0110-remote-pages-and-revisions.md) A4; [0110](../decisions/0110-remote-pages-and-revisions.md) A7; [0114](../decisions/0114-badges.md) §2; [0116](../decisions/0116-inverse-properties.md) §1, §3, §9, §10; [0003](../decisions/0003-statement-ui.md) A28, A29.*

Other ADRs bind further roles the same way:

- adapters name the properties they map onto by role, bound in the instance record to registry-provider properties or to the provider's own property type ([0004](../decisions/0004-identity-clusters-and-equivalence.md) §6, in [04](04-entities-and-identifiers.md) §4.6);
- a resolver names the property it looks up by role, such as `doi` (§3.1);
- the constraint vocabulary: `constraint`, `constraint-status`, `constraint-exception`, `constraint-scope`, `constraint-clarification`, and one role for each constraint type and each parameter (§2.1);
- `osm-tag`, `osm-tag-text` and `osm-key`, for OpenStreetMap keys and tags ([0036](../decisions/0036-openstreetmap-providers.md) §4, in [05](05-providers-and-ingest.md));
- GDELT's document and event properties, such as `document-url`, `published`, `theme`, `event-type` and `mentioned-in` ([0037](../decisions/0037-gdelt-provider.md) §3–4, in [05](05-providers-and-ingest.md));
- `subject-page` and `subject-thread`, the items that stand for a document page and a thread as values of Wikidata's *allowed entity types* constraint (Q52004125) (§5.3), and `thread-status`, the `string` property that carries a thread's projected status ([0038](../decisions/0038-page-metadata-and-categories.md) §9, in [14](14-discussions.md));
- `key-scheme`, the property that restricts which keys a property of a keyed data type takes: a `wikibase-notation` property's notation schemes, a `wikibase-remote` property's host, site and kind ([0048](../decisions/0048-notation.md) §4; [0110](../decisions/0110-remote-pages-and-revisions.md) A7, in [04](04-entities-and-identifiers.md) §3.9);
- `revision-of`, the `wikibase-remote` property that says which page a remote revision key belongs to ([0110](../decisions/0110-remote-pages-and-revisions.md) A4, in [04](04-entities-and-identifiers.md) §3.11);
- `instance-of` and `subclass-of`, the class statements a `class` badge is read from (`WDP31` and `WDP279` on an instance that mirrors Wikidata) ([0114](../decisions/0114-badges.md) §2, in §6.2);
- `inverse-property`, the property whose statements on a property declare its inverses (Wikidata's P1696); `subproperty-of`, the property that declares the wider property a property narrows (Wikidata's P1647); `transitive-class`, the item that is the class of transitive properties; and `inferred-from` and `inferred-from-statement`, the properties of the reference that names a projected statement's source entity (Wikidata's P3452) and source statement ([0116](../decisions/0116-inverse-properties.md) §1, §3, §9, §10, in §7);
- `formatter-url`, the property whose value on another property says where its external identifiers link to, with `$1` for the identifier (Wikidata's P1630; [0003](../decisions/0003-statement-ui.md) A28). `wbformatvalue` ([18](18-api.md) §2.3) and a statement's value cell link an `external-id` through it: by the first value of best rank that is an `http` or `https` URL, with the identifier percent-encoded. An identifier whose property has none is plain text. The properties the tenant binds are read before Wikidata's, and the first that gives a URL is the one used. The URL names a host, which may hold the `$1`, and has no space, quotation mark, angle or square bracket; the identifier is encoded as MediaWiki encodes, a space as `%20` and `/` and `:` kept, since an identifier may be a path. The site links an identifier wherever it shows a value: a main value, a qualifier, a reference, an old revision and a diff, by the property's formatter URL of today. It asks `GET /labels` for them ([18](18-api.md) §3.2), which answers in the public form, so an identifier of a property under a `read` restriction is plain text on the site to everyone, and linked by `wbformatvalue` for who may read the property.

### 1.3 Writing a binding

*Sources: [0003](../decisions/0003-statement-ui.md) A21, A29.*

A tenant's binding is the record `{"kind": "role", "name": …, "properties": […]}`, keyed `role:{name}` in the tenant's `config` partition and projected into `view.registry` like every other configuration record ([23](23-configuration-and-registry.md) §2.2). `properties` lists the property IDs bound to the role, in the order given. Writing it needs `ts-config`.

`triplespace role set <role> --property <id>…`, `role unset <role>` and `role show [<role>]` write and read it for a tenant. A write is validated first: a role's name is lowercase letters, digits and single hyphens, starting with a letter (`ts-role-invalid`); each property is one the tenant holds; and a property bound to `key-scheme` is a `string` property, since its values are schemes ([04](04-entities-and-identifiers.md) §3.9), and one bound to `formatter-url` a `string` or `url` property (`ts-role-property`). `unset` writes the record with no properties, which binds nothing.

What is built is the tenant's record and the readers that need it. The instance-scope record of §1, with the refusal of a tenant write that rebinds one of its roles, has no writer yet, and neither has a page in the site: until they do, a binding is made from the command line.

### 1.4 The role map in `siteinfo`

*Sources: [0003](../decisions/0003-statement-ui.md) A22; [0003](../decisions/0003-statement-ui.md) A28; [0004](../decisions/0004-identity-clusters-and-equivalence.md) A31.*

`meta=siteinfo&siprop=triplespace` reports the tenant's role map as `roles`: an object of role names, each with the list of property IDs that play it ([18](18-api.md) §2.2).

```json
"roles": {"time-point": ["P12", "WDP585"], "time-start": ["WDP580"], "key-scheme": ["P17"]}
```

- A role's list holds first the properties the tenant's `role` record binds (§1.3), in the record's order, whatever the role is for. One that a redirect of the tenant's retired is given as the property it stands for ([04](04-entities-and-identifiers.md) §4.10), for every reader of a role; `triplespace role show` prints the record as it is.
- For each role of the statement UI (§1.1), and for `formatter-url` (§1.2), it then holds Wikidata's property in its mirrored form, once for each registry provider that copies Wikidata's properties, so `WDP585` plays `time-point` without anyone binding it. A tenant's binding adds to these; it does not replace them.
- A role with no property is left out.

The site reads the role map from here and keeps no copy: shape detection ([19](19-site-ui.md) §4.3) takes the statement UI's roles from `roles` and passes over the others. Where an API reports none, as a stock Wikibase or an earlier Triplespace does, no property plays a role, and groups take the shapes that need none (Table, Chips, List). The field arrived with `api_version` 7. A private tenant does not report it to an outsider.

## 2. Property constraints

*Sources: [0031](../decisions/0031-property-constraints.md) §1; [0031](../decisions/0031-property-constraints.md) §2; [0031](../decisions/0031-property-constraints.md) §8; [0082](../decisions/0082-source-form-and-the-shared-view.md) §5.2; [0083](../decisions/0083-write-path-in-three-tiers.md) §3.*

Constraints are statements on a property entity, read by role; violations are derived facts that a consumer of composition computes, within its own lag, and that are never refused at write.

### 2.1 A constraint is a statement on a property, read by role

*Sources: [0031](../decisions/0031-property-constraints.md) §1.*

Constraints are statements on a property entity whose main property plays the role `constraint`, with the constraint type as the value and the constraint's parameters as qualifiers, exactly Wikidata's `P2302` model. Nothing new is stored to define one; a tenant that mirrors Wikidata has thousands the moment the mirror lands, and a tenant that does not writes them as statements on its own properties.

The vocabulary is bound by **roles** (§1), so that a tenant may use Wikidata's items and properties or its own:

| Role | Wikidata | Meaning |
|---|---|---|
| `constraint` | P2302 | The property that carries constraints |
| `constraint-status` | P2316, with Q21502408 mandatory, Q62026391 suggestion | Severity |
| `constraint-exception` | P2303 | Entities exempt from this constraint |
| `constraint-scope` | P4680, with main / qualifier / reference values | Which snaks the constraint checks |
| `constraint-clarification` | P6607 | Text shown with a violation |
| one role per constraint type | Q21502404 format, Q19474404 single value, Q21502410 distinct values, Q21510865 value type, Q21503250 type, Q21510855 inverse, Q21510862 symmetric, Q21503247 item requires statement, Q21510864 value requires statement, Q21510851 allowed qualifiers, Q21510856 required qualifier, Q21514353 allowed units, Q21510860 range, Q21510859 one of, Q52558054 none of, Q21510854 citation needed, Q52848401 integer, Q51723761 no bounds, Q53869507 property scope, Q64006792 label in language, Q54554025 Commons link, Q55819106 lexeme requires language, and the rest | The constraint type |
| one role per parameter | P2306 property, P2305 item of property constraint (also the allowed values), P2308 class, P2309 relation, P1793 format as a regular expression, P2313 maximum value, P2310 minimum value, P2312 maximum date, P2311 minimum date, P2307 allowed units, P4155 separator, P2304 group by, P2429 expected completeness | The parameter |

A role that a tenant has not bound is a constraint type it cannot check; the checker reports "unrecognised constraint" for it and moves on. **Constraint via SPARQL** (Q21502838) is not supported: nothing on the read path runs SPARQL ([0013](../decisions/0013-postgres-storage.md) §8, in [02](02-graphs-rdf-and-query.md) §4.1), and the type is unsupported in Wikidata's own checker too.

**Constraints on mirrored properties are read from the resolved view**, so a tenant may override or suppress a Wikidata constraint locally ([0002](../decisions/0002-source-graphs-and-mass-ingest.md) §7, in [05](05-providers-and-ingest.md)) and add its own, and the checker sees the result. The reference to a constraint's source is kept: a violation says whether the constraint came from Wikidata or from here.

### 2.2 Checking is a projection over the resolved view

*Sources: [0031](../decisions/0031-property-constraints.md) §2; [0083](../decisions/0083-write-path-in-three-tiers.md) §3.*

Violations are **derived facts**, not records. The **constraint projection** is a consumer of composition ([03](03-storage-caches-and-search.md)): it consumes "entity X, tenant T, composed to version N" events from its own queue, at its own rate and with its own lag, in nobody's transaction, checks every statement of the composed entity against the constraints on its properties, and writes the results to `view.constraint_violation` ([03](03-storage-caches-and-search.md) §4.4). It is a view-derived projection, rebuilt by a scan of the composed rows and never by a log replay, and it is never in the log, since a violation is a fact about the current data that the data's next change may remove. It is off during bootstrap and bulk modes ([05](05-providers-and-ingest.md) §3.7) until the operator turns it on.

**What it checks against.** The resolved view ([02](02-graphs-rdf-and-query.md) §1.5): fused statements, entity values compared by cluster ([04](04-entities-and-identifiers.md) §4.4, §4.7), normalized values ([04](04-entities-and-identifiers.md) §4.7, §3.1). So a *distinct values* check on DOIs compares casefolded keys, a *value type* check follows a value to its cluster's fused body, and a *single value* check counts fused statements, not source-graph duplicates.

**What it checks is `constraints.scope`**, a `site` setting with three values. **`local`**, the default, checks local-graph statements and the entities in the tenant's overlay: what the tenant has asserted or touched. **`overlay`** checks every statement of every entity in the tenant's overlay. **`all`** checks the mirrored data too, as Wikidata's own checker shows violations on the items it mirrors; it is a batch job with progress ([19](19-site-ui.md)), run when asked and never a step the projection takes on each event, since Wikidata's own checker is a days-long sampled job and this one would otherwise be run over 110 million entities on every sync.

**Constraint types by what they need:**

| Needs | Types | Read from |
|---|---|---|
| The statement alone | format, one of, none of, integer, no bounds, range, allowed units, allowed qualifiers, required qualifier, citation needed, property scope, single value, single best value | The resolved JSON |
| Other statements of the same entity | item requires statement, label in language, lexeme requires language | The resolved JSON |
| The value's entity | value type, value requires statement | One entity read |
| The entity's classes | type, value type (check `P31`/`P279` chains up to a depth set in `site` configuration) | The L0 class cache ([03](03-storage-caches-and-search.md) §9.2). A change to a class's `P279` does not invalidate stored results until the next composition of each subject; a *type* result can therefore be stale by the class cache's lifetime and the subject's composition lag |
| Every statement with the same value | distinct values | `view.identifier` for identifier-typed properties; `view.statement_assertion` and a value index otherwise |
| The value entity's statements back | inverse, symmetric | `view.entity_ref` and one entity read |

**Incremental and batch.** An entity's own statements are re-checked when the entity is composed, so a marker follows an interactive edit by the consumer's lag, milliseconds for one entity and honestly longer during a sync; the lag is shown on the consumer's own pages ([21](21-special-pages.md)). Types that depend on *other* entities (*inverse*, *symmetric*, *value requires statement*) are re-checked for the referring entity when it is next composed, not fanned out to referrers when the value changes, since nothing re-resolves referrers ([04](04-entities-and-identifiers.md) §4.4). A change to a constraint itself re-checks every statement using the property as a batch job with progress ([19](19-site-ui.md)), since that is a full scan of one property; a constraint-statement change on a mirrored property, which a sync can bring thousands of, enqueues such a batch rather than a scan in the consumer. Bootstrap ([05](05-providers-and-ingest.md) §3.8) leaves the projection off, and a Wikidata-scale instance that turns it on may run `all` for a chosen set of properties first.

**Exceptions and status** are applied as Wikidata applies them: an entity listed under `constraint-exception` produces no violation; a `suggestion` constraint produces a violation of severity `suggestion`, a `mandatory` one of severity `mandatory`, and the rest `normal`. **Nothing is refused.** A violation of any severity is a marker and a row, never an error on a write; the gate for writes is the edit filter, which does not read the graph, and the two are kept apart on purpose (§2.5).

### 2.3 Where violations appear

*Sources: [0031](../decisions/0031-property-constraints.md) §3.*

- **On the entity page**, a **constraint marker** beside a violating value: an icon by severity, whose popover names the constraint, its source (Wikidata or this instance), its clarification text, and the parameter that failed, with a link to the property's constraint statement. This is what WikibaseQualityConstraints shows, drawn with the components the statement UI already has ([19](19-site-ui.md)), and hidden when there are no violations.
- **On the property page**, a **Constraints** tab listing each constraint with its violation count and a link to the report.
- **`Special:ConstraintReport/{property}`** and **`Special:ConstraintReport/{type}`**: violations by property or by type, paged, filterable by severity and source graph, with the entity, the statement and the failing value on each row. The source-graph filter defaults to the local graph, as every report does ([21](21-special-pages.md)); widening it is live, since `view.constraint_violation` already covers the resolved view. This is where a community works through a class of problems.
- **`Special:ConstraintReport/{entity}`**: everything on one entity, which is also what `wbcheckconstraints` returns ([18](18-api.md)).

Violations are **not a feed** ([16](16-logs-feeds-and-notifications.md)): they are facts about the present, not events, and a reader who wants to know when a violation appeared reads the entity's history. A count of violations by property is published for the dashboard-style view above.

### 2.4 Tenants

*Sources: [0031](../decisions/0031-property-constraints.md) §4; [0082](../decisions/0082-source-form-and-the-shared-view.md) §5.2.*

Constraints and violations follow the overlay rule of [08](08-tenants-and-instances.md) §4.1 and [03](03-storage-caches-and-search.md) §7: violations on shared rows are computed once for the instance, under the **instance-scope role bindings** (§1), by the `all` batch job of §2.2 when the operator runs it, and shown to every tenant that reads the provider; a tenant's own `constraints.scope` governs its local and overlay rows. A tenant whose overlay changes an entity, or whose constraints differ from the shared ones because it overrides a mirrored constraint or binds a local property beside a mirrored one, has its own violation rows for that entity. The instance binding is what gives the shared check a vocabulary to compute with; a tenant does not rebind the constraint roles (§1), and on an instance whose record leaves them unbound nothing is checked on shared rows.

### 2.5 Constraints and edit filters

*Sources: [0031](../decisions/0031-property-constraints.md) §8; [0031](../decisions/0031-property-constraints.md) §2.*

Filters gate; constraints report. A filter ([09](09-security-and-moderation.md) §7) sees the change and the actor and refuses or tags a write in microseconds. A constraint sees the data and the graph around it and marks a statement after the fact. A tenant that wants a hard rule writes a filter; a tenant that wants to know where its data disagrees with its own norms writes a constraint. The two never read each other, and the edit filters' "bounded lookup in v1" question stays open on its own terms.

## 3. Resolver namespaces

*Sources: [0029](../decisions/0029-resolver-namespaces.md) §1; [0029](../decisions/0029-resolver-namespaces.md) §2.*

A resolver is a namespace whose titles are keys of a property bound to it by role. Its registry file and namespace numbers are [23](23-configuration-and-registry.md) §4.4; its API and UI are [18](18-api.md) and [19](19-site-ui.md).

### 3.1 A resolver is a namespace bound to a property

*Sources: [0029](../decisions/0029-resolver-namespaces.md) §1, A12; [0009](../decisions/0009-keyed-entity-types-and-domain.md) A20.*

A resolver is a registry entry, a `config` record of kind `resolver` in the tenant `config` ([23](23-configuration-and-registry.md) §2.2), with defaults in `docs/registry/resolvers.toml`. It records:

| Field | Meaning | DOI |
|---|---|---|
| **Namespace** | The MediaWiki namespace whose titles are keys, of kind `resolver` (§3.2) | `DOI` |
| **Binding** | A **role** (§1) naming the property, or `sitelink` (§3.5) | `doi`, bound on a Wikidata-mirroring tenant to `WDP356` and to any local DOI property |
| **Grammar** | Which strings are valid keys ([04](04-entities-and-identifiers.md) §3.1) | `10\.\d{4,9}/.+`, after the normalizer |
| **Normalizer** | How input becomes the canonical key, including the **case rule** | Strip a leading `https://doi.org/`, `http://dx.doi.org/` or `doi:`, and percent-decode what had such a prefix (a bare DOI is taken as written, so its `%` is part of it); **casefold** |
| **External IRI** | Where the key resolves outside the instance | `https://doi.org/{key}` |
| **Label** | For the disambiguation page and the identity line | "DOI" |

**The binding is a role, so the property may come from any provider.** A tenant binds the role to the properties it holds, exactly as it binds `time-point` for the statement UI. Where two bound properties are joined by `equivalent-property` ([04](04-entities-and-identifiers.md) §4.6) they are already one predicate in the resolved view; where they are not, the resolver reads both. The normalizer of a resolver **is** the normalizer of its property's values ([04](04-entities-and-identifiers.md) §4.7): registering a resolver for a role sets the normalizer for every property bound to it, so that the index and the lookup agree by construction. A property whose values a resolver normalizes with casefolding therefore compares its values case-insensitively everywhere, in statement fusion as in lookup, which is the right answer for a DOI and is why a resolver declares its case rule rather than leaving it to each property. Registering a resolver for a role whose properties already hold values, or changing a resolver's normalizer, is a normalizer change: it enqueues the per-property rebuild job that recomputes the stored keys, which carry the normalizer's version, and bumps the rendering version of the update stream ([04](04-entities-and-identifiers.md) §4.7); the lookup reads rows of the new version as the job writes them.

**Until a tenant binds roles of its own, a resolver binds Wikidata's property** for its role, named by the registry's `wikidata` field (`P356` for DOI), in the form an instance mirroring Wikidata holds it, `WDP356`, as the statement UI reads its roles ([0029](../decisions/0029-resolver-namespaces.md) A12). A bound property's values are compared by the resolver's key everywhere: `view.identifier` is keyed so, a match key's lookup reads it so, and statement fusion, the merge of an identical statement and an import's diff compare so, so a DOI written in either case is one value. The stored value is kept as its graph wrote it. Rows indexed before were re-keyed by a migration where they were bare ASCII DOIs, and any other takes its key when its entity is next composed.

**DOI is the first resolver, and is not a keyed type.** A DOI is a value an entity carries, not a subject to say things about, and a citation record stays an item with a DOI statement. The `doi:` prefix reserved for a keyed type is withdrawn. So `doi:10.1000/xyz` is a key to look up and no entity's ID: a write to it is refused, and the refusal names the page `DOI:10.1000/xyz` and `GET /resolve` (§3.3), which find the entity to edit ([0009](../decisions/0009-keyed-entity-types-and-domain.md) A20; [04](04-entities-and-identifiers.md) §2.1).

### 3.2 The `resolver` namespace kind

*Sources: [0029](../decisions/0029-resolver-namespaces.md) §2.*

`resolver` joins the namespace kinds of [10](10-pages-and-content-models.md), beside `pages`, `reserved` and `virtual`: entity view, document, composite and thread namespaces are `pages` namespaces told apart by content model, and `resolver` stays a kind of its own because a resolver namespace holds no pages and so has no model. It holds no records either: every title in it is a key, and viewing it performs the lookup of §3.3. Its paired talk namespace is `reserved` and empty, as `Thread talk` is ([14](14-discussions.md)). Its **title normalizer** is the resolver's normalizer, and `meta=siteinfo` reports its `case` as `case-sensitive` whatever the case rule, because the server normalizes. Subpages are not allowed; a `/` inside a DOI is part of the key, and the resolver's grammar, not the namespace, decides what a key may contain.

**Resolver names and keyed-type names share one namespace.** `doi` cannot be both a resolver and a keyed type, so `doi:10.1000/xyz` in an API parameter can mean only one thing ([04](04-entities-and-identifiers.md) §2.1). The registry refuses a resolver whose name is a keyed type's, and the reverse. Notation scheme names join the same namespace ([04](04-entities-and-identifiers.md) §3.8): `osm:amenity=cafe` typed into `/resolve` means the notation, as `doi:10.1000/x` means the DOI resolver. So do registry provider slugs, `wikidata:Q42` being an input form of `WDQ42`, and, on one tenant only, the names of that tenant's entity sources ([0078](../decisions/0078-entity-sources.md) §3, in [05](05-providers-and-ingest.md)). A source may not take a name the registry has; a registry name added later that a tenant's source already uses is shadowed on that tenant. An entity source's namespace is a `resolver` namespace whose lookup is [0078](../decisions/0078-entity-sources.md) §5's.

### 3.3 Resolution

*Sources: [0029](../decisions/0029-resolver-namespaces.md) §3, A12.*

Viewing `DOI:10.1000/xyz`, or calling `GET /resolve?q=doi:10.1000/xyz` ([18](18-api.md)), does the following:

1. **Normalize** the key with the resolver's normalizer and check it against the grammar. An invalid key is a page saying so.
2. **Look up** `(property, key)` in `view.identifier` ([03](03-storage-caches-and-search.md) §4.3) for every property bound to the role, in the viewer's tenant's resolved view, so that mirrored values count and deleted or hidden entities ([09](09-security-and-moderation.md) §6) do not.
3. **Decide:**

| Result | Response |
|---|---|
| Exactly one entity, holding exactly one value for the property | A **redirect** (HTTP 303) to the entity's page, `Item:Q5`, with the resolver named in the identity line ("Reached via DOI 10.1000/xyz") |
| No entity | A **disambiguation page** saying no entity carries the key, with the external link (`https://doi.org/…`) and, for editors, **Create an item with this DOI**, which opens `Special:NewItem` with `statement={property}:{key}` filled in ([21](21-special-pages.md)) |
| Several entities | A disambiguation page listing them with their labels and descriptions, in `Special:ItemDisambiguation`'s layout ([21](21-special-pages.md)), and a note that this may be a duplicate to merge ([04](04-entities-and-identifiers.md) §4.2) |
| One entity with several values for the property | A disambiguation page showing the entity and each of its values, since the key does not name the entity unambiguously |

The lookup never guesses: any case but the first shows a page. The site reads the title as the path gives it, underscores kept, since the resolver's grammar decides what a key holds; the no-entity page and the page for an invalid key answer `404`, as a missing page does, and *Create an item with this DOI* is offered to a signed-in reader, whom `Special:NewItem` admits ([0029](../decisions/0029-resolver-namespaces.md) A12). It is also cheap: one primary-key range read per bound property.

**Match keys.** A resolver's property is a natural candidate for a uniqueness constraint ([0002](../decisions/0002-source-graphs-and-mass-ingest.md) §8.5; `match_key` in [03](03-storage-caches-and-search.md) §4.3), and a tenant that adds one will see the "several entities" page only for values that predate the constraint. The two are kept separate: a match key refuses a duplicate at write; a resolver tolerates it at read and shows it.

### 3.4 Where resolvers appear

*Sources: [0029](../decisions/0029-resolver-namespaces.md) §4; [0003](../decisions/0003-statement-ui.md) A28.*

- **Titles and links.** `[[DOI:10.1000/xyz]]` in a document page or a post ([10](10-pages-and-content-models.md), [14](14-discussions.md)) links to the resolver page and renders, where the lookup is unique, with the target entity's label. A `page_link` row records the link with the resolver title as its target, since the target entity may change as data changes.
- **Search** ([19](19-site-ui.md)). Input that normalizes to a valid key of some resolver gets a "Go to" suggestion beside the keyed-type and ID suggestions the title resolver already offers ([04](04-entities-and-identifiers.md) §2.1), labelled with the resolver: "Go to the item with DOI 10.1000/xyz".
- **The entity page.** A statement whose property is bound to a resolver shows the external link (as the value cell does for an `external-id` whose property has a formatter URL, §1.2) and a **permalink** in the resolver form, `DOI:10.1000/xyz`, which is the citable address for "the item with this DOI, whatever its ID".
- **RDF.** Nothing. A resolver page has no document node and emits no triples; the DOI is already in the main graph as the value of its property, with Wikibase's normalized form (`wdtn:`) carrying the external IRI ([wikibase-compat.md §5.5](../api/wikibase-compat.md)).

### 3.5 A resolver bound to sitelinks

*Sources: [0029](../decisions/0029-resolver-namespaces.md) §5.*

A resolver's binding may be `sitelink` instead of a role. Its key is then a URL, normalized as §4.1 normalizes sitelinks, and the lookup reads `view.sitelink` by `url_key`. Two entities can hold one URL for a time, where a sync brought what upstream holds, and one of them has the page (§4.5), so the "several entities" case does not arise. This resolver is not built ([0029](../decisions/0029-resolver-namespaces.md) A12). `URL:https://en.wikipedia.org/wiki/Douglas_Adams` reaches the item linked to that page. This is what `Special:ItemByTitle` and `Special:GoToLinkedPage` do on Wikibase, and both are served as aliases of it. It ships as a default resolver in `resolvers.toml`.

## 4. Sitelinks

*Sources: [0026](../decisions/0026-sitelinks.md) §1; [0026](../decisions/0026-sitelinks.md) §2.*

The `view.sitelink` table is [03](03-storage-caches-and-search.md) §4.3; the RDF a sitelink emits, including the page node of a page paired with an item, is [02](02-graphs-rdf-and-query.md) §5.5; the API modules and UI are [18](18-api.md) and [19](19-site-ui.md).

### 4.1 A sitelink is a normalized URL, with badges

*Sources: [0026](../decisions/0026-sitelinks.md) §1; [0114](../decisions/0114-badges.md) §5.*

A sitelink has a **URL**, a set of **badges** (item IDs, as in Wikibase) and an optional **title** for display. The URL is normalized when it is written, and the normalized form is the link's identity:

1. parse as a WHATWG URL; reject anything that does not parse;
2. the scheme must be in the tenant's allowed set (`sitelinks.schemes` in `site` configuration; default `https` and `http`);
3. lowercase the scheme; normalize the host with the Domain normalizer ([04](04-entities-and-identifiers.md) §3.6), so it is a valid Domain key in A-label form; drop a default port;
4. normalize percent-encoding in the path, query and fragment (RFC 3986 §6.2.2: uppercase hex digits, decode unreserved characters, except a hex digit that would complete an escape with a stray `%` before it, so a second pass changes nothing); an empty path becomes `/`;
5. keep the query and the fragment. A fragment names a section, and a section is a legitimate target.

Nothing else is folded: `/Foo` and `/Foo/` are different URLs, as they are to the server that serves them.

**A link to the tenant's own pages is stored by the page's permanent address,** which holds its page ID and not its title (§4.6). The normalizer is the `url` data type's key in the normalizer table of [04](04-entities-and-identifiers.md) §4.7, and the `url` data type used by statements gets it too.

**Badges** are item IDs, stored as written and compared by cluster like any entity value ([04](04-entities-and-identifiers.md) §4.7). Which items may be badges are the `stored` badges of the badge registry and of the tenant's `badges.local` (§6.3), as `$wgWBRepoSettings['badgeItems']` lists them on a Wikibase. A local write that names any other item is refused with Wikibase's `not-badge`; a mirrored sitelink keeps the badges upstream gave it, and one that neither list names is drawn as a plain link to its item.

### 4.2 The host is the site ID; one link per host; one item per URL

*Sources: [0026](../decisions/0026-sitelinks.md) §2.*

**The site ID of a sitelink is its host**, in A-label form: `en.wikipedia.org`, `collections.example.museum`. This keeps both Wikibase invariants, with the host in place of the site:

- **An item has at most one sitelink per host.** Writing a second is a `sitelink-conflict`, as Wikibase reports it. An item that needs two pages on one host says so with statements, not sitelinks.
- **A normalized URL belongs to at most one item.** Writing it on a second item is the same error, naming the first. The check reads the resolved view, so a local write that collides with a mirrored link on another item is refused naming that item; how the resolved view decides between graphs that disagree is §4.5. An item the subject is the same thing as (its cluster's, or a `same-as` in the same edit) shares its pages and is no conflict; a deleted item holds no page; and an item the caller may not read holds its page all the same, and the refusal does not name it ([09](09-security-and-moderation.md) §5.3). Only links an edit adds or changes are checked, so an edit of something else is never refused for what a sync brought. The check is made before the write, not in its unit of work: two edits at the same moment can each give one page to an item, and the lookup then decides between them as §4.5 says ([0026](../decisions/0026-sitelinks.md) A11). What puts an earlier state of an item back asks the same: a rollback that would give the item a page another has now is refused, and the revert of a job lists such a record ([09](09-security-and-moderation.md) §6.7; [05](05-providers-and-ingest.md) §3.3; [0026](../decisions/0026-sitelinks.md) A14). A bulk job asks it of every operation, and of its own earlier lines too: a line that gives an item a page that is taken is rejected, and an atomic batch fails ([05](05-providers-and-ingest.md) §3.5; [0026](../decisions/0026-sitelinks.md) A15). An adoption is not asked: each of its revisions is what the source held, and the source kept one page to one item itself. Where an adopted link meets a mirror's, §4.5 decides.

A sitelink to another tenant's or instance's entity page is a plain sitelink, asserting nothing about identity, like a link to any page. An editor who means "this is Librarybase's Q6" writes `same-as` to `LBQ6` ([04](04-entities-and-identifiers.md) §4.3, [08](08-tenants-and-instances.md) §4.1); the two are different statements and the UI does not convert one into the other.

### 4.3 Site aliases

*Sources: [0026](../decisions/0026-sitelinks.md) §2; [0110](../decisions/0110-remote-pages-and-revisions.md) §5.*

**Site aliases keep Wikidata tooling working.** Tools and clients hard-code MediaWiki site IDs (`enwiki`, `dewikisource`, `commonswiki`) and pass titles, not URLs. A **site alias** maps a MediaWiki site ID to a host, an article path and a language, so that `enwiki` + `Douglas Adams` and `https://en.wikipedia.org/wiki/Douglas_Adams` are the same sitelink:

| Field | Example |
|---|---|
| Site ID | `enwiki` |
| Host | `en.wikipedia.org` |
| Article path | `/wiki/$1` |
| Language | `en` |

The defaults ship in `docs/registry/sites.toml` ([23](23-configuration-and-registry.md) §4.1), generated from Wikimedia's site matrix by `tools/sites_gen.py` and committed ([0110](../decisions/0110-remote-pages-and-revisions.md) §5). They are every public wiki the matrix lists, closed and fishbowl wikis included and private wikis left out, with the database name as site ID, the article path `/wiki/$1`, the site's language, and as group the project family (`wikipedia` for the matrix's `wiki`) or `special`. Refreshing them is running the script, reading the diff and committing it; nothing fetches the matrix while the instance runs. The same entries are the `wikimedia` host's site list, from which remote keys take their links ([04](04-entities-and-identifiers.md) §3.11). Where a host has an alias, the JSON `sitelinks` map is keyed by the alias's site ID and the entry carries the title in MediaWiki form; where it has none, the map is keyed by the host and `title` is the URL's path, query and fragment. Every entry carries `url`, as Wikibase's JSON already does. Input accepts either form everywhere. A record keeps the `url` only where the site and title do not give it back: another scheme than `https`, a port, or a page of an aliased host outside its article path ([0026](../decisions/0026-sitelinks.md) A12). A title given for an aliased site is stored as MediaWiki writes it, with spaces for underscores and its first letter upper-cased, except on a site whose titles are case-sensitive, which the Wiktionaries and the Lojban Wikipedia are and a tenant's alias can say its site is; the site itself is not asked, so a redirect there is not followed and a page that does not exist can be linked.

**A tenant adds aliases for other MediaWiki hosts** in the setting `sitelinks.aliases` ([23](23-configuration-and-registry.md) §3.2; [0026](../decisions/0026-sitelinks.md) A20), a list of sites changed on the settings page with `ts-config`:

| Field | Meaning |
|---|---|
| `id` | The site ID, of letters, digits, `_` and `-`, at most 32, so that it is never taken for a host |
| `host` | The host, as a Domain key |
| `path` | The article path, with `$1` for the title; `/wiki/$1` unless it is given |
| `language` | The language of its pages. Optional |
| `case` | `first-letter`, the default, or `case-sensitive`, as MediaWiki's `siteinfo` has it |

An entry that does not read is refused with `ts-invalid-setting`, and so is one that takes the site ID or the host of an alias in `sites.toml` or of another entry. Where a later `sites.toml` takes one that a tenant has, the registry's stands and the tenant's is passed over. A tenant registers a site alias for its own host too (§4.6).

**Nothing is stored under a tenant's own alias** ([0026](../decisions/0026-sitelinks.md) A21). A link named by one is stored by its host, with the path as its title, as a host with no alias is, and is put under the alias when the entity is read, in the step that applies the lists of §4.4. So an alias added later names the links there already, a mirror's included; one changed or removed leaves every link where it was; and no row is written for a change. What is read with the tenant's aliases, and what is not:

- **Everything that is asked and answered about an entity**: the sites and titles of the Action API, a bulk job's lines ([05](05-providers-and-ingest.md) §3.5), `Special:EntityData`, the entity's page, the RDF's titles and languages ([02](02-graphs-rdf-and-query.md) §5.5), the dumps and the update stream. An error names the site by the alias.
- **Not a source graph, a revision or a diff**, which say what is stored, and so name the host.
- **Not a remote key** ([04](04-entities-and-identifiers.md) §3.11), **nor the wiki an import fetches from** ([18](18-api.md) §2.3): these take the aliases of `sites.toml` alone, the second because the server itself sends the request, and a tenant's alias could point it at any host.

**An upstream's own name for a site** that no alias has comes with a mirror's link, and its URL says the host. Such a link is under the tenant's alias too, unless the entity has another link to that host, and then both are shown, the upstream's under its own name: the rule of §4.5 that a local link wins is applied to links of one site ID.

What a change of the aliases reaches is what a change of the tenant's own list of hosts reaches (§4.4).

### 4.4 Allow and deny lists

*Sources: [0026](../decisions/0026-sitelinks.md) §3.*

Which hosts an item may link to is policy in two layers, each kept as settings ([23](23-configuration-and-registry.md) §3.2, §3.3; [0026](../decisions/0026-sitelinks.md) A17):

| Scope | Setting | Meaning |
|---|---|---|
| **Instance** (farm) | `sitelinks.denied_hosts` | The hosts no wiki may link to. A spam blocklist. **A tenant cannot override it.** |
| **Tenant** | `sitelinks.mode` (`allow` or `deny`) and `sitelinks.hosts` | In `allow` mode every host not on the list is permitted, and the list is the tenant's blocklist. In `deny` mode no host that is not on the list is permitted, the tenant's own included, and the list is the tenant's allowlist. The default is `allow` with an empty list. |

The tenant's two are resolved as any setting is ([23](23-configuration-and-registry.md) §3.1), so an instance may give a default for them or lock them ([08](08-tenants-and-instances.md) §5.3). They are changed on the settings pages, with `ts-config` on the tenant and `ts-config` at the farm for the farm's ([09](09-security-and-moderation.md) §2.3), and each change is a record with who made it and when. An entry is a Domain key ([04](04-entities-and-identifiers.md) §3.1): lower case, `xn--` for a name outside ASCII, with no scheme, path or wildcard; anything else is refused with `ts-invalid-setting`.

**Matching is by Domain hierarchy.** An entry matches a host equal to it or beneath it, so `wikipedia.org` covers every language edition and `example.org` covers `www.example.org`. A link is permitted when the farm's list does not match its host and the tenant's mode and list permit it. Where both refuse a host, the farm's list is the one named.

**A write that adds or moves a link to a refused host is refused** with `ts-sitelink-denied`, whose `denied` names the site, the host, the title and the setting that refuses it. A bulk job's line is a reject with the same reason (§4.2). Only the links an edit changes are asked, so an item that has a refused link can still be edited. A rollback, the revert of a job, an adoption and a sync are not refused: what they bring is recorded and, where the host is refused, not shown.

**The lists are applied when an entity is read** ([0026](../decisions/0026-sitelinks.md) A18), and nothing stored changes with them. The log, the source graphs, the composed rows, `view.sitelink` and the shared cache hold every link; the last step of each read takes out those the lists refuse. So a farm's blocklist added after the fact removes spam from every tenant's pages, JSON and RDF from the next request, a mirrored link is not shown either, and a list made looser shows again what it hid. What is read through the lists, and what is not:

- **The resolved entity**, wherever it is served: the APIs, `Special:EntityData`, the entity's page, and the dumps. A lookup by site and title does not answer for a refused host, and `Special:SitelinkConflicts` (§4.5) leaves one out.
- **Not a source graph, a revision or a diff**, each of which says what was written, and not the RDF of a source graph (`graph/local`).
- **An edit starts from what the local graph holds**, its refused links included, so an edit of something else keeps them, and an editor can take one away by its site, or by clearing the item.

**What a change of a list reaches.** Each tenant whose lists changed has its L0 epoch moved, so that the `ETag`s readers keep are not current ([03](03-storage-caches-and-search.md) §12.2), and its tag queued for the proxies ([03](03-storage-caches-and-search.md) §9.6). Its update stream follows as [02](02-graphs-rdf-and-query.md) §6.2 says.

**Links the lists leave stranded** are on `Special:DeniedSitelinks` ([21](21-special-pages.md) §3.2): the tenant's own links to a host that is refused, for an editor to remove or reconsider. A mirror's are not listed, since no edit of the tenant's can remove them.

### 4.5 Reconciliation

*Sources: [0026](../decisions/0026-sitelinks.md) §4.*

The sitelink row of the reconciliation table ([0002](../decisions/0002-source-graphs-and-mass-ingest.md) §3, in [05](05-providers-and-ingest.md)) reads:

| What | Rule |
|---|---|
| Sitelinks | Union by normalized URL across graphs. Where two graphs give one host different URLs for the same entity, the local graph wins, then the provider order of [04](04-entities-and-identifiers.md) §4.4. Badges are the union of those the graphs that link the page give it. A local `override` may suppress or replace a mirrored sitelink ([0002](../decisions/0002-source-graphs-and-mass-ingest.md) §8.2) |

**A badge is of a page** ([0026](../decisions/0026-sitelinks.md) A23). Where the graphs link an entity to one page of a host, its link has the badges of them all, the local graph's first and then the others' in provider order. A graph whose link lost the host to another page gives none. Two badges whose items are one thing by their cluster are one, under the first graph's ID.

- **The local graph holds only the wiki's own badges.** An edit that leaves a mirror's badge on the link stores no copy of it, so it goes when the mirror takes it off. An edit that differs from what is shown by mirrored badges alone changes nothing and writes no record, as with an entity sent back as it was read before a sync.
- **A mirror's badge cannot be taken off here,** as its link cannot (A13). `wbsetsitelink` and the REST `PUT` refuse badges that leave one out, with `ts-foreign-sitelink`, whose `foreign` names the graph, the entity and the `badges`. `wbeditentity`, which is sent whole entities, leaves it where it is.
- **A badge of the wiki's own on a mirrored link makes the link the wiki's own.** It stays on that page if the mirror's link moves to another, as any local link does, until the local link is taken away.

**One URL across entities.** Where two entities hold one normalized URL in different graphs, a local link on one and a mirrored link on the other, the local link wins: a lookup by the page finds the local link's item, though `view.sitelink` holds both rows ([03](03-storage-caches-and-search.md) §4.3), the mirrored link is dropped from the resolved view, and `Special:SitelinkConflicts` lists it, beside the corrections of [0002](../decisions/0002-source-graphs-and-mass-ingest.md) §7 ([05](05-providers-and-ingest.md) §2.5; [21](21-special-pages.md) §3.2), so an editor can see what upstream says. Between two mirrored links the provider order decides. The sitelink projection never fails on such a conflict: a sync batch that brings a colliding link is applied, and the collision is resolved by the rule, not reported as an error of the batch. A local write that would collide with a mirrored link is refused at write naming the item (§4.2), so the rule only ever decides between what a sync brought and what a tenant already holds.

**What is dropped, and when it comes back** ([0026](../decisions/0026-sitelinks.md) A16):

- **The link is left out of what the entity shows, and out of nothing else.** Its JSON, its RDF and a write's reading of it are without it; its row of `view.sitelink` stays, so it is shown again when the winner lets the page go, is deleted, or becomes the same thing as the loser ([04](04-entities-and-identifiers.md) §4.4), whose members share their pages.
- **Two links of one mirror are both shown.** A sync brings the item a page moved to before the one it left, or after, and each link is what the mirror says of its item. The lookup gives the page to the item with the lower ID until the other lets go.
- **A tenant's own link drops a mirrored one on that tenant alone.** The tenant gets an overlay row for the mirrored entity ([03](03-storage-caches-and-search.md) §7), as it does for the target of a projected statement (§7.4), and every other tenant reads the shared row as it was.
- **An entity that not everyone may read drops no other's link.** A reader would learn of it from the link that is missing ([09](09-security-and-moderation.md) §5.3). The page is held all the same: a write that gives it to another item is refused (§4.2).
- **The others that hold the page are composed by the worker.** Composing an entity reads who else holds its pages, and when its own rows of `view.sitelink` change, each other entity that holds one of those URLs by another graph is queued, as a projected statement's target is (§7.5). Composing those changes no row, so the queue drains. Two entities given one page at the same moment in two transactions may each miss the other: the lookup is right, and the loser's link stays in what is kept of it until it is next composed. So with a shared cache ([03](03-storage-caches-and-search.md) §9.4) a tenant reads the shared entry, the link with it, from the sync that brought the link until the worker has given the tenant its overlay row ([0026](../decisions/0026-sitelinks.md) A19). A mirrored link to a page of the tenant's own (§4.6) has another URL than the tenant's link to it, so its change is asked about on the tenant whose host it is to ([0026](../decisions/0026-sitelinks.md) A25).

Mirrored sitelinks arrive as site IDs. The provider's adapter resolves them to URLs through the provider's own site table (Wikidata's `sites`, read once per sync) and writes URLs, so the mirror graph holds the same shape as the local graph and nothing downstream knows about site IDs.

### 4.6 Pages paired with items

*Sources: [0038](../decisions/0038-page-metadata-and-categories.md) §6; [0026](../decisions/0026-sitelinks.md) §1; [0026](../decisions/0026-sitelinks.md) §2.*

**A sitelink to the tenant's own host targets a page.** In the local graph it is stored as the page's **permanent address**, `{base}/page/{page ID}`, which is the page's node in RDF too ([02](02-graphs-rdf-and-query.md) §5.4), and never as its title ([0038](../decisions/0038-page-metadata-and-categories.md) A20). The address is a URL like any other, so the log, `view.sitelink` and the rules of §4.2 hold it as they hold every link. The URL and title in the canonical JSON are the page's current ones, put in when the entity is read, so **a move does not break the link** and no record is written when a page moves. What is served says the title; a source graph, a revision and a diff say the address, as what is stored.

**It is written as any sitelink is written,** by site and title or by URL (§4.3). On the tenant's host, a title is the title of a page here, and these URLs name one: the address itself, `/wiki/{title}`, `/w/index.php` with `title` or `curid`, and the article path of the tenant's own alias. A section named with the page is dropped: the link is to the page ([0038](../decisions/0038-page-metadata-and-categories.md) A21). A title that is a redirect to another page here is that page, so a page's former title still names it; an address is of the page itself, redirect or not.

**A link that can be to no page is refused** with `ts-sitelink-no-page`, as Wikibase refuses a link to a missing page: a title or an ID nothing has, a page that is deleted or that not everyone may read, a page that is no target, or a URL of the host that is no page's address. The words are the same whichever it is, so that a refusal tells nobody of a hidden page. A bulk job's line is a reject with the same reason.

**Targets** are document pages in any document namespace. Threads, talk pages and entities' pages cannot be sitelinked, and nor can a title whose primary is a page repository's page, which is refused with `ts-sitelink-foreign`, because a foreign page's ID changes when it is forked ([0052](../decisions/0052-page-repositories-and-title-inheritance.md) §6, in [13](13-mirrored-pages.md)). That last refusal waits for page repositories, which are not built.

**The tenant's own host is that of its registered base.** A tenant may be served at more than one host ([08](08-tenants-and-instances.md) §1.1, §6.1), and for the per-host rule of §4.2 all of them are to count as one; the others are not known to be its own until the records that name them are built, and a link to one is a URL like any other.

**The invariants of §4.2 give a one-to-one pairing.** An item has at most one link to the tenant's pages, and a page ID belongs to at most one item, as a URL does. So a paired page leads to one item and the item back to one page, with no disambiguation.

**The tenant's own site alias.** A tenant registers a site alias for its own host (§4.3) with a site ID of its choosing. Then `wbgetentities&sites={site ID}&titles=Douglas Adams`, `wbsetsitelink`, `Special:ItemByTitle` and the sitelink resolver (§3.5) all reach the item from the page's title. **The title becomes a way to reach the item**, with no new mechanism. With no alias, the host does as the site ID.

**Mirrored sitelinks to the tenant's host** are URLs in their mirror graph, and stay so. Such a URL is the same page as an address where its title is that page's, and the lookup, the check of a write and the rule of §4.5 that a local link wins each ask for both, as does the report of the links that lost. An entity sent back as it was read, with `wbeditentity`, leaves such a link the mirror's, whatever form of the title the mirror has and whether or not the page is here ([0026](../decisions/0026-sitelinks.md) A26). When the page moves, the mirrored links to its former title and to its new one are decided again by the worker. Badges are not merged between the two forms: the page shown is the local link's, with its own.

**A page's sitelink leaves the resolved view** while the page is deleted, as a link to a refused host is not shown (§4.4), and comes back when the deletion is retired. So does one whose page not everyone who reads the wiki may read, and for every reader, since an entity's answer is one for all of them. The record in the local graph is untouched, and an edit of something else keeps it.

**Links written before this was built** are stored by URL and stay so until the link is written again.

## 5. Pages that carry statements

*Sources: [0038](../decisions/0038-page-metadata-and-categories.md) §1; [0038](../decisions/0038-page-metadata-and-categories.md) §2.*

The `view.page_statements` table is [03](03-storage-caches-and-search.md) §4.7; the Page data tab is [19](19-site-ui.md); the REST routes are [18](18-api.md); the RDF of a page node is [02](02-graphs-rdf-and-query.md) §5.4.

### 5.1 Which pages, and their records

*Sources: [0038](../decisions/0038-page-metadata-and-categories.md) §1; [0096](../decisions/0096-adopting-any-mediawiki.md) §3.*

**Which pages.** Every document page (the `document` namespaces of [10](10-pages-and-content-models.md): main, `User`, `Project`, `Help` ([0096](../decisions/0096-adopting-any-mediawiki.md) §3) and `Category`), every thread and every board ([14](14-discussions.md)), whose statements describe the board, not its threads. Not talk pages, which are composite and have no records of their own, and not entity views, whose subjects are entities with statements of their own.

**Records.** A page's statements are written as change sets: payload type `scatter:v0/changeset`, appended to the tenant's `pages` partition and keyed by the page ID, beside the page's `page` or `thread` records. A change set on a page may add, change and remove statements. It may not carry aliases or sitelinks; a page has a title, and its sitelinks are held by items (§4.6). It may not carry labels or descriptions either, **except on File pages**, where the MediaInfo captions are `add`, `remove` and `override` of terms on the subject `M{page ID}`, the same operations a term on an entity takes ([0065](../decisions/0065-mediainfo-captions-and-commons.md) §1, in [12](12-files-and-media.md)). Like every record in `pages`, it takes a revision ID ([03](03-storage-caches-and-search.md) §2.3) and needs a base offset ([01](01-log-and-records.md) §7). So **a page has one history**, in which text revisions and statement revisions interleave in the order they were made; a file page's uploads are records in the same partition, keyed by the page ID, so file versions share that history too ([12](12-files-and-media.md)).

**Moderation follows the page.** Protection and deletion are ACLs on the page ([09](09-security-and-moderation.md) §4), and they cover its statements: a protected page's statements need the same right as its text, and a deleted page's statements leave every view with it. Erasure and hiding apply to statement records as to any record.

### 5.2 The subject is the page ID

*Sources: [0038](../decisions/0038-page-metadata-and-categories.md) §1.*

Statements use the same properties and data types as entity statements, local and mirrored. Where a subject has to be written as a string, in a statement ID or in a `view` column ([03](03-storage-caches-and-search.md) §4.7), it is the page ID in decimal: statement IDs take the Wikibase form of [04](04-entities-and-identifiers.md) §2.1 as `{page ID}$<UUID>`. A string of digits alone never parses as an entity ID ([04](04-entities-and-identifiers.md) §2.1), since every local, foreign and keyed ID starts with a letter, so the two kinds of subject cannot be confused.

**No entity ID, except on File pages.** Page statements have no `M`-style or other entity ID, are not returned by `wbgetentities`, and cannot be edited through the Wikibase Action API modules. They are served by REST routes ([18](18-api.md)). In `prop=revisions`, a statement revision appears as MediaWiki shows a revision that changed only a secondary slot: the main text is unchanged, and the summary describes the change. File pages are the exception ([04](04-entities-and-identifiers.md) §5.2, [12](12-files-and-media.md)): their statements have the MediaInfo ID `M{page ID}` and are read and written through `wbgetentities` and the Wikibase statement modules, as on Commons, because tools written for Structured Data on Commons expect that contract; they appear in the `mediainfo` slot (`wikibase-mediainfo`) in `prop=revisions`, and aliases and sitelinks on `M` IDs are refused with `not-supported` ([0065](../decisions/0065-mediainfo-captions-and-commons.md) §1).

### 5.3 Asserted and projected statements

*Sources: [0038](../decisions/0038-page-metadata-and-categories.md) §2; [0116](../decisions/0116-inverse-properties.md) §3.*

A page's resolved statements are the union of two kinds:

| Kind | Source | Editable |
|---|---|---|
| **Asserted** | Change sets in `pages` (§5.1) | Yes, in the Page data tab ([19](19-site-ui.md)) and the REST routes ([18](18-api.md)) |
| **Projected** | Category mappings ([10](10-pages-and-content-models.md)) and a thread's status ([14](14-discussions.md)) | No. Changing the source changes them |

**Projected statements are derived facts,** like constraint violations (§2.2): never records, removed when their source goes away, rebuilt with the view. The provenance response ([19](19-site-ui.md)) names their source, such as "from Category:Articles needing cleanup" or "set by Example in reply 1234", in a `derived` entry in place of a graph.

**Entities carry projected statements too** ([0116](../decisions/0116-inverse-properties.md) §3). Their source is a statement whose property has a declared inverse, is a subproperty or is transitive (§7), and what this section says of a projected statement holds for them: a derived fact, never a record, fused with an identical asserted statement, its source named in a `derived` entry.

**Identical statements fuse.** If an editor asserts a statement that a mapping also projects, the two are fused as statements from two graphs are ([04](04-entities-and-identifiers.md) §4.8), and the provenance lists both. Removing the category leaves the asserted statement. They are two independent claims, not one fact with two definitions, so nothing has to be reconciled.

**Constraints apply to pages.** The constraint projection checks page statements as it checks entity statements (§2.1). Wikidata's *allowed entity types* constraint (Q52004125) lists its allowed types as items; two roles, `subject-page` and `subject-thread`, name the items that stand for "document page" and "thread" (§1.2), so a tenant can mark a property as page-only or keep it off pages. Like every constraint, it reports and never refuses.

## 6. Badges

*Sources: [0114](../decisions/0114-badges.md) §1.*

A **badge** is a short mark drawn beside the thing it qualifies: a Wikipedia article's sitelink marked *featured article*, a statement that is the best value, a property its source has retired. Wikibase has badges only on sitelinks, as items an editor stores there. Triplespace keeps those as they are and adds badges that are computed when an entity is read, so that one kind of mark, with one look, covers all three.

### 6.1 A badge is an item

*Sources: [0114](../decisions/0114-badges.md) §1.*

**Every badge is an item,** as a Wikibase sitelink badge is. The item gives the badge its name and its tooltip: its label and description in the reader's language, read as any value's label is ([05](05-providers-and-ingest.md) §5.6), so a badge is translated wherever its item is. Until its label is known a badge shows its ID. The default badges name Wikidata items (§6.3), so an instance that draws them reads those items' terms like any other Wikidata value's.

The item says what the badge means; the badge registry (§6.3) says only what it marks, where it comes from and which icon it carries. Nothing about a badge is written into the entity it marks.

### 6.2 What a badge marks, and where it comes from

*Sources: [0114](../decisions/0114-badges.md) §2.*

A badge marks one of three things, and its **source** fixes which:

| Source | Marks | The badge is there when |
|---|---|---|
| `stored` | A sitelink | Its item is in the sitelink's `badges`, as in Wikibase. An editor writes it, or upstream did |
| `class` | An entity | The entity is an instance of the badge's class: an `instance-of` value that is the class, or a subclass of it through `subclass-of` values, to `entities.closure_depth` steps, over mirrored and local data |
| `rank` | A statement | The statement has the badge's rank. `preferred` is the "Best value" badge, drawn as [19](19-site-ui.md) §4.4 says |

- **A stored badge belongs to its sitelink.** *Featured article* marks one wiki's article about the item, not the item, so it is drawn on that link and never on the entity.
- **A computed badge is never stored.** `class` and `rank` badges are worked out when the entity is read, from what the resolved view holds ([02](02-graphs-rdf-and-query.md)). They are not in the entity's JSON, its records or its RDF, and they change as soon as the statements they rest on change. The API's entity JSON stays canonical Wikibase JSON, with stored badges only; the computed ones are reported beside it, for any client: `wbgetentities` gives them in `ts-badges` when `props` names it, and the page bundle in `badges`, for the entity, each property its statements use and each item they name as a value, at most 100 of these ([18](18-api.md) §2.3, §3.2).
- **`instance-of` and `subclass-of` are roles** (§1.2), bound in the instance record to `WDP31` and `WDP279` on an instance that mirrors Wikidata. A provider's adapter may write a class statement onto a mirrored entity with them, as the OpenStreetMap wiki's adapter marks the properties that wiki retires ([05](05-providers-and-ingest.md) §4.1). A tenant binds its own properties to the same roles to badge its own items.
- **A walk is bounded.** The `instance-of` and `subclass-of` roles are read in Wikidata's mirrored form (`WDP31`, `WDP279`) until the instance's role records are read, as the statement UI's roles are. One request reads each class once, and at most 200 class entities; past that it stops with what it found.
- **A class badge needs the class items.** The shallow mirror fetches the `subclass-of` chain above a class as it fetches any closure property's values ([05](05-providers-and-ingest.md) §5.3); the badge's own class is in the set from the start, so a badge never waits on a reader.

### 6.3 The badge registry and a tenant's own badges

*Sources: [0114](../decisions/0114-badges.md) §3.; [0115](../decisions/0115-publishing-the-shared-crates.md) §13*

**The badges an instance knows are listed in [`badges.toml`](../registry/badges.toml),** which `scatter-wikibase-fusion` embeds; the sitelink model in `scatter-wikibase-model` holds a written sitelink's badges, and they are checked against the registry ([0115](../decisions/0115-publishing-the-shared-crates.md) §13). Each entry names the badge's item, its source, its class for a `class` badge or its rank for a `rank` badge, an icon from Codex's icon set, its order where several badges stand together, and optionally an interface `message` whose text the badge shows in place of its item's label, with that message's `-tip` as its tooltip. The defaults are:

- **`stored`:** Wikidata's sitelink badges, the same set Wikidata accepts (*featured article* Q17437796, *good article* Q17437798, *recommended article*, *featured list*, *good list*, *featured portal*, the Wikisource proofreading states, *digital document*, and the two *sitelink to redirect* badges);
- **`class`:** *obsolete predicate* (Q142241643), the class of a property, key or attribute its source has deprecated or retired, of which Wikidata's *obsolete Wikidata property* (Q18644427) is a subclass. Its badge reads "deprecated" (`ts-badge-deprecated`);
- **`rank`:** *preferred rank* (Q71533031), the "Best value" badge (`ts-best-value`).

**A tenant adds badges of its own** in the `badges.local` setting, with the same fields as a registry entry: an item of its own or a mirrored one, and the class or the stored use it stands for. A tenant badge cannot take the item of a registry badge, and cannot add a `rank` badge, since only the three ranks exist. The stored badges a sitelink may carry are the registry's and the tenant's together (§4.1).

## 7. Statements projected between entities

*Sources: [0116](../decisions/0116-inverse-properties.md) §1, §9, §10.*

Three facts about properties let one asserted statement imply others, and Triplespace states what is implied, as **projected statements** (§5.3): a property's **inverses** (§7.1–7.6), the properties it is a **subproperty** of (§7.7), and its being **transitive** (§7.8). §7.9 says how the three combine.

Two properties are **inverses** when a statement with one implies a statement with the other in the opposite direction: if a work is *cited by wiki page* a page, that page *cites work* the work. Triplespace states the implied statement itself, as a **projected statement** (§5.3) on the entity the asserted one names, so that it is written once and read from either end.

### 7.1 An inverse is declared on the property, read by role

*Sources: [0116](../decisions/0116-inverse-properties.md) §1.*

**A pair of inverse properties is declared by a statement on either of them** whose main property plays the role `inverse-property` (§1) and whose value is the other property. This is Wikidata's *inverse property* (P1696), `WDP1696` on an instance that mirrors Wikidata; a tenant that does not mirror it binds a property of its own. Nothing new is stored to declare a pair, as nothing is to declare a constraint (§2.1).

- **One statement is enough.** Inverse is a symmetric relation, so a declaration on either property holds in both directions: with *cited by wiki page* declared the inverse of *cites work*, a statement with either projects a statement with the other. A declaration on both says the same thing twice.
- **A property may be its own inverse.** Declared the inverse of itself, a property is symmetric: *sibling* from one person to another projects *sibling* back.
- **A property may have several inverses.** Each projects its own statement.
- **Declarations are read from the tenant's resolved view,** so one on a mirrored property counts where the role is bound to the mirrored property, and a tenant may suppress it locally ([05](05-providers-and-ingest.md) §2.5).
- **The role is the switch.** Where `inverse-property` is unbound, nothing is projected. A deprecated declaration declares nothing.
- **Only statements are projected, not the declaration's absence checked.** Wikidata's *inverse* constraint (Q21510855) is a separate statement that reports a missing inverse (§2.2). The checker reads the resolved view, so a projected statement satisfies it.

### 7.2 Which statements project

*Sources: [0116](../decisions/0116-inverse-properties.md) §2, A6, A7, A8; [0126](../decisions/0126-every-store-says-how-erasure-and-hiding-reach-it.md) A49.*

A statement projects when all of these hold:

- **It is in one of the tenant's own graphs:** the local graph or a derived graph ([05](05-providers-and-ingest.md) §1.2). A statement only a mirror or an entity source asserts projects nothing, so mirroring Wikidata with the role bound does not project across the mirror.
- **Its subject is an entity or a part of one,** of any type: an item, a property, a keyed entity such as a remote page ([04](04-entities-and-identifiers.md) §3.11), a lexeme, a form or a sense. A statement on a document page or a thread (§5.1) projects nothing, since a page is not a value a statement can take.
- **Its main snak has an entity, a form or a sense as its value.** Qualifiers and reference snaks project nothing, and neither does *unknown value* or *no value*.
- **The inverse property can take the subject as a value:** its data type is the one that refers to the subject's entity type. *cites work*, a `wikibase-item` property, takes an item; were the subject a lexeme, nothing would be projected for that statement. A statement on a form projects through a `wikibase-form` property, and one on a sense through a `wikibase-sense` property.
- **It is asserted, or projected by the rules of §7.9.** Those rules are applied in a fixed order and once each, so a pair of inverses does not echo, and neither does a symmetric property.
- **Everyone who may read the target may read it.** A statement on a deleted or hidden entity, or under a `read` restriction ([09](09-security-and-moderation.md)), projects nothing: its value would otherwise be told to readers who may not see its subject. The test is made when the entity is composed, and an ACL that is written, changed or retired queues the composition of what it encloses: the entity itself, a set's members, or, for a namespace or a graph, every entity that projects a statement or uses a property with a rule (§7.5). **An ACL that restricts `read` also withdraws at once:** the transaction that applies it deletes the rows of `view.projected_statement` whose source it hides, so no read of a target falls between the restriction and the composition, whatever the queue's lag. No cache answers for the target either: each entity a row was withdrawn from, with the other members of its cluster, is bumped and tagged as the source is and leaves the update stream with it, or, for a namespace or a graph, the tenant's visibility epoch moves and its tag is queued ([03](03-storage-caches-and-search.md) §9.6; [0116](../decisions/0116-inverse-properties.md) A8; 0126 A49). An entity's own ACL is tested as composition tests it and takes that entity's rows; a set's takes its members' rows, and a namespace's or a graph's takes every row of the tenant, and composition writes back those that still project, so a statement the restriction does not concern is absent for the queue's lag. Each entity a row was projected onto is queued too, since its derived rows (its statements in search and the reports) hold the statement until it is composed: that much still follows by the lag ([0116](../decisions/0116-inverse-properties.md) A6). So a deletion withdraws what the entity projects when it is applied and a restoration brings it back. A restriction that expires changes what is visible with no record to queue from, and is queued by the sweep of [09](09-security-and-moderation.md) §9.7 ([0116](../decisions/0116-inverse-properties.md) A7). One thing is not yet tested: a restriction on one statement or on a property; there the projection follows when the entity is next composed.

**The target may be any entity the statement names,** local, keyed or mirrored. A projected statement on a mirrored entity is the tenant's own and is seen only on that tenant (§7.4). A keyed entity is **present** ([04](04-entities-and-identifiers.md) §3.3) once it carries one, so `Remote:wikimedia:enwiki-p84699472` lists the works its page is said to cite although nothing was ever asserted about the page itself. Such an entity has no record and so no page ID and no row of `view.entity`: its projected statements are read from `view.projected_statement` when it is served, in `wbgetentities`, the page bundle and the provenance response, and it is in search, RDF and the reports only once a graph holds it. On a tenant that serves the page's site, where a synced page's statements are its remote entity's ([13](13-mirrored-pages.md) §1.7), they are in the page's Page data tab.

### 7.3 The projected statement

*Sources: [0116](../decisions/0116-inverse-properties.md) §3.*

For a statement *S* on entity *X* with property *P* and value *Y*, and each inverse *P′* of *P*, the projection states *P′* on *Y* with value *X*:

| Part | The projected statement's |
|---|---|
| Subject | *Y*, the ID *S*'s value wrote, in source form ([04](04-entities-and-identifiers.md) §4.4). Where *Y* is a form or a sense, the statement is on that part, in its lexeme's body |
| Main snak | *P′*, with *X* as an entity value of *P′*'s data type |
| Qualifiers | *S*'s, unchanged and in *S*'s order |
| References | *S*'s, unchanged, and one more that says where the statement came from (below) |
| Rank | *S*'s. A deprecated statement projects a deprecated one, with its `deprecation-reason` qualifier like any other |
| ID | `{Y}$` and a name-based UUID of *S*'s ID and *P′*, following [0002](../decisions/0002-source-graphs-and-mass-ingest.md) §8.4. It is the same after every rebuild and for as long as *S* keeps its ID |

**The added reference names the source entity and the source statement.** It has two snaks. The first's property plays the role `inferred-from` (§1; Wikidata's *inferred from*, P3452) and its value is *X*. A role may bind several properties (§1.1): the first whose data type takes *X* is used, so a tenant whose sources are both items and remote pages binds one property of each type. The second's property plays the role `inferred-from-statement`, a `string` or `external-id` property of the tenant's own, since Wikidata has none, and its value is *S*'s ID, so a consumer that reads only the JSON or the RDF can find the statement and not just the entity. A snak whose role is unbound, or has no property of a fitting type, is left out; with neither, no reference is added and the statement is projected all the same. The provenance response names the source either way (§7.6).

**It is a derived fact, like every projected statement** (§5.3): never a record, gone when *S* is removed, loses its entity value, changes its property or stops meeting §7.2, and rebuilt with the view. A change to *S*'s qualifiers, references or rank changes it in place, under the same ID.

### 7.4 Resolution, fusion and corrections

*Sources: [0116](../decisions/0116-inverse-properties.md) §4.*

**Projected statements are a contribution to the target's resolved view** ([05](05-providers-and-ingest.md) §1.4), the tenant's own and the last: after the local graph, and after the mirrors and entity sources too, so that an entity is never served from it and a statement a mirror also asserts keeps the mirror's ID:

- **Statements and references are unioned** with every other contribution's.
- **An identical asserted statement fuses with it** ([04](04-entities-and-identifiers.md) §4.8): same main snak, same qualifiers. The fused statement has the references of both, the added one included; its rank is the local graph's where the local graph asserts it; and it takes the asserted statement's ID where the local graph asserts it. Asserting the inverse by hand is therefore never refused and never a duplicate, and removing the asserted statement leaves the projected one. They are two independent claims, as an asserted and a mapped page statement are (§5.3).
- **A statement asserted with other qualifiers stays beside it,** as any two statements with different qualifiers do.
- **Both ends asserted is a fused pair.** Where *X* asserts *P* of *Y* and *Y* asserts *P′* of *X*, each end carries one fused statement, asserted there and projected from the other.

**A projected statement is corrected like a mirrored one** ([05](05-providers-and-ingest.md) §2.5): a local rank override or a suppression on the target, which holds across rebuilds because the ID is stable, and is reported as redundant when the source statement goes. Its value, qualifiers and references are changed at its source; a write to them is refused (§7.6).

**In a cluster** ([04](04-entities-and-identifiers.md) §4.4), a statement projected onto one member is in the cluster's fused body like any other member's statement. The value *X* stays as written, and is shown by its cluster's canonical ID on the way out, as every entity value is.

**The shared view never carries one.** The shared row of a mirrored entity is composed from shared graphs under the instance's policy ([03](03-storage-caches-and-search.md) §7); a projected statement comes from a tenant's graph under the tenant's role bindings, so the tenant gets an overlay row for the target, as it does for a derivation's subject.

### 7.5 Recomposing the target

*Sources: [0116](../decisions/0116-inverse-properties.md) §5.*

**The source's composition writes what it projects; the target's composition reads it.** When an entity of the tenant is composed, the composer works out the statements its own graphs project and replaces the entity's rows of `view.projected_statement` ([03](03-storage-caches-and-search.md) §4.4), each holding one projected statement whole, keyed by its target. It then queues the composition of every target whose rows it added, removed or changed, as tier-2 work in the composition worker ([03](03-storage-caches-and-search.md) §6.2), coalesced by entity. Composing a target reads its rows by one index probe and reads no source entity.

- **This is the one place a referrer's change recomposes what it refers to.** It is bounded by the statements of declared inverse pairs in the tenant's own graphs, never by what refers to an entity: a cluster change still recomposes no referrer ([04](04-entities-and-identifiers.md) §4.4), and `view.entity_ref` is still not needed for correctness.
- **An editor sees the source at once and the target after the worker.** The written entity is composed in the write's response; its targets follow by the composition worker's lag, which is milliseconds for one edit and is reported as lag during a bulk load. In a bulk load, the entities of a block that neither project a statement, carry a projected one nor are properties are composed set-based with the rest of the block, the rules read once for the block; an entity that does project is composed record by record, and its targets by the worker, each once however many sources queued it ([`performance.md`](../testing/performance.md) §13).
- **A change to a declaration is a batch job with progress,** as a change to a constraint is (§2.2): adding, removing, deprecating or suppressing an `inverse-property` statement, or rebinding the role, recomposes every entity of the tenant's own graphs that uses either property. The batch is the composition queue and its progress the queue's lag: `view.projection_rule` ([03](03-storage-caches-and-search.md) §4.4) holds the rules last applied, the composer compares it with the declarations whenever a property of the tenant is composed or removed or the role's binding changes, and it queues the entities that use a property whose rules differ. Rebinding `inferred-from` or `inferred-from-statement` queues every entity that projects a statement, since each added reference changes. A declaration on a property only the shared view holds is read when the rules are next compared, and until then reaches a statement when its entity is next composed.
- **A cycle cannot form.** Composing a target writes the rows that follow from the statements *it* asserts, which do not include what was projected onto it (§7.9), so the queue drains.

### 7.6 Output and the API

*Sources: [0116](../decisions/0116-inverse-properties.md) §7.*

**A projected statement is output as an asserted one is.** It is in the target's Wikibase JSON, with its references, the added one among them, and in the main graph in Wikibase's statement shape, with truthy triples from its rank ([02](02-graphs-rdf-and-query.md) §4.2); the SPARQL Update stream, search and the constraint checker read it with the rest of the resolved view. A Wikibase client reads it unchanged, and reads where it came from in the reference.

**The provenance response says it is projected.** `GET /entity/{id}/provenance` ([18](18-api.md) §3.2) gives a projected statement a `derived` entry in place of a graph, as a page's has (§5.3), naming the kind (`inverse`, `subproperty` or `transitive`), the source entity, the source statement's ID and its property, and for a `transitive` one the chain it follows. For a fused statement the entry stands beside the graphs that assert it. `derived` is a list, `{kind, entity, statement, property}` each, since two source statements may project the same statement.

**Writes go to the source.** A write to a projected statement's value, qualifiers or references, and its removal, are refused with `ts-derived-statement` ([18](18-api.md) §2.5), which names the source statement; a rank override and a suppression are accepted, as corrections (§7.4). Where the statement is fused with an asserted one, a write is a write to the asserted one. The refusal is the Action API's, where a Wikibase client writes: its error carries `derived`, the entry the provenance response gives the statement, and a change of rank alone, by `wbsetclaim` or `wbeditentity`, is written as the rank override. On a keyed entity no graph holds, an edit that echoes a projected statement unchanged writes nothing for it, so a client that reads the entity and writes it back asserts no copy; a change of its rank is refused there, since the entity has no record for a correction to stand in.

### 7.7 Subproperties

*Sources: [0116](../decisions/0116-inverse-properties.md) §9.*

**A statement with a property is also a statement with each property it is a subproperty of.** A property is declared a subproperty by a statement on it whose main property plays the role `subproperty-of` (§1; Wikidata's *subproperty of*, P1647, `WDP1647` where Wikidata is mirrored) and whose value is the wider property. With *cited by wiki page* a subproperty of *cited by*, a work cited by a wiki page is cited by it.

- **The projected statement is on the same entity.** It has the wider property, and the asserted statement's value, qualifiers, references and rank, and one added reference (§7.3) whose `inferred-from-statement` snak names the asserted statement; the `inferred-from` snak is left out, since the source is the entity itself. Its ID is a name-based UUID of the asserted statement's ID and the wider property.
- **Any value projects,** not only an entity: a string, a time or a quantity is as true of the wider property. *Unknown value* and *no value* project too.
- **The two properties have the same data type,** or nothing is projected.
- **Chains are followed** to `entities.closure_depth` steps ([05](05-providers-and-ingest.md) §5.3): a subproperty of a subproperty projects onto both wider properties.
- **Which statements, and how they fuse, are §7.2's and §7.4's rules:** the tenant's own graphs, entity subjects and their parts, readable sources; an asserted statement with the wider property and the same value and qualifiers fuses.
- **Nothing is recomposed for it.** The statement is on the entity being composed, so the composer adds it in the same pass. A change to a `subproperty-of` statement is a batch job, as a change to an inverse is (§7.5).

### 7.8 Transitive properties

*Sources: [0116](../decisions/0116-inverse-properties.md) §10.*

**Where a property is transitive, a chain of statements with it implies the statement from its first entity to its last.** A property is transitive when it is an instance (the role `instance-of`, §6.2) of the class the role `transitive-class` names (§1), which on an instance that mirrors Wikidata is Wikidata's class of transitive properties. A property with a transitive inverse is transitive, since the inverse of a transitive relation is one.

**The links are the direct statements of §7.9:** statements with the property that the tenant's own graphs assert, or that an inverse or a subproperty projects from one. A link chains only if its rank is not deprecated and it has no qualifiers: a qualified statement says something narrower than the bare relation, and two links' qualifiers cannot be combined into one statement's.

For a chain from *X* through one or more entities to *Z*, the projection states the property on *X* with value *Z*:

| Part | The projected statement's |
|---|---|
| Subject, main snak | *X*; the transitive property, with *Z* as its value |
| Qualifiers | None |
| References | One, the added reference alone: an `inferred-from` snak for each entity the chain passes through, in order, and an `inferred-from-statement` snak for each link (§7.3) |
| Rank | Normal |
| ID | `{X}$` and a name-based UUID of the property and *Z*, so it is the same whichever chain supports it |

- **Chains are followed to `entities.closure_depth` links,** six by default. Past that the relation is left to a query ([17](17-federation-and-publication.md)).
- **One statement per pair, from the shortest chain;** among equally short ones, the one whose first link's statement ID sorts first. A longer chain to the same *Z* adds nothing.
- **No statement is projected from an entity to itself,** so a loop of links projects each pair once and stops.
- **An asserted statement from *X* to *Z* fuses with it** (§7.4) where it too has no qualifiers.
- **The links are an index of their own.** `view.projection_link` ([03](03-storage-caches-and-search.md) §4.4) holds each link of a transitive property by both ends. Composing *X* walks it forward from *X*; when composing an entity changes its links, the entities that reach it are found by walking it backward, to the same depth, and queued for composition (§7.5). This is the second case, with inverses, in which one entity's change recomposes another, and it is bounded by the depth and by the tenant's own statements of transitive properties.

### 7.9 How the three combine

*Sources: [0116](../decisions/0116-inverse-properties.md) §11.*

The rules are applied in three passes, each once, in this order:

1. **Properties.** From each statement the tenant's own graphs assert: its subproperty statements (§7.7), its inverse statements (§7.3), and the same again from each of those, until no new property and direction is reached. The set of properties is finite, so this ends. The asserted statements and these are the **direct** statements.
2. **Chains.** From the direct statements of each transitive property: the transitive statements (§7.8).
3. **Properties again.** From each transitive statement: its subproperty and inverse statements, as in pass 1. These chain no further.

So with *part of* transitive and *has part* its inverse, "A part of B" and "B part of C" give "A part of C", and "C has part A" on *C*; and nothing projected in pass 3 is fed back into pass 2. Every projected statement therefore follows from asserted statements by a bounded path, and the provenance response gives it (§7.6): the kind of the last rule applied and the statement it was applied to.

**All of it is written by the composition of the entity the asserted statement is on** (§7.5): its rows of `view.projected_statement` and `view.projection_link`, whichever entity each row is about.
