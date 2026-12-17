#!/usr/bin/env python3
"""Cut a slice of FamilySearch Research Wiki pages out of a MediaWiki XML export.

The FamilySearch demo (SCA-639) works on 20-40 pages of the wiki, taken from an export
of its content pages that opens with the dump script's banner and stops partway, in a
PHP stack trace, where the export failed. This reads the export as a stream and keeps
only whole `<page>` elements, so the broken tail is skipped, and writes the export's own
header without the banner, the pages chosen and a closing
`</mediawiki>`: a valid, smaller export that `triplespace import` reads.

  fs_slice.py list DUMP [--match REGEX]
      one line per page whose title matches (default: every page): title, size of the
      text, table rows, external links, resource templates and whether it is a redirect,
      tab-separated, largest first; for choosing the slice
  fs_slice.py cut DUMP -o OUT [--title T ...] [--titles-file FILE] [--match REGEX]
      [--skip-redirects]
      write the pages named (by exact title) or matched; prints what it wrote and which
      named titles the export lacks

Plain `.xml` or `.xml.gz` on either side.
"""

from __future__ import annotations

import argparse
import gzip
import html
import re
import sys
from typing import IO, Iterator

# The templates that carry a resource's identifier on the wiki's pages (the handoff's
# item 4: RecordSearch, FSC, FSDL, FSHI, WorldCat, the collection links).
RESOURCE_TEMPLATES = re.compile(
    r"\{\{\s*(RecordSearch|FSC|FSDL|FSHI|WorldCat|Search Collection Link|Collection Browse Link)\s*\|",
    re.IGNORECASE,
)
EXTERNAL_LINK = re.compile(r"\[https?://")
TABLE_ROW = re.compile(r"^\s*\|-", re.MULTILINE)


def open_text(path: str, mode: str) -> IO[str]:
    if path.endswith(".gz"):
        return gzip.open(path, mode + "t", encoding="utf-8")
    return open(path, mode, encoding="utf-8")


def read(path: str) -> tuple[str, Iterator[str]]:
    """The export's header (everything before the first page) and its whole pages."""
    f = open_text(path, "r")
    header: list[str] = []
    for line in f:
        if line.lstrip().startswith("<page>"):
            first = line
            break
        header.append(line)
    else:
        return "".join(header), iter(())
    # The export opens with the dump script's banner (`=== dumpBackup.php (wiki_en) ===`)
    # before the XML: drop what precedes the declaration or the root element.
    for i, line in enumerate(header):
        if line.lstrip().startswith(("<?xml", "<mediawiki")):
            header = header[i:]
            break

    def pages() -> Iterator[str]:
        block = [first]
        try:
            for line in f:
                stripped = line.lstrip()
                if stripped.startswith("<page>"):
                    block = [line]
                    continue
                block.append(line)
                if stripped.startswith("</page>"):
                    yield "".join(block)
                    block = []
        finally:
            f.close()
        # Whatever follows the last `</page>` is an unfinished page or the export's
        # error: dropped.

    return "".join(header), pages()


def field(page: str, tag: str) -> str:
    m = re.search(rf"<{tag}[^>]*>(.*?)</{tag}>", page, re.DOTALL)
    return html.unescape(m.group(1)) if m else ""


def text_of(page: str) -> str:
    m = re.search(r"<text[^>]*>(.*?)</text>", page, re.DOTALL)
    return html.unescape(m.group(1)) if m else ""


def stats(page: str) -> dict[str, object]:
    text = text_of(page)
    return {
        "title": field(page, "title"),
        "bytes": len(text.encode()),
        "rows": len(TABLE_ROW.findall(text)),
        "links": len(EXTERNAL_LINK.findall(text)),
        "templates": len(RESOURCE_TEMPLATES.findall(text)),
        "redirect": "<redirect" in page,
    }


def list_pages(args: argparse.Namespace) -> int:
    match = re.compile(args.match) if args.match else None
    _, pages = read(args.dump)
    rows = []
    for page in pages:
        title = field(page, "title")
        if match and not match.search(title):
            continue
        rows.append(stats(page))
    rows.sort(key=lambda r: -int(r["bytes"]))
    print("title\tbytes\trows\tlinks\ttemplates\tredirect")
    for r in rows:
        print(f"{r['title']}\t{r['bytes']}\t{r['rows']}\t{r['links']}\t{r['templates']}\t{'yes' if r['redirect'] else ''}")
    return 0


def cut(args: argparse.Namespace) -> int:
    wanted = set(args.title or [])
    if args.titles_file:
        with open(args.titles_file, encoding="utf-8") as f:
            wanted |= {line.strip() for line in f if line.strip() and not line.startswith("#")}
    match = re.compile(args.match) if args.match else None
    if not wanted and not match:
        print("name pages with --title, --titles-file or --match", file=sys.stderr)
        return 2
    header, pages = read(args.dump)
    found: set[str] = set()
    written = 0
    with open_text(args.out, "w") as out:
        out.write(header)
        for page in pages:
            title = field(page, "title")
            if not (title in wanted or (match and match.search(title))):
                continue
            if args.skip_redirects and "<redirect" in page:
                continue
            out.write(page)
            found.add(title)
            written += 1
        out.write("</mediawiki>\n")
    print(f"wrote {written} pages to {args.out}")
    for title in sorted(wanted - found):
        print(f"not in the export: {title}")
    return 0


def main() -> int:
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = p.add_subparsers(dest="command", required=True)
    l = sub.add_parser("list", help="score pages for choosing a slice")
    l.add_argument("dump")
    l.add_argument("--match", help="a regular expression the title must match")
    c = sub.add_parser("cut", help="write the slice")
    c.add_argument("dump")
    c.add_argument("-o", "--out", required=True)
    c.add_argument("--title", action="append", help="an exact title; repeatable")
    c.add_argument("--titles-file", help="exact titles, one a line; # starts a comment")
    c.add_argument("--match", help="a regular expression the title must match")
    c.add_argument("--skip-redirects", action="store_true")
    args = p.parse_args()
    return list_pages(args) if args.command == "list" else cut(args)


if __name__ == "__main__":
    sys.exit(main())
