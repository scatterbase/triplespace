# 0120. Discussion on the subject's page

- **Status:** Proposed
- **Date:** 2026-12-13
- **Author:** James Hare / Claude Opus
- **Uses:** [0008](0008-namespaces-and-document-pages.md), [0012](0012-api-requirements.md), [0069](0069-synchronized-talk-pages.md)

## Context

[0019](0019-discussions.md) made a talk page a composite view over threads: it has no stored text and no records of its own, and its history is the histories of the threads attached to it, presented as one. On the site it was drawn as a page of its own, reached by the subject's Discussion tab, as on MediaWiki.

That page lost what the subject's page had done to make the subject readable. An entity's page turns a code into a presentation: a mirrored entity `wikimedia:enwiki-p69420` reads "en.wikipedia.org: Guido d'Arezzo", with its provenance and a link to its source. Its talk page read "Remote talk:Wikimedia:enwiki-p69420", and a reader had to go back to the subject to learn what was being discussed. Doing that work a second time on the talk page would duplicate it, and a thread page, one step further away, had less still.

The design already made the change small. A talk page has no records of its own, so drawing it somewhere else changes no data. Threads already have histories, per thread and per post, and the talk page's composite history already exists (16 §6.1). What did not exist was a way to say that a thread is about one part of its subject, such as one statement, which a reader of a dense entity page needs if threads are to sit beside what they discuss.

### Direction

James's direction, from the design discussion of 2026-12-13:

- **"My idea is to have discussion threads be on the surface of the page or entity instead. They can be in-line, or (by default) they are shown at the end."**
- **"The UI concern I have is preserving discussion history, since people will be expecting that. My idea is to have the history view for the page/entity be reused for that, with the option to view the history for that page/entity, for the discussion, or (for courageous users) both at the same time."**
- **"Each in-line comment can link to its own history, and that link can then link to the full discussion history. The discussion section at the bottom has a convenience link for the full history as well as per-thread ones."**

Claude's answer the same day proposed that in-line threads be drawn as markers that open in place, with every thread also listed at the end; that an anchor name the part by identifier and fall back to the end when the part goes; that the history scopes be a trail the reader widens; that a comparison never mix a page revision with a post; that talk titles keep working for links and clients; and that thread pages carry their home subject's header. James asked for the ADR on those terms.

His answers to the draft, reviewing it the same day:

- **"Yes"**, to whether a listing may carry its own anchor (Q1).
- **"Finest anchor should be to the individual comment"**, to anchors finer than a section (Q2), and, asked which he meant, chose that a new thread can be anchored to one post of another thread, with a section staying the finest anchor in a document page.
- **"Yes"**, to whether the **what changed** filter keeps the threads anchored to what it selects (Q3).
- **"Yes"**, to whether a talk page's wikitext says what each anchored thread is about (Q4).
- **"Confirmed"**, to the four calls the draft made: the Discussion section ends the subject's first tab; a `move` that carries no anchor leaves the new home unanchored; an anchor whose part is not there when it is written is refused; the Both history merges two keyset reads.

## Decision

### 1. Discussion is drawn on its subject's page (amends 0019 §8; amends 0010 §2)

*Current text: [19](../architecture/19-site-ui.md) §1.3, §6.1.*

### 2. A talk title opens its subject's Discussion section (amends 0019 §8; extends 0019 §2)

*Current text: [14](../architecture/14-discussions.md) §1.3; [19](../architecture/19-site-ui.md) §6.1.*

### 3. Anchors (extends 0019 §1, §4 and §7; extends 0049 §6 and §7)

*Current text: [14](../architecture/14-discussions.md) §1.2, §1.5, §1.7, §3.6, §3.7; [16](../architecture/16-logs-feeds-and-notifications.md) §6.1.*

### 4. Anchored threads on the page (extends 0019 §8; extends 0003 §9)

*Current text: [19](../architecture/19-site-ui.md) §4.8, §6.1.*

### 5. One history, with scopes (extends 0010 §5 and §5.7; amends 0010 §5.6; extends 0019 §7)

*Current text: [16](../architecture/16-logs-feeds-and-notifications.md) §6.1; [19](../architecture/19-site-ui.md) §3.3, §3.7, §6.1.*

### 6. A thread page carries its home subject's header (extends 0010 §2)

*Current text: [19](../architecture/19-site-ui.md) §1.3.*

### 7. API (extends 0019 §9)

*Current text: [18](../architecture/18-api.md) §3.2.*

## Alternatives considered

- **Keep the talk page and give it the subject's header.** The smallest change, and it fixes the header in the talk page's view. It keeps two places to read about one subject, and the second still loses the labels and context the subject's page draws. Taken only for thread pages (§6), which remain pages of their own.
- **Threads drawn in full beside what they discuss.** Rejected as the default: an entity's statements are a list read by scanning, and open threads between its rows would make it unreadable. A marker that opens the thread in place gives the same reach.
- **An anchor that follows its part by rewriting.** Rejected: rewriting a thread when its subject changes writes records nobody made, and a part that returns would need another. Resolving the anchor when it is read costs a lookup and writes nothing.
- **Anchors on the home alone.** Rejected reviewing the draft: a thread listed on another item is about a part of that item too, and an anchor is a property of an attachment as a pin is.
- **Anchors to a paragraph or a quoted passage.** Rejected reviewing the draft: they drift as the text changes and need a rule for finding them again. A section is the finest part of a document page, and a post the finest part of a discussion.
- **A history for the discussion apart from the subject's.** Rejected: it is the talk page's composite history in the subject's own frame, reached by a scope, which keeps one history page and one set of filters.

## Consequences

- **A subject's page is where its discussion is read and written.** The Discussion tab becomes a link to a section; the talk page as a page of its own is seen only by the API, by user talk pages and by boards.
- **Nothing about a talk page's data changes.** Its title, page ID, composite history, revisions, wikitext and log are as 0019 left them, so clients that read talk titles keep working, and links to them still resolve.
- **One new operation and one new field.** `anchor` joins the thread operations, and `anchor` the content part's fields, on every record that makes an attachment. Neither is a log event.
- **A comment can be discussed on its own.** A thread anchored to a post sits beside it, so a side discussion does not have to be a reply.
- **The entity page's rendering does not depend on its discussion.** The Discussion section is cached apart from the subject, so a post costs the section and not the page.
- **The Both history merges two keyset reads at the page.** It is the one history that is not one index; its pager carries two cursors.
- **A post's history leads outward.** Post, Thread, Discussion and Both are one control, so a reader reaches the whole history from any comment.

## Open questions

- **Q1. Anchors on listings.** *Settled by §3.*
- **Q2. Anchors finer than a section.** *Settled by §3: a post, in a discussion; nothing finer than a section in a document page.*
- **Q3. What changed and anchored threads.** *Settled by §5.*
- **Q4. Anchors in the talk page's wikitext.** *Settled by §3.*

## References

- [Extension:DiscussionTools](https://www.mediawiki.org/wiki/Extension:DiscussionTools), whose topic containers and comment permalinks sit on the talk page itself
- Google Docs and Microsoft Word comments, anchored in the margin beside the text they are about
