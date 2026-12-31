# Leaving for MediaWiki

This guide takes one wiki out of Triplespace, with its history, and into a MediaWiki with
Wikibase. Use it if Triplespace stops working for you, or stops working. The steps read the
database and nothing else, so they do not need a server that runs.

It is a way out, not a way to move between Triplespace installations: for that, see
[Moving an instance](moving-an-instance.md), which keeps everything. What follows from here is in
[chapter 08](../architecture/08-tenants-and-instances.md) §6.9 and §6.10.

## What comes along

| On Triplespace | On MediaWiki |
|---|---|
| Wikitext, JSON and plain-text pages, TemplateStyles sheets | The same, every revision |
| Items and properties | The same, every revision |
| Markdown and YAML pages | Plain-text pages holding the source |
| Tables, boards, scopes, sprints and saved queries | JSON pages holding the definition; the grid, the board or the result is not drawn |
| Talk pages | Wikitext talk pages, with a revision for each post or change |
| Domains, keywords, notations and remote pages | JSON pages; in a statement, an external identifier |
| Another wiki's items and properties (`WDQ42`), and your statements about them | Local items and properties with numbers above a billion (`Q1000000042`), each saying what it stands for; `Wikidata entity:Q42` leads there |

**Left behind:** files' contents, accounts and passwords, preferences and watchlists, page
protection, blocks, the logs, and deleted pages. Authors stay on their edits by name.

!!! warning "Restricted pages become readable"
    MediaWiki has no way to keep a page from being read. A page that only some may read here
    becomes readable by everyone who can read the new wiki. The dump therefore puts such pages in a
    file of their own, `restricted.xml`, and only when you ask. Import it only into a wiki that is
    itself private. The file also holds single revisions of public pages where the account you
    named may read more of them than the public, such as the name of a hidden account.

## 1. Write the dump

```sh
triplespace mediawiki-dump --database "$TRIPLESPACE_DATABASE_URL" \
    --tenant mywiki --out mywiki-dump
```

To take restricted pages too, add `--reader` and the name of an account that may read them:

```sh
triplespace mediawiki-dump --database "$TRIPLESPACE_DATABASE_URL" \
    --tenant mywiki --out mywiki-dump --reader Alice
```

A wiki that the public may not read needs `--reader`; all of it is then in `restricted.xml`.

The command ends by listing what became something else and what was not carried.
`manifest.json` has the same, for later. If it ends with an error that says the log has lost
records, the dump holds everything else, and revisions are missing from it: a backup made before
the loss may still have them.

## 2. Prepare the new wiki

Install MediaWiki 1.43 with Wikibase Repository, and every extension that `manifest.json` lists
under `extensions`. Start from an empty wiki: the import keeps item and property numbers, and an
item already there would be in the way.

Copy `LocalSettings.triplespace.php` beside `LocalSettings.php`, and include it at the end, after
the extensions are loaded:

```php
require_once __DIR__ . '/LocalSettings.triplespace.php';
```

It names the wiki's own namespaces, and lets items and properties be imported. Set up the
namespaces of Wikibase as its own documentation says: Item is 120 and Property 122 here.

If you want edits to belong to people's new accounts, create those accounts before the import. An
author without one is written as `imported>Alice`.

## 3. Import

In MediaWiki's directory:

```sh
php maintenance/run.php importDump /path/to/mywiki-dump/pages.xml
php maintenance/run.php sql /path/to/mywiki-dump/after-import.sql
php maintenance/run.php runJobs
php maintenance/run.php rebuildrecentchanges
php maintenance/run.php initSiteStats --update
```

Do not skip `after-import.sql`. An import does not tell Wikibase which numbers are taken, so
without it the first new item is refused.

`restricted.xml`, if you wrote one and the new wiki is private, is imported as `pages.xml` is.

## 4. Check

- The number of pages on `Special:Statistics` is about that of `manifest.json`: the pages of its
  files, and the new wiki's own main page.
- Make a new item. Its number follows your last one.
- Open an item that used another wiki's property. The property is now one of your own, with a
  number above a billion; its page says, under *stands for (Triplespace export)*, which it was.
  `stand-ins.tsv` lists them all.
- If you used Wikidata's items, open `Wikidata entity:` and an ID you used, such as
  `Wikidata entity:Q42`. It leads to the item that stands for it.

## Files

The dump has the File pages and not the files. Copy them from the blob store and add them with
MediaWiki's `importImages.php`.
