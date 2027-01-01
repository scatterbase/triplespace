# 0003. Statement UI

- **Status:** Proposed
- **Date:** 2026-09-25
- **Updated:** 2027-01-01 (A29)
- **Author:** James Hare / Claude Opus
- **Uses:** [0000](0000-init.md), [0001](0001-revision-metadata-rdf.md), [0002](0002-source-graphs-and-mass-ingest.md), [MediaWiki API contract](../api/mediawiki-compat.md), [Wikibase data model and ontology contract](../api/wikibase-compat.md)

## Context

Wikibase's entity page draws every statement the same way:

- the main value;
- its qualifiers underneath, one key–value row each;
- a references disclosure;
- a rank control beside it.

This fits Triplespace badly in three ways.

1. **Rank is always drawn, and it rarely matters.** Every statement shows a three-state rank control. Most statement groups hold only normal-rank statements, so the control carries no information. The words "preferred" and "deprecated" mean nothing to a passer-by. What rank *does* does matter: it picks the value that queries return, and it keeps a wrong value on record without presenting it as true.
2. **Tabular data is drawn as a stack.** Many statement groups are tables in disguise, because every value carries the same qualifier keys. Examples:
   - population by point in time;
   - heads of government by start and end time;
   - ionic radius by charge number and coordination number.

   The stacked layout repeats every qualifier label and every reference on every value. Five ionic-radius values that cite the same ISBN take about 1,100 px at 1×.
3. **The UI assumes one page.** A Wikibase item is one MediaWiki page, and its UI assumes everything fits on that page. Under [0000](0000-init.md) and [0002](0002-source-graphs-and-mass-ingest.md), an item is a resolved view over several source graphs. It can link out to further views, such as the full set of values for one property, or a single graph's statements on their own. It also has to show where its statements come from.

Triplespace does not come with MediaWiki's editing UI ([0000](0000-init.md), Consequences), so it needs its own. The design exploration is on the [statement UI canvas](https://claude.ai/artifact/69M2T2HYrkafzearFUoJ4X). This ADR records the rules that UI follows.

## Decision

### 1. Principles

*Current text: [19](../architecture/19-site-ui.md) §1.1, §4.1.*

### 2. The UI reads canonical Wikibase JSON

*Current text: [19](../architecture/19-site-ui.md) §1.4, §4.2.*

### 3. Shape detection

*Current text: [19](../architecture/19-site-ui.md) §4.3.*

### 4. Rank

*Current text: [19](../architecture/19-site-ui.md) §4.4.*

### 5. Shared qualifiers and references

*Current text: [19](../architecture/19-site-ui.md) §4.5.*

### 6. Provenance

*Current text: [19](../architecture/19-site-ui.md) §4.6.*

### 7. Semantic roles

*Current text: [06](../architecture/06-statements-and-properties.md) §1.1, §1.2.*

### 8. Editing

*Current text: [19](../architecture/19-site-ui.md) §4.7.*

### 9. Components

*Current text: [19](../architecture/19-site-ui.md) §4.8.*

### 10. Prototype against Wikidata first

*Current text: [19](../architecture/19-site-ui.md) §5.8.*

## Consequences

- **The frontend is decoupled from the backend.** It can be built, tested and demonstrated before Triplespace serves any data, and it also works on a stock Wikibase.
- **One property can look different on different items.** Consistency within an item is traded for fit to the data. The view switch and shape pins make up for it.
- **Rank is harder to find at first glance.** Power users used to the always-visible control have to open the value menu instead. The API and exports are unchanged.
- **Hoisting only catches identical references.** Two references that differ only in, say, their retrieved date have different hashes, so they are numbered separately. Near-duplicates may need their own rule later.
- ~~**The provenance response is new API surface.** Once published, it becomes a compatibility commitment, just as the `scatter.wiki` vocabulary did in [0001](0001-revision-metadata-rdf.md).~~ *Holds; the vocabulary it compares with is now `scatter:` under `https://scatter.red/terms/v0/` (0001 A2).*
- **The thresholds are heuristics.** Changing them after release changes how existing items are laid out. They should be settled by the audit before release.
- **The UI has to branch on the backend's capabilities.** Corrections and retention exist only on Triplespace. Against a stock Wikibase, those controls are hidden, not disabled.
- **Folding and repeat-suppression must stay accessible.** Hidden cells and folded values must remain in the accessibility tree, or screen-reader users lose data that sighted users can still see.

## Open questions

- **Q1. Thresholds.** *Settled by A10.*
- **Q2. Where shape pins live.** *Settled by [0027](0027-preferences-and-portability.md) §5.*
- **Q3. The provenance response's form.** *Settled by [0012](0012-api-requirements.md) §5.*
- **Q4. Several preferred values in Series and Timeline.** It is not settled whether the headline shows all of them or only the most recent.
- **Q5. Mixed units in one column,** such as km² and mi². The options are converting to a single unit or adding a unit column.
- **Q6. Overlapping intervals in Timeline,** such as co-holders of an office or disputed periods. The options are stacked lanes or marked rows.
- **Q7. Foreign values in cells.** It is not settled whether a cell holding an OpenAlex entity on a Wikidata-mirrored item shows its provider code inline or only on hover.

## References

- [Statement UI design canvas](https://claude.ai/artifact/69M2T2HYrkafzearFUoJ4X) (private until shared)
- [Wikidata: Help:Ranking](https://www.wikidata.org/wiki/Help:Ranking)
- [Wikidata: Help:Property constraints portal](https://www.wikidata.org/wiki/Help:Property_constraints_portal)

## Amendment log

### A1. Fused statements and linked properties

- **Date:** 2026-09-25
- **Source:** 0004 §6, §8
- **Change:** extends §6, §7
- **Summary:** The provenance response lists every member statement of a fused statement and its graph. Adapters name their local targets by role. A role map may name either of two properties linked by `equivalent-property`.

### A2. Where shape pins live

- **Date:** 2026-09-27
- **Source:** 0027 §5
- **Change:** extends §3
- **Summary:** A viewer's pin is the `shapes.pins` preference; a tenant-wide pin is a `view-pin` config record. This settled Q2.

### A3. Resolvers bound by role

- **Date:** 2026-09-27
- **Source:** 0029 §1
- **Change:** extends §7
- **Summary:** A resolver namespace is bound to a property by a role, such as `doi`, or to sitelinks.

### A4. Constraints

- **Date:** 2026-09-27
- **Source:** 0031 §1, §3, §6
- **Change:** extends §6, §7; amends §9
- **Summary:** The constraint vocabulary is bound by roles. A violating value carries a constraint marker in its value cell, drawn only where there is a violation. The provenance response gains a `constraints` list per statement, so the statement UI needs one request. The constraints-as-hints rule of §7 stands.

Replaced text: §9 of this ADR.

### A5. OpenStreetMap roles

- **Date:** 2026-09-28
- **Source:** 0036 §4
- **Change:** extends §7
- **Summary:** `osm-tag`, `osm-tag-text` and `osm-key` are registered with the other roles; the OpenStreetMap adapter's key map names properties by role.

### A6. GDELT roles

- **Date:** 2026-09-28
- **Source:** 0037 §3–4
- **Change:** extends §7
- **Summary:** GDELT documents and events carry their statements by role: `document-url`, `published`, `source-domain`, `theme`, `location`, the tone roles, `event-type`, `event-date`, `event-actor`, `mentioned-in` and the rest.

### A7. Page and thread roles

- **Date:** 2026-09-29
- **Source:** 0038 §2, §9
- **Change:** extends §2, §7
- **Summary:** Three roles are added. `subject-page` and `subject-thread` name the items that stand for a document page and a thread as values of Wikidata's *allowed entity types* constraint (Q52004125). `thread-status` names the `string` property that carries a thread's projected status. The statement UI also serves page statements, with the page as subject, in the Page data tab of 0010 §2.

### A8. The notation-scheme role

- **Date:** 2026-10-01
- **Source:** 0048 §4
- **Change:** extends §7
- **Summary:** A new role, `notation-scheme`, names the `string` property whose values restrict which schemes a `wikibase-notation` property accepts. A value in another scheme is refused on the write path.

### A9. Converted to the 0050 format

- **Date:** 2026-10-01
- **Source:** 0050 §13
- **Change:** consolidates §2–9
- **Summary:** A1–A8 were folded into the Decision, the open questions were numbered, and the consequence that named the `scatter.wiki` vocabulary was struck. No decision changed. Before this, A7 was a blockquote under §7, and the other entries were recorded only in this ADR's header or in other ADRs. The file before conversion is commit `0b26a3a`.

### A10. The thresholds kept; the series-ordinal role

- **Date:** 2026-10-04
- **Source:** Direct: James, 2026-10-04, on the shape audit ([docs/audits/0003-shapes-2026-10-04.md](../audits/0003-shapes-2026-10-04.md))
- **Change:** extends §3, §7
- **Summary:** "Keep the thresholds. A series ordinal role is a good idea." The audit ran `scatter-wikibase-shape` over 50,000 Wikidata items drawn at random. Every coverage threshold of §3 fell in a low-density region, and the minimum sizes were the levers that moved the most groups, so all the values stay as written. 92% of Tables had one column, mostly scholarly author lists ordered by P1545. A new role, `series-ordinal`, makes such a Table a numbered list. Numeric strings in a column compare as numbers. This settles Q1.

### A11. The "About this page" panel on the entity page

- **Date:** 2026-10-09
- **Source:** Direct: James, design discussion of 2026-10-09
- **Change:** extends §6
- **Summary:** The entity page has the "About this page" panel of 0010 §4 beside its "Where this comes from" panel; the scope count (0060 §8) and the proposal count (0067 §7) sit in the "About this page" panel. 0010 §4 is extended the same way. (PENDING F16)

### A12. The prototype is `triplespace-ui`

- **Date:** 2026-10-09
- **Source:** Direct: James, design discussion of 2026-10-09
- **Change:** supersedes §10
- **Summary:** The prototype is `triplespace-ui` with `scatter-wasm`, server-rendered Rust (0034 §3, §13), built and tested against live Wikidata as §10 says; the fixture list and the audit step stay. The closing paragraph goes: the prototype does not live in `ui/`, and there is no "later Rust implementation" distinct from it. 0010 §13 is superseded the same way. (PENDING F17)

Replaced text: §10 of this ADR.

### A13. Current text relocated to the architecture chapters

- **Date:** 2026-10-09
- **Source:** 0050 §14
- **Change:** relocates §1–§10

### A14. The `role` kind has an instance-scope record

- **Date:** 2026-10-09
- **Source:** 0082 §5.2
- **Change:** amends §7
- **Summary:** A role binding is no longer only tenant configuration: the `role` config kind has an instance-scope record beside the tenant records. The chapter folds this at 06 §1 and §1.2, whose provenance is §7 here; 0082's table did not list this ADR, and was extended. The ledger's G21 (prefixed `unit`, `globe` and `calendarmodel`) is folded under 0004 §7, not here. Chapter text: 06 §1, §1.2. (REVIEW G1, G26)

Replaced text: 06 §1, §1.2.

### A15. The UI asks for the local form and fetches labels by cluster

- **Date:** 2026-10-09
- **Source:** 0082 §3, §6
- **Change:** extends §2
- **Summary:** Every request the UI makes carries `prefer=local`, so a value whose cluster has an exact local match is shown and linked as `Q9` rather than `WDQ5`, and an ID with no local match is shown as stored; the stored graph is never rewritten, and a reader who follows a link in either form reaches the same entity. The chapter folds this at 19 §4.2, whose provenance is §2 here; 0082's table was extended. Chapter text: 19 §4.2. (REVIEW G5, G7)

### A16. Replacing a mirrored value is suppress-and-add; conflicts are against the local graph

- **Date:** 2026-10-09
- **Source:** 0084 §3, §5
- **Change:** amends §8
- **Summary:** Correcting a mirrored value's rank or a mirrored term writes a local-graph `override`; replacing a mirrored value is refused by the API with `ts-foreign-statement`, and the editor never shows the refusal: editing the value of a statement whose source chip is a mirror's opens as **Replace here**, one action that suppresses the mirrored statement and adds the local one in one change set, with the new statement's GUID, the row keeping its place with a "Corrected here" chip, and **Propose upstream** beside it. Each save's `baserevid` is the entity's newest local revision; a mirror advancing since the edit began is never a conflict, and if the local graph has changed the pending rows are applied to the current data as the API patches around a stale base (`wikibase-conflict-patched`), with only the clashing cells marked. The chapter folds this at 19 §4.7, whose provenance is §8 here; 0084's table was extended. (REVIEW G16, G17)

Replaced text: 19 §4.7.

### A17. References are a tab's endnotes; the upstream revision is linked

- **Date:** 2026-10-27
- **Source:** Direct: James, design discussion of 2026-10-27
- **Change:** amends §5, §9; extends §6
- **Summary:** James asked that references be deduplicated and presented at the bottom as endnotes, to reduce duplication. Each distinct reference that a tab's statement groups cite, a deprecated value's included, is numbered once in the order it first appears down the tab and listed under **References** at the foot of the tab (Statements and Identifiers each have their own), with the groups that cite it; a row's markers link to those entries. A group's footer keeps "Cited by all N values", with the shared reference's marker, and the count of values without a source; it no longer lists references. A group rendered alone carries the numbers its tab gives it, and the editor swaps in the whole tab after a save. He also asked that the upstream revision named in "Where this comes from" link to that revision: the provenance response gives `upstream_url`, the provider's `index.php?oldid=` page, where the provider is a MediaWiki that publishes revision IDs (0012 A80). The chapter folds this at 19 §4.5, §4.6 and §4.8, whose provenance is §5, §6 and §9 here.

Replaced text: 19 §4.5, §4.8.

### A18. The `revision-of` role

- **Date:** 2026-11-16
- **Source:** Direct: James, design discussion of 2026-11-16
- **Change:** extends §7
- **Summary:** `revision-of` names the `wikibase-remote` property that says which page a remote revision key belongs to (0110 A4). Chapter text: 06 §1.2.

### A19. The "Best value" badge is one of the badges

- **Date:** 2026-11-22
- **Source:** 0114 §4
- **Change:** amends §4, §9
- **Summary:** The "Best value" badge is the `rank` badge of *preferred rank* (Q71533031), drawn by the one badge component every badge uses, with its tooltip from that item's description where the reader's language has one. The component table's "Best value badge" row becomes "Badge". Chapter text: 19 §1.6, §4.4, §4.8.

Replaced text: 19 §4.4, §4.8.

### A20. The `key-scheme` role replaces `notation-scheme`

- **Date:** 2026-11-29
- **Source:** Direct: James, design discussion of 2026-11-29
- **Change:** amends §7
- **Summary:** `key-scheme` names the `string` property whose values restrict which keys a property of a keyed data type accepts: a `wikibase-notation` property's schemes, as `notation-scheme` did, and a `wikibase-remote` property's host, site and kind (0110 A7; 0048 A6). Chapter text: 06 §1.2.

Replaced text: 06 §1.2.

### A21. A tenant's role record, written from the command line

- **Date:** 2026-11-30
- **Source:** Direct: Claude, while building key-scheme enforcement, 2026-11-30; unconfirmed
- **Change:** extends §7
- **Summary:** A tenant's binding is the `config` record `{"kind": "role", "name", "properties"}`, keyed `role:{name}`, written with `ts-config` by `triplespace role set`, `unset` and `show`, and validated: the role's name (`ts-role-invalid`), each property being the tenant's, and a `key-scheme` property being a `string` one (`ts-role-property`). §7 said that a role is bound and never how; this is the smallest writer that lets the `key-scheme` check read a binding. The instance-scope record, the refusal of a tenant write that rebinds an instance role, and a page in the site are not built. Chapter text: 06 §1.3.

### A22. The role map is reported in `siteinfo`

- **Date:** 2026-12-04
- **Source:** Direct: Claude, while building the role map in `siteinfo` (SCA-406), 2026-12-04; unconfirmed
- **Change:** extends §7
- **Summary:** `meta=siteinfo&siprop=triplespace` reports the role map as `roles`, an object of role names with the properties that play each: the properties the tenant's `role` record binds, in its order, then, for the six roles of the statement UI, Wikidata's property in the mirrored form of each registry provider that copies Wikidata's properties. The site reads it there and keeps no copy; before this the site computed the mirrored forms itself and could not see a tenant's binding, so a local property never played a role. Three calls: every bound role is reported, not only the statement UI's, since the record is public configuration and other clients need the others; the mirrored defaults are added by the API under the tenant's own bindings, which cannot remove them, until the instance-scope record of §7 exists to hold them; and a site talking to an API that reports no `roles` has none, with no fallback to the copy it used to keep. `api_version` rises to 7. Chapter text: 06 §1.4.

### A23. The full view is `?property=` on the entity's address, and the rest of a large group stays folded on the page

- **Date:** 2026-12-04
- **Source:** Direct: Claude, while building "Open full view" (SCA-406), 2026-12-04; unconfirmed
- **Change:** amends §3
- **Summary:** A large group shows its first 10 values, then keeps the rest folded under "Show N more values" as it was built, and "Open full view" follows. §3 had the link in place of the rest; the fold is kept because the group editor and links to a statement's anchor read the values from the page, and removing it is a separate decision. The full view is `?property={P}` on the entity's own address: every statement of the group as a row, the deprecated last, with a column for the value and for every qualifier any statement has, a Rank column where ranks differ, and the page's own endnotes. `limit` (50, at most 500) and `offset` page it; `sort` (`value` or a qualifier's property) with `dir=desc` sorts it, entities by label and an empty cell last; `filter` keeps rows whose value or qualifiers contain the text. It is rendered by the site from the entity it already fetches, works without JavaScript, and is read-only. Not built: sorting or filtering by reference, charts (0034 Q4), and a full view served by a query of its own for a group too large to fetch whole. Chapter text: 19 §4.3.

Replaced text: 19 §4.3.

### A24. The group editor keeps a Table's shape as a grid, predicts the row "Add value" adds, takes pasted rows, and asks a deprecated value for its reason in place

- **Date:** 2026-12-04
- **Source:** Direct: Claude, while building the group editor's shapes, paste rows and deprecation reasons (SCA-407), 2026-12-04; unconfirmed
- **Change:** extends §4; amends §8
- **Summary:** The group editor edits a Table as a grid whose columns are the ones the page draws, read from `data-columns` on the group's region so that the column rule stays in one place; the rest of a value (other qualifiers, sources, reason) opens under its row behind "More", and every other shape is still edited as a list. "Add value" predicts the row in every shape: a cell per column, the first carried over from the row above, a `series-ordinal` column counting on instead, and the shared reference behind a checked "Same source as the other values"; the shared reference is defined as the one every value not deprecated cites, with two or more such values, and an untouched predicted row is not saved. "Paste rows" builds each cell's value in the site, because the API has no `wbparsevalue` (§8 had named it): 19 §4.7 lists the cell format per data type, an entity cell being an ID or a label exactly one entity has, and a paste with any unreadable cell adds nothing and names each by row and column. In the group editor, "Add a qualifier column" and a rank change save with the group's one `wbeditentity`, not `wbsetqualifier` or `wbsetclaim`, which remain the writes of the per-value actions. A deprecated value is asked for its reason in place when its rank is set, not in a dialog before; the reason is optional, is written with the first property bound to `deprecation-reason` that the wiki holds, is never a grid column, and is not asked for where no property is bound. The role map reaches the editor in the page's edit data. Not built here and still as §8 and 0084 §3 have them: correcting or replacing a mirrored value, because no API yet says which statements a mirror owns, and the per-value menu actions.

Replaced text: 19 §4.7.

### A25. The group editor corrects or replaces a value another source owns, and says which under the row

- **Date:** 2026-12-05
- **Source:** Direct: Claude, while building the editing of mirrored entities (SCA-407), 2026-12-05; unconfirmed
- **Change:** extends §8
- **Summary:** A mirrored entity's page has the same edit buttons as a local one, and the group editor treats a statement that only mirror or entity-source graphs assert as the source's: it reads the graphs per statement from the provenance route when it opens, and names the source under the row. Replace here is not a separate action: it is what saving does when anything but the rank of such a value was changed, sent as a `remove` of the statement's ID and a statement without one in the group's one `wbeditentity`; a change to the rank alone keeps the ID, so the API writes a correction, and a removal hides the value here. The line under the row says which of these saving will do, and changes as the reader edits, so that the reader is told before saving and never meets the API's refusal; a refusal that still comes, because the value became a source's after the editor opened, is shown as a conflict with Reload. A mirrored term is corrected in the term editor by adding the wiki's own. Left for later, and said so in 19 §4.7: the replacement keeping the replaced row's place with its "Corrected here" chip, which needs something that ties the new statement to the one it replaced; Propose upstream; and removing a source's own term. The edit data block gains `sources`, the name of each mirror graph.

Replaced text: 19 §4.7.

### A26. A value's menu is put on the page by its script and holds the two rank items

- **Date:** 2026-12-05
- **Source:** Direct: Claude, while building the value menu's rank actions (SCA-407), 2026-12-05; unconfirmed
- **Change:** extends §4, §9
- **Summary:** Each value of a group the reader may edit gets a menu button from the page's script, placed in the element the server draws the statement in, so the server's markup and its snapshots do not change and a page without script offers nothing; the menu itself is made when the button is first used, from the statement as the API then has it. It holds "Make this the best value" (or "Also a best value") and "Mark as deprecated…" only: a value is not offered the rank it already has, and undoing either is left to the group editor. "Mark as deprecated…" opens a dialog whose reason is optional, as A24 made it in the group editor. Each save is one `wbsetclaim`; on a value another source owns, a reason makes it a replacement (A25), sent as one `wbeditentity`, and the dialog says so. The menu is the site's own `menu` of `menuitem`s, because Codex's menu button gives its items the `option` role inside a `menu`, which axe rejects. Not built: the menu's other items, Edit, Copy statement ID and History of this value. Text added to 19 §4.4 and §4.8.

### A27. Discuss this value, and the Discussion marker

- **Date:** 2026-12-13
- **Source:** 0120 §4
- **Change:** extends §9
- **Summary:** The value menu gains **Discuss this value**, which starts a thread anchored to the statement, and a thirteenth component, the Discussion marker, a pill beside a value, group, term or sitelink row counting the threads anchored there and opening them in place. Nothing is drawn where there is no anchored thread. Chapter text: 19 §4.8.

### A28. A role names the property that holds a formatter URL

- **Date:** 2026-12-31
- **Source:** Direct: James, design discussion of 2026-12-31, that there is such a role; its name, its default and how a value is chosen, drafted by Claude and confirmed by James, 2026-12-31
- **Change:** extends §7
- **Summary:** The role `formatter-url` names the property whose value on another property says where its external identifiers link to. An instance that mirrors Wikidata has `WDP1630` play it with nothing bound, as the statement UI's roles have theirs. `wbformatvalue` and the value cell read it, so that an external identifier is a link in both, which it is in neither today. Chapter text: 06 §1.2, §1.4, §3.4.

Replaced text: 06 §3.4, which said that the value cell already linked by formatter URLs.

### A29. What building links of external identifiers settled

- **Date:** 2027-01-01
- **Source:** Direct: Claude, while building links of external identifiers (SCA-271), 2027-01-01; unconfirmed
- **Change:** extends §7
- **Summary:** An identifier is linked wherever the site shows a value, qualifiers, references, old revisions and diffs among them, and not in the value cell alone. Where the tenant binds properties to `formatter-url`, they are read before `WDP1630`, so a wiki can give its own URL for a mirrored property. Only a `string` or `url` property can be bound, since a binding to any other would do nothing and say nothing. The identifier is encoded as Wikidata's own links encode it, which keeps `/`. An old revision links by the formatter URL of today, as it names properties by their labels of today. A site in front of a stock Wikibase links none, since that says nothing of roles. Chapter text: 06 §1.2, §1.3, §3.4; 19 §4.8.

Replaced text: 06 §1.2 and §3.4, which said that this was not built.
