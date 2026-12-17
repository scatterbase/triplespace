# The FamilySearch demo: script

The demo for FamilySearch (SCA-639): guide pages from the FamilySearch Research Wiki become
reviewed, referenced facts about record collections. It runs on a local instance, from the
30-page colonial-records slice (`tools/fs_slice_colonial.txt`). Rehearsed on 2026-12-16;
times are from that run.

## Before the meeting (about 2 minutes)

You need the export in `data/`, built release binaries, Postgres, and Python 3.11 or later
for the extractor's TOML (on Python 3.9, pass a JSON copy of the vocabulary instead).

1. Cut the slice (3 seconds):

   ```sh
   tools/fs_slice.py cut "data/mainDump Bryan Hilderbrand.xml" -o data/fsdemo/slice.xml \
       --titles-file tools/fs_slice_colonial.txt --skip-redirects
   ```

2. Set up a fresh instance (61 seconds, 59 of them mirroring from Wikidata; it retries while
   Wikidata's lag refuses it). The database must not exist yet:

   ```sh
   tools/fs_demo/setup.py --dir ~/fsdemo --slice data/fsdemo/slice.xml --db fsdemo --port 8090
   ```

   The owner is **Demo**; the generated password is in `~/fsdemo/owner-test.pw`.

3. Extract (under a second):

   ```sh
   tools/fs_demo/extract.py data/fsdemo/slice.xml --vocabulary tools/fs_demo/vocabulary.toml \
       --api http://127.0.0.1:8090/w/api.php --out data/fsdemo/table.csv --report data/fsdemo/report.csv
   ```

   It prints 1201 rows and 265 problems. Open `report.csv` in a spreadsheet, filtered to
   Ireland Land and Property, ready for step 7.

4. Sign in as Demo in the browser you will present from.

## The demo (about 15 minutes)

1. **A guide page as it is.** Open `/wiki/Mexico_Colonial_Records`: the table of collections,
   with years, record types, languages and who is in them, under "Spanish Colonization
   (1521-1810)". Say what is not rendered yet: the wiki's templates were not in the export.

2. **The extractor.** Show the command and its output: 30 pages, 1201 proposed rows, 265
   problems, and what it skipped and why. One row per resource per line; every fact will carry
   the page, its revision and the line it came from.

3. **Load the table.** `Special:CreateEntitiesFromFile`, choose `table.csv`. The columns arrive
   mapped (each header is a property ID). Map the two plain columns: **page url** as *Value for
   the reference on every statement* with property `WDP854`, and **line** likewise with `P2`.
   Put the rows in the table. Name the table *FamilySearch colonial records* and the batch.
   Under *The reference on every statement*, add **stated in**: *FamilySearch Research Wiki*.

4. **Check the rows** (under 5 seconds for 1201). The button reads *Create 1138 items, add to
   48, skip 15*. Tick *Only rows with problems* to show the 15 term conflicts.
   - **A repeated citation.** Row 25: RecordSearch 1804886, the Ireland Tithe Applotment Books,
     cited a second time on the same page as 1824-1855 against row 23's 1814-1855. Clear its
     label to keep row 23's; it becomes *matches row 23*, and its facts will join that item.
   - **Fix a value.** Row 656, Campeche: its title says 1638-1944 and its Years covered cell
     1590-1970 (the quality report's *years disagree*). Set start 1638 and end 1944.
   - **Skip a row.** Row 118: "British Armed Forces and Overseas Deaths and Burials, COUNTRY",
     a placeholder the page never filled in. Write `skip` in its *Existing item* cell.
   - Check again: *Create 1137 items, add to 49, skip 15*.

5. **Import** (under 10 seconds, three runs of up to 500 under one batch). Open
   `Special:Jobs`: one job, with Revert on its page.

6. **One collection, several pages.** Open `Q798`, *Former British Colonial Dependencies, Slave
   Registers, 1813-1834* (check its ID on the day; it is the item the Bahamas, Barbados and Sri
   Lanka pages each cite). Its jurisdictions come from three pages; *British Empire* carries
   three references, each opening to the page, the revision and the line. Other such items:
   *Bienes de difuntos : del Virreinato de la Nueva España, 1572-1819* and *Protocolos,
   1508-1898*, each cited by four Central American pages.

7. **The quality report.** In `report.csv`:
   - Ireland Land and Property, line 165: *inverted year range*, "Registry of Deeds Abstracts of
     Wills Vol. III, 1785-1732", where its own URL says 1832.
   - Line 50: *one identifier, different years*, RecordSearch 1804886 as 1814-1855 and as
     1824-1855 (line 52), the same pair the grid flagged in step 4.
   - 18 *placeholder text* rows (`COUNTRY`, "(Add data here)"), 25 *years disagree*, and the
     117 strings no value map holds yet, each with a count and example pages: the curation
     queue.

## What to say it does not do

- **Re-extraction.** Corrections made in the grid do not survive re-extracting a page: the
  prototype keeps no derivation records (the curation queue, SCA-295, and 0071 §8-§9).
- **Per-fact approval.** Approval is per row; a cell can be edited or cleared before import.
- **Writing to Semantic MediaWiki** (0074, SCA-266) and **agent access** through it.
- **Rendering the wiki's templates**: the export held no Template pages.

## Known rough edges (rehearsal, 2026-12-16)

- The job page reads "Job Job 3", and its batch shows a made-up name even though one was typed
  in the rehearsal; check the name takes before the meeting.
- One Ancestry collection appears as two items where the wiki links it two ways (Malta by
  `ukforeignvitals`, Fiji by `1993`); the report does not yet flag identifier aliases.
- The table's draft keeps the 15 unresolved rows, so it is not yet a saved mapping: a second
  file of the same shape goes through the mapping step again until those rows are resolved or
  removed.
- CSP blocks the skin's `data:` fonts (console errors only).
