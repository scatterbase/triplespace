# 0090. Converting talk pages comment by comment

- **Status:** Proposed
- **Date:** 2026-10-20
- **Updated:** 2026-12-09 (A15)
- **Author:** James Hare / Claude Opus
- **Uses:** [0007](0007-actor-identity.md), [0015](0015-record-format-and-partition-registry.md), [0035](0035-adopting-a-wikibase.md), [0049](0049-boards.md), [0053](0053-mirrored-pages.md), [0085](0085-settings-and-preferences.md), [MediaWiki API contract](../api/mediawiki-compat.md)

## Context

[0054](0054-forking-a-mirrored-page.md) §5 converts a wikitext talk page into threads section by section. Each level-two section becomes one thread, created `archived`, whose opening post is the whole section as wikitext. The text above the first heading becomes a pinned, open thread. Every post is attributed to the person who started the job. The same conversion serves **Fork the talk page**, **Stop following** ([0069](0069-synchronized-talk-pages.md) §7) and `Special:Import` ([0008](0008-namespaces-and-document-pages.md) §9). Two questions were left open: whether imported posts could carry their signers' names (0054 Q4), and how an adopted wiki's talk pages would come across ([0008](0008-namespaces-and-document-pages.md) A41 deferred them).

A section-sized post keeps everything that was said, but it is not a discussion. Nobody can reply to one comment, the tree that indentation drew is lost, and everyone who took part is credited to whoever ran the import. The research of 2026-10-20 (`claude/talk-page-conversion.md` in the project notes) asked how far a comment-level conversion can get with simple rules, against nine English Wikipedia pages chosen for range, and one user talk page with its full history. The pages were Wikipedia:Reference desk/Science, Wikipedia:Administrators' noticeboard/Incidents, Talk:Barack Obama/Archive 1 and Archive 84, Wikipedia:Requests for adminship/Vermont, Talk:Jesus/Archive 1 and Archive 139, Talk:Gdańsk/Vote and User talk:Jimbo Wales/Archive 256; the history was User talk:Harej's 4,677 revisions from 2004 to 2026. `tools/talk_dumps.py` fetched them, with DiscussionTools' own parse of each revision as the reference.

**DiscussionTools.** The extension parses a rendered page into headings and comments. A comment ends at a signature, a user link followed by a timestamp in the wiki's current date format. Its level comes from indentation, and it gets a name and an ID derived from its author, its timestamp and its parent. It does not recognise older date formats, so it finds no comments on Talk:Gdańsk/Vote (2005, `18 Feb 2005` and `Feb 18, 2005`) and one on Talk:Jesus/Archive 1 (2002–03, mostly undated signatures). It merges unsigned text into the next signed comment, which on Talk:Barack Obama/Archive 1 credits Shakam's comments to HailFire.

**A simple splitter.** A prototype of about 150 lines of Python works on the wikitext with the rules of §2:
- **Comments:** of the 2,177 comments DiscussionTools finds on the nine pages, it finds 2,176.
- **Parents:** it agrees on the parent for 2,059 of the 2,111 that can be compared (97.5%). Most of the rest are cases that are ambiguous in the text itself, where a comment's first line and its signature line are indented differently, or DiscussionTools' own structural quirks.
- **Old pages:** with the older date formats and undated signatures it finds 894 comments on Talk:Gdańsk/Vote, 86 on Talk:Jesus/Archive 1 and 124 on Talk:Barack Obama/Archive 1, against DiscussionTools' 0, 1 and 86.
- **False positives:** the undated rule adds none on the seven modern pages.
- **Markup across comments:** six wrapper template pairs and two tables enclosed more than one comment among 3,195 comments.

**History.** A line-level blame over User talk:Harej's history ran in about eight seconds. Of the 3,132 signatures that first appear in some revision:
- 85.8% were added by the signer's own account.
- 8.9% were added by an account with another name. These are mostly renames and alternate accounts: 73 by `Messedrocker`, the page owner's former name. The rest are comments moved from elsewhere.
- 4.8% were delivered by bots and signed by the sender.
- 13 were added by SineBot signing for someone else.
- 98.8% of self-signed comments carry the same minute as their revision.
- 5.0% of comments had their signature line changed later by their signer.

Neither source is enough alone. A signature name looked up in today's user table gets usurped names wrong, since `Drecker` in 2006 is not today's `Drecker`. History credits a moved comment to whoever moved it. Archives are created by bots copying text, so the edits that wrote an archive's comments are in the parent talk page's history. Seeding stores text only for the last 100 revisions ([0054](0054-forking-a-mirrored-page.md) A5), so an attribution pass cannot rely on stored history.

### Direction

James's direction, from the design discussion of 2026-10-20:

- **"While getting as close to full coverage of wiki talk page foibles is ideal, it should not come at the expense of making sure that the most common scenarios are covered well."** LiquidThreads and Flow are not a focus.
- **"One post per comment is right. Fall back to whole-section post when having trouble parsing the page, or whole-page post for truly unsalvageable cases."**
- **"Your solution for headings sounds reasonable. Good solution for attribution as well."**
- **"I feel like signature date formats should be part of a universal registry rather than per-wiki, since the same formats will exist on multiple wikis."**
- **"I think your finding that you can stream the data from RevisionChest and use it without persisting everything is correct, allowing us to preserve attribution."**
- **"Since the 100 revision limit is arbitrary, I propose making it possible to waive and include every revision, for projects intending to operate at that scale. It's a sensible default to prevent surprise blow-ups but at some point I will want to aim for completion."** And: "I like 'all' as an explicit indicator."
- **"DiscussionTools comment IDs are worth preserving."**
- **"Testing against DiscussionTools is certainly encouraged."**

## Decision

### 1. One post per comment (amends 0054 §5; settles 0054 Q4)

*Current text: [13](../architecture/13-mirrored-pages.md) §5.12.*

### 2. Finding comments (amends 0054 §5)

*Current text: [13](../architecture/13-mirrored-pages.md) §5.12.*

### 3. Headings, and wrappers that close a discussion (amends 0054 §5; extends 0019 §4)

*Current text: [13](../architecture/13-mirrored-pages.md) §5.14; [14](../architecture/14-discussions.md) §1.5, §1.6, §2.1, §2.4.*

### 4. When the split fails: the section, then the page (amends 0054 §5)

*Current text: [13](../architecture/13-mirrored-pages.md) §5.15.*

### 5. Signature conventions: a universal registry

*Current text: [13](../architecture/13-mirrored-pages.md) §5.16; [23](../architecture/23-configuration-and-registry.md) §4.7.*

### 6. Attribution (amends 0054 §5; uses 0007 §5)

*Current text: [13](../architecture/13-mirrored-pages.md) §5.13.*

### 7. Attribution reads history; it does not store it (amends 0054 §3, §5)

*Current text: [13](../architecture/13-mirrored-pages.md) §3.4, §5.13.*

### 8. The record (amends 0019 §4; extends 0054 §5)

*Current text: [13](../architecture/13-mirrored-pages.md) §5.13; [14](../architecture/14-discussions.md) §1.5.*

### 9. DiscussionTools names and IDs (extends 0047 §9; extends 0013 §5)

*Current text: [03](../architecture/03-storage-caches-and-search.md) §4.8; [13](../architecture/13-mirrored-pages.md) §5.17; [21](../architecture/21-special-pages.md) §6.1, §8.*

### 10. Where the conversion runs (amends 0008 §9; amends 0069 §7; uses 0035)

*Current text: [10](../architecture/10-pages-and-content-models.md) §6; [13](../architecture/13-mirrored-pages.md) §5.11, §5.12.*

### 11. `all`: waiving the history limits (amends 0054 §3)

*Current text: [13](../architecture/13-mirrored-pages.md) §3.4; [23](../architecture/23-configuration-and-registry.md) §3.2.*

### 12. Crates (amends 0005 §2; amends 0054 §12)

*Current text: [22](../architecture/22-crates-and-stack.md) §2.1.*

### 13. Testing

*Current text: [22](../architecture/22-crates-and-stack.md) §4.9.*

## Alternatives considered

- **Keep one post per section** (0054 §5 as it stood). Rejected by James's direction; it stays as the fallback (§4).
- **Use DiscussionTools' parse as the splitter.** Rejected:
  - It recognises only the current date format.
  - It merges unsigned text.
  - It is unavailable for dumps, for adoption and for wikis without the extension.
  - It cannot attribute.

  It is kept as the source of IDs where available (§9) and as the test oracle (§13).
- **Signatures only.** Rejected: renames and usurped names are attributed wrongly, and unsigned text not at all.
- **History only.** Rejected: moved comments and delivered messages go to the mover and the bot.
- **Store the history the attribution reads.** Rejected: it is the cost A5 removed, and attribution needs only the result.
- **Per-wiki signature formats.** Rejected by James's direction: the formats are shared, and what is per-wiki comes from siteinfo.
- **Drop wrapper templates.** Rejected: the closing statement and the box are part of what a closed discussion was. They are lifted instead (§3).
- **Split partial wrappers into a container post with replies.** Rejected: the enclosed comments would change parents. The section falls back instead.

## Consequences

- **Imported discussions are discussions.** Each comment can be read, linked, watched and replied to on its own. The tree indentation drew is kept, and the posts are attributed to the people who wrote them.
- **Old pages convert better than DiscussionTools reads them,** because the registry knows the older formats and undated signatures.
- **No section is worse off than 0054 §5 left it.** A section the splitter cannot handle becomes the post it would have been.
- **Adopting a wiki brings its talk pages,** so Librarybase's are no longer left behind.
- **Inbound links survive.** `#c-…` anchors and `Special:GoToComment` resolve to the imported posts.
- **Converting a talk page reads its whole history once.** Through the API that is about one request per 50 revisions, unless a RevisionChest store or a dump is at hand. The log stores no more than seeding decides.
- **`all` makes complete histories a setting,** not a code change.
- **Other languages need registry entries** before their old signatures are recognised. Modern ones need only a month-name table.

## Open questions

- **Q1. Later edits as `edit` records.** In the research, 5.0% of comments had their signature line changed later by their author. Whether the conversion should append those versions as `edit` records on the post, rather than importing the latest text only.
- **Q2. Closures as statuses.** *Settled by A1.*
- **Q3. Temporary accounts.** How `~2025-…` temporary accounts are named as foreign actors.
- **Q4. Plain-text signatures.** `--MichaelTinkler` and similar, with no link, are found only through history today; whether the registry should recognise them where an account of that name exists.
- **Q5. Archive titles.** Whether `Talk:X/Archive 5` should resolve on a converted talk page to the threads imported from it, so that `Talk:X/Archive 5#c-…` links keep working, not only the talk page's own.
- **Q6. Fixtures.** *Settled by A2.*
- **Q7. Converting again.** How a talk page converted by an older splitter is re-converted when the splitter improves, without duplicating threads.

## References

- [Extension:DiscussionTools](https://www.mediawiki.org/wiki/Extension:DiscussionTools); its source, `includes/CommentParser.php` (`computeName`, `computeId`, `truncateForId`, `buildThreads`), `includes/ThreadItem/CommentItemTrait.php` (`getTimestampString`) and `sql/discussiontools_persistent.json`, as of 2026-10-20
- [API:Discussiontoolspageinfo](https://www.mediawiki.org/wiki/Extension:DiscussionTools/API) and `Special:GoToComment`
- [Help:Signatures](https://en.wikipedia.org/wiki/Help:Signatures), [Template:Unsigned](https://en.wikipedia.org/wiki/Template:Unsigned), [Template:Outdent](https://en.wikipedia.org/wiki/Template:Outdent), [Template:Archive top](https://en.wikipedia.org/wiki/Template:Archive_top)
- [Manual:$wgDefaultUserOptions](https://www.mediawiki.org/wiki/Manual:$wgDefaultUserOptions) (`date`) and MediaWiki's per-language `$dateFormats`
- `tools/talk_dumps.py`, `tools/talk_fixtures.py`, `tools/talk_split.py`, `tools/talk_compare.py`; the samples of 2026-10-21, committed in `crates/scatter-talk/tests/fixtures/`
- The same samples, moved on 2026-11-03 to [`docs/samples/enwiki-talk/`](../samples/enwiki-talk/README.md)
- Project note `claude/talk-page-conversion.md`

## Amendment log

### A1. Closures and collapsed ranges, not wrapper posts

- **Date:** 2026-10-21
- **Source:** Direct: James, design discussion of 2026-10-21
- **Change:** amends §3, §4, §8, §12
- **Summary:** A wrapper template becomes data, not a box. The comments inside every wrapper are split as anywhere else, and its two calls leave the posts' text, kept verbatim in `imported_from.wrapper`. A wrapper enclosing a whole section is a closure: its statement becomes the closer's post with `status: closed`, a new default status (James: "'closed' is a good name for the status"), appended after the comments it closes, and the thread shows collapsed as every closed thread does. Collapsing a range is a native feature of threads that any editor may use, not an import-only field (James: "Range collapsing should be a native feature"; 0019 A25). Wrapper posts, their `wrap` field and the placeholder rendering are withdrawn, and so is the section fallback for a wrapper enclosing part of a section, which on the 2026-10-21 samples cost the incidents noticeboard 5 of its 38 threads and 195 of its 989 comments. Settles Q2. Chapter text: 13 §5.14, §5.15; 14 §1.5, §1.6, §2.1, §2.4; 22 §2.1.

Replaced text: §3 of this ADR; §4 of this ADR; §8 of this ADR; §12 of this ADR.

### A2. The splitter as built

- **Date:** 2026-10-21
- **Source:** Direct: James, design discussion of 2026-10-21
- **Change:** amends §2, §3, §4, §5, §6, §13
- **Summary:** 0090 now says what `scatter-talk` does, on James's direction that it "should be updated to reflect what the code ended up doing". **Boxes** (James: "The 'barnstar rule' is a good call (though it occurs in other contexts as well where messages are wrapped in pretty boxes)"): a signature inside a table, block element, template call, HTML comment or in-comment wrapper still open on its line does not end the comment; the comment runs on to the line that closes the construct, and only a second signature or a heading before then makes the section fall back. Without it every barnstar section on a user talk page fell back; on the 2026-10-21 samples it recovered all 18 comments lost in Jimbo Wales's archive. **Level-one headings** are read as level two when anything but blank lines is directly under them, not only comments, and a deeper heading with no thread to belong to starts one. **Parents** may be unsigned posts, and unsigned text just before a wrapper that encloses comments is a post of its own. **Wrappers** are recognised only on lines of their own; one encloses a whole section when it opens before anything else and nothing follows it; one that encloses no complete comment is that comment's text. **Aliases:** a signature name counts as the account's own when it makes up at least half of the signatures the account added under names not its own, as well as at least two, so a delivery bot takes no sender's name. **Zones:** a printed zone abbreviation gives a timestamp's offset; the caller supplies the abbreviations and the wiki's offset from siteinfo's `timezone` and the tz database, and `scatter-talk` stays pure. **Testing:** the samples are committed as fixtures (James: "we can commit the sample fixtures if they are not too big"), about 3.3 MB compressed, with a README carrying their licence and attribution, which settles Q6; the test holds the splitter to agreement thresholds rather than a list of known differences, which was never built. Chapter text: 13 §5.12, §5.13, §5.14, §5.15, §5.16; 22 §4.9.

Replaced text: §2 of this ADR.

Replaced text (§3):

> - **Level 1 is not structure.** A level-one heading's text is dropped and the sections under it are threads like any other. This is how the reference desks date their questions (`= October 7 =`). A level-one heading with comments directly under it and no level-two heading is read as level two.
>
> - **A wrapper that encloses a whole section is a closure.** Its statement, the opening call's `result`, `reason` or first parameter, usually signed by the closer, becomes a **closing post**: a `post` by the closer carrying `status: closed` ([0019](0019-discussions.md) §6), appended after the comments it closes, at the closer's time. The thread then shows collapsed, as every closed thread does, with the closing statement as its summary.
>
> - **A wrapper inside one comment**, whose two calls fall within that comment (`{{cot}}` around a long explanation), is that comment's text, rendered with it.

Replaced text (§4):

> - a comment boundary would fall inside a construct that opens before the boundary and closes after it: a table, an HTML block element left open, a template call spanning lines, or a wrapper opened inside a comment that ends before the wrapper closes (§3);

Replaced text: §5 of this ADR; §6 of this ADR; §13 of this ADR.

### A3. `scatter-talk-import`: one mapping for every import job

- **Date:** 2026-10-22
- **Source:** Direct: James, design discussion of 2026-10-22
- **Change:** extends §1, §3, §12
- **Summary:** Mapping a conversion onto thread records is part of the import (James: "it would make sense if the import job handled the mapping, since mapping arguably is part of the import"), done once in a new pure crate that every import job depends on (James: "What if we made it its own crate that others can depend on?"; the name `scatter-talk-import` approved). It keeps `scatter-talk` and `scatter-threads` independent of each other, and spares the fork job and `Special:Import` a dependency on `scatter-ingest`. Chapter text: 13 §5.12, §5.14; 22 §2.1 (by 0005 A103).

### A4. Current text relocated to the architecture chapters

- **Date:** 2026-10-30
- **Source:** 0050 §14
- **Change:** relocates §1–§13

### A5. What a dump's `<siteinfo>` gives the site

- **Date:** 2026-12-05
- **Source:** Direct: James, confirmed 2026-12-05; Claude's call while building the conversion's `Site` from a dump's `<siteinfo>`
- **Change:** amends §5
- **Summary:** §5 said everything wiki-specific comes from `meta=siteinfo` or a dump's `<siteinfo>`. A dump's has only the content language and one local name per namespace, so a conversion from a dump adds those to the canonical English names and keeps English's `Contributions` aliases and UTC. The timezone, zone abbreviations and aliases still need `meta=siteinfo` and the tz database, which no caller reads yet. Chapter text: 13 §5.16.

Replaced text: 13 §5.16.

### A6. The split's own checks, as built

- **Date:** 2026-12-05
- **Source:** Direct: James, confirmed 2026-12-05; Claude's call while building the split's own checks
- **Change:** amends §4
- **Summary:** "Every line in exactly one post" is checked as "no line in two posts, and none outside its section": the splitter leaves blank lines, wrapper calls and outdent marks out of every post by design, so a line in none is not a failure. "Every reply after its parent" also covers a collapsed range, which must name posts of the thread. The reasons recorded are `check-line-twice` and `check-reply-before-parent`; `scatter-talk` carries them as `Fallback::Construct` values behind two constants, since a new variant would break its published API. Chapter text: 13 §5.15.

Replaced text: 13 §5.15.

### A7. Fallback counts in the job report

- **Date:** 2026-12-05
- **Source:** Direct: James, confirmed 2026-12-05; Claude's call while building the fallback counts
- **Change:** extends §4
- **Summary:** The job report's talk counts gain `fallbacks`, a map from reason to the number of sections and pages kept as one post, absent when empty; the reasons are those `imported_from.fallback` records. `triplespace import` and `triplespace adopt` print them. Chapter text: 13 §5.15.

### A8. The timezone: `jiff` in the import layer, from siteinfo or the operator

- **Date:** 2026-12-06
- **Source:** Direct: James, 2026-12-06, on SCA-657; the crate after Claude's check of `jiff` and `chrono-tz`
- **Change:** extends §5
- **Summary:** The wiki's timezone is a zone name, and its default offset and the abbreviations its signatures print come from the tz database: `jiff` with its bundled database, in the import layer, which hands `scatter-talk` the offsets as data so the splitter stays pure. `jiff` lists a zone's transitions with each abbreviation and offset (`CET` +60, `CEST` +120 for `Europe/Berlin`) and brings two small crates of its own; `chrono-tz` answers an abbreviation for an instant but does not list a zone's transitions. An adoption from a live wiki reads `meta=siteinfo` for the zone and the aliases; a conversion from a dump takes them from the operator and stays UTC and English's without. The dependency enters the crate map when it is built. Chapter text: 13 §5.16.

### A9. Imported posts on the page: what the thread read sends, and how a heading post is drawn

- **Date:** 2026-12-06
- **Source:** Direct: Claude, while building anchors, bylines and heading posts on the discussion page (SCA-665, SCA-666), 2026-12-06; unconfirmed
- **Change:** extends §3, §6, §9
- **Summary:** The thread read (`GET /thread/{id}`) sends each imported post's `importedFrom`, with the comment's own keys of `imported_from`: `name`, `id`, `signed_as` and `timestamp`; `signed_as` is left out where the author is hidden from the viewer. The site writes the ID as an empty anchor at the head of the post, shows the original time in the byline in place of the import's, and adds "signed as" only where the signature's name is not the author's. A heading post is rendered as a heading at its level by the wikitext renderer and is drawn without a byline, since a heading upstream has none; its author stays in the record and the history. The legacy ID is not written as an anchor: the conversion derives it but `imported_from` has no key for it, and adding one changes the payload (§8), which is left for James. Chapter text: 13 §5.13, §5.17.

### A10. An imported post's activity row shows at its original time

- **Date:** 2026-12-06
- **Source:** Direct: Claude, while building threads in logs and feeds (SCA-671), 2026-12-06; unconfirmed
- **Change:** extends §6
- **Summary:** The activity row of an imported `create` or `post` shows at `imported_from.timestamp` where the import recorded one, so recent changes and contributions list a converted discussion in the past and not as new. This follows adopted revisions, whose rows show at their source time (0035 A12). The record's own time and `as:published` stay the import's, as §6 has them, and so do `view.post.published` and a thread's `created` and `last_post`; whether the talk page's order by last activity should also read original times is left open. Chapter text: 16 §6.1.

### A11. The timezone as built: what is read from the tz database, and the operator's options

- **Date:** 2026-12-06
- **Source:** Direct: Claude, while building the wiki's timezone and aliases (SCA-664), 2026-12-06; unconfirmed
- **Change:** extends §5, §9
- **Summary:** The calls made in building A8. The offset of a timestamp without a zone is the zone's standard time under the database's latest rules: the splitter takes one offset, which cannot follow daylight saving, and MediaWiki's signatures print their zone, so it is read only for older or hand-written ones. An abbreviation with several historical offsets means the latest; an offset-only name (`+03`) is no abbreviation. The DiscussionTools switch is midnight on 2022-07-12 in the zone, from the same database. The operator's options are `--timezone` and the four repeatable alias flags on `adopt`, `import pages` and `job start-import`, carried by a queued import as `wiki` in its request; an unknown zone name stops the job before it writes. `action=import` and `Special:Import` do not take them yet, which leaves an upload through the site in UTC; adding parameters there changes the Action API's catalogue and is left for James. The `meta=siteinfo` reader is built and tested and has no caller, because no import reads a live wiki yet. `jiff` is a dependency of `triplespace-api-ingest`, with only its bundled database (`docs/registry/crates.toml`). Chapter text: 13 §5.16.

### A12. `imported_from` keeps the legacy DiscussionTools ID

- **Date:** 2026-12-06
- **Source:** Direct: James, 2026-12-06, on SCA-665
- **Change:** extends §8, §9
- **Summary:** `imported_from` gains the key `legacy_id`: an imported post's legacy DiscussionTools ID, written only where it differs from `id`. James decided it when asked whether the payload should carry it, so that links in the older form land on the post: the conversion already derived the legacy ID and dropped it, since the payload's keys are closed (§8). The thread read sends it in `importedFrom`, and the site writes it as a second anchor on the post. A thread converted before the key existed has no legacy anchor until it is converted again. `Special:GoToComment` does not look a post up by it yet. Chapter text: 13 §5.17; 14 §1.5.

### A13. A fuzz target for the splitter

- **Date:** 2026-12-06
- **Source:** Direct: James, 2026-12-06, asking for a fuzz target for `scatter-talk`. What it asserts, and the history cut from the text, Claude, while building it, 2026-12-06; confirmed by James, 2026-12-06
- **Change:** extends §13
- **Summary:** `fuzz/fuzz_targets/talk.rs` runs `convert` and `attribute` over any text, nightly with the other targets: no panic, and the result holds together (lines in the page, a parent that is another post of the thread, a collapsed range that exists, a fallback of one post, every post attributed, no DiscussionTools ID twice on a page). The history is three revisions, each a longer prefix of the page's lines, by the first user who signed in the lines it added. Chapter text: 22 §4.9.

### A14. "Signed as" is left out for an uploaded author who signed their own name

- **Date:** 2026-12-06
- **Source:** Direct: Claude, while adding imported talk pages to the end-to-end suite, 2026-12-06; confirmed by James, 2026-12-06
- **Change:** amends §6
- **Summary:** The byline compared the signature's name with the author's whole name, so every post of a talk page imported from a file, whose authors are named `{source}>{Name}`, read "harbourwiki>Anna (signed as Anna)". The comparison is with the part after the prefix, and the note stays for an author who signed under another name. Chapter text: 13 §5.13.

Replaced text: in 13 §5.13, "signed as *{name}*" where the signature named another, and its original time."

### A15. An imported post names no hidden author in its DiscussionTools name or ID

- **Date:** 2026-12-09
- **Source:** Direct: Claude, while fixing the access-control audit's R16 (SCA-696), 2026-12-09; unconfirmed
- **Change:** amends §9
- **Summary:** Where an imported post's author is hidden from the reader, the thread read sends `importedFrom` with its `timestamp` alone: `name`, `id` and `legacy_id` are left out with `signed_as`, since each is made of the author's name (`c-{author}-{timestamp}`), and the site then writes no DiscussionTools anchor for the post, which is reached by its revision ID. The author is hidden by a `record` ACL on the post that hides its user, as A9 had it for `signed_as`, or by an `actor` ACL on the author (09 §6.3), which A9 did not look at. A reply's ID also carries its parent's author and time, so a reply to a hidden author's post keeps its `name` and `signed_as` and loses `id` and `legacy_id`. The cost is that a link in the form `Talk:X#c-…` does not land on such a post for a reader outside the group. `Special:GoToComment` is not changed: it is asked by a name the asker already has. Chapter text: 13 §5.17.

Replaced text: 13 §5.17.
