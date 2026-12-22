# The FamilySearch demo: script

The demo for FamilySearch (SCA-639): guide pages from the FamilySearch Research Wiki become
reviewed, referenced facts about record collections. It runs on a local instance, from the
30-page colonial-records slice (`tools/fs_slice_colonial.txt`). Rehearsed on 2026-12-16;
times are from that run. Polished on 2026-12-17: templates and references render, the report
flags identifier aliases, and the table is its own saved mapping. Rehearsed again from scratch
on 2026-12-17, on `main` with a fresh database and `setup.py` alone: every count below held.

## Before the meeting (about 2 minutes)

You need the export in `data/`, built release binaries, Postgres, and Python 3.11 or later
for the extractor's TOML (on Python 3.9, put the vendored tomli on the path instead:
`PYTHONPATH=$(ls docs/tomli-*.whl)` before `extract.py` and `smw.py`). Build the front end
(`npm run build` in `ui/`) before the release binaries: the server embeds `ui/dist`, and a
fresh checkout or worktree has none.

1. Cut the slice (3 seconds):

   ```sh
   tools/fs_slice.py cut "data/mainDump Bryan Hilderbrand.xml" -o data/fsdemo/slice.xml \
       --titles-file tools/fs_slice_colonial.txt --skip-redirects
   ```

2. Set up a fresh instance (61 seconds, 59 of them mirroring from Wikidata; it retries while
   Wikidata's lag refuses it, and the second rehearsal took 313 seconds, so do this well
   before the meeting). It also creates stand-in templates for the 13 the slice calls
   (`tools/fs_demo/templates.wiki`), since the export holds none. The database must not exist
   yet:

   ```sh
   tools/fs_demo/setup.py --dir ~/fsdemo --slice data/fsdemo/slice.xml --db fsdemo --port 8090
   ```

   The owner is **Demo**; the generated password is in `~/fsdemo/owner-test.pw`.

   **On a tenant that exists** (a hosted one, such as a wiki of a farm), give its address
   instead; nothing is created or started on this machine:

   ```sh
   FS_DEMO_PASSWORD=… tools/fs_demo/setup.py --dir ~/fsdemo --slice data/fsdemo/slice.xml \
       --api https://wiki.example --user Name@label
   ```

   `Name@label` is a bot password of an account that may create properties, edit templates
   and import. The tenant must list Wikidata as a provider. The script asks for the 82
   entities, which queues them, and waits (30 minutes, `--wait`) while someone runs
   `triplespace follow --provider wikidata --once` on the server. What exists already is
   kept, so a second run completes a first; a property counts only when its data type is the
   vocabulary's too, and the script stops before changing anything where a label is taken by a
   property of another type. A tenant that is not empty gives the local
   properties and items other IDs than P1-P9 and Q1-Q6: the script then writes
   `~/fsdemo/vocabulary.toml` with the tenant's IDs and prints them. Pass that file to
   `extract.py` and `smw.py`, and in step 3 below use the ID it prints for the line in place
   of `P2`. The server needs the build with 0106 A14 for a typed *stated in* to resolve.
   Tested on 2026-12-20 against a second local tenant, addressed by `--api`, that held a
   property and two items already; not yet run against a hosted one.

3. Extract (under a second):

   ```sh
   tools/fs_demo/extract.py data/fsdemo/slice.xml --vocabulary tools/fs_demo/vocabulary.toml \
       --api http://127.0.0.1:8090/w/api.php --out data/fsdemo/table.csv --report data/fsdemo/report.csv
   ```

   It prints 1201 rows and 266 problems. Open `report.csv` in a spreadsheet, filtered to
   Ireland Land and Property, ready for step 7.

4. Sign in as Demo in the browser you will present from.

## The demo (about 15 minutes)

1. **A guide page as it is.** Open `/wiki/Mexico_Colonial_Records`: the table of collections,
   with years, record types, languages and who is in them, under "Spanish Colonization
   (1521-1810)". Then `/wiki/Connecticut_Colonial_Records`: breadcrumb, sidebar, catalogue
   links and numbered references, drawn by the wiki's own template calls. Say that the
   templates are stand-ins (the export held none) and that images are not in the export
   either: seven pages show an image as its source.

2. **The extractor.** Show the command and its output: 30 pages, 1201 proposed rows, 266
   problems, and what it skipped and why. One row per resource per line; every fact will carry
   the page, its revision and the line it came from.

3. **Load the table.** `Special:CreateEntitiesFromFile`, choose `table.csv`. The columns arrive
   mapped (each header is a property ID). Map the two plain columns: **page url** as *Value for
   the reference on every statement* with property `WDP854`, and **line** likewise with `P2`.
   Put the rows in the table. Name the table *FamilySearch colonial records*, tick *Keep it
   as a table of its own* (step 8 opens it by that name), and name the batch
   (*FamilySearch colonial records, December*).
   Under *The reference on every statement*, add **stated in**: *FamilySearch Research Wiki*.
   The name typed in full is enough, or pick it from the menu (0106 A14; before that, the
   name typed and not picked left all 1201 rows invalid).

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
   `Special:Jobs`: one job, with Revert on its page. The page the import ends on reports the
   last run only (*168 items created, 14 added to, 4 not written*), not the three together. Its *Batch* is a hash, not the name
   typed: the log never holds a batch's name, only a hash of it with the operator's key, so
   nobody else can join or pose as the batch (16 §2.2).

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
   - *identifier alias?*: "UK, Foreign and Overseas Registers of British Subjects, 1628-1969"
     is Ancestry `ukforeignvitals` on Malta's page and nine others, and Ancestry `1993` on
     Fiji's. The import made two items of it; someone who knows the collection decides
     whether they are one.
   - 18 *placeholder text* rows (`COUNTRY`, "(Add data here)"), 25 *years disagree*, and the
     117 strings no value map holds yet, each with a count and example pages: the curation
     queue.

8. **Next month's file.** On the table's page, follow the link to fill it from a file, or open
   `Special:CreateEntitiesFromFile/Table:FamilySearch colonial records`. The page says the 15
   unresolved rows wait in the table and that a file opens as a new table under its columns:
   choose `table.csv` again and it opens with no mapping step.

9. **Optionally, the same facts for Semantic MediaWiki** (under a second):

   ```sh
   tools/fs_demo/smw.py data/fsdemo/slice.xml --vocabulary tools/fs_demo/vocabulary.toml \
       --api http://127.0.0.1:8090/w/api.php --out data/fsdemo/smw
   ```

   It reads the approved items back from the instance (1143 of them) and writes, for each of
   the 30 pages, the page with its annotations appended, and all the edits as one diff
   (`proposed-edits.diff`): a `{{#set:…}}` for the page's own jurisdiction and record type,
   and a `{{#subobject:…}}` for each resource the page cites, 1167 in all, holding the facts
   whose reference is that page. Open `Bahamas Colonial Records.wiki` at the slave registers
   (item Q798 from step 6): its subobject there has the Bahamas' facts only, and Barbados's
   page has its own. A correction made in the grid is what is proposed: Campeche's subobject
   on Mexico's page says 1638 and 1944. This is the project's Week 8 work shown as a
   proposal: nothing is written to a wiki, the block sits at the end of the page and not
   beside each line, and Semantic MediaWiki has not parsed it (only its braces are checked).

## What to say it does not do

- **Re-extraction.** Corrections made in the grid do not survive re-extracting a page: the
  prototype keeps no derivation records (the curation queue, SCA-295, and 0071 §8-§9).
- **Per-fact approval.** Approval is per row; a cell can be edited or cleared before import.
- **Writing to Semantic MediaWiki** (0074, SCA-266) and **agent access** through it.
- **The wiki's own templates**: the export held no Template pages, so the stand-ins draw
  links and boxes, not FamilySearch's layout. Parser functions (`#if`, `#switch`) are not
  expanded yet; none of the 13 needs them.

## Known rough edges (after the polish, 2026-12-17)

- Seven pages show an image as its source: the files are not in the export.
- CSP blocks the skin's `data:` fonts (console errors only).
