#!/usr/bin/env python3
"""Propose Semantic MediaWiki annotations for the demo's guide pages (SCA-639, item 6).

Reads the approved items back from the instance and, for each page of the slice, writes
the wikitext a publication step would add to it:

  {{#set:…}}        the page's own facts (its jurisdiction and record type, from the
                    vocabulary's `subject = "page"` mappings, as the extractor reads them)
  {{#subobject:…}}  one per resource the page cites: the item's label and those of its
                    statements that carry a reference to this page and revision

so a correction made in the grid, or to the item afterwards, is what is proposed. Each
SMW property is named after the Triplespace property's English label; item values are
written as their labels, times as years.

  smw.py SLICE.xml --vocabulary tools/fs_demo/vocabulary.toml \\
      --api http://127.0.0.1:8090/w/api.php --out DIR

Writes, in DIR: `{Page title}.wiki` (the page with the annotations appended),
`proposed-edits.diff` (every page's edit as a unified diff) and `summary.csv`.

This is a prototype, not the publication pipeline (0074 still describes writing Cargo):
it appends one block at the end of the page instead of annotating each line in place, it
does not write to a wiki, and the wikitext has been checked for balanced braces only, not
by Semantic MediaWiki.
"""

from __future__ import annotations

import argparse
import collections
import csv
import difflib
import html
import json
import re
import sys
import urllib.parse
import urllib.request
from pathlib import Path
from typing import Dict, List

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
from extract import Extractor, load_vocabulary  # noqa: E402
from fs_slice import read as read_export  # noqa: E402

REFERENCE_URL = "WDP854"
CATEGORY = "Research resources"
BEGIN = "<!-- Proposed by Triplespace from approved items: do not edit by hand -->"
END = "<!-- End of proposed annotations -->"


def call(api: str, **params) -> dict:
    params.setdefault("format", "json")
    data = urllib.parse.urlencode(params).encode()
    return json.loads(urllib.request.urlopen(api, data).read())


def all_items(api: str) -> Dict[str, dict]:
    """Every local item, read by ID until a whole batch is missing."""
    items, n = {}, 1
    while True:
        ids = [f"Q{i}" for i in range(n, n + 50)]
        got = call(api, action="wbgetentities", ids="|".join(ids), props="labels|claims", languages="en")
        found = {k: v for k, v in got.get("entities", {}).items() if "missing" not in v}
        items.update(found)
        if not found:
            return items
        n += 50


def labels_of(api: str, ids: List[str]) -> Dict[str, str]:
    out = {}
    for i in range(0, len(ids), 50):
        got = call(api, action="wbgetentities", ids="|".join(ids[i:i + 50]), props="labels", languages="en")
        for k, v in got.get("entities", {}).items():
            out[k] = v.get("labels", {}).get("en", {}).get("value", k)
    return out


def plain_value(snak: dict, labels: Dict[str, str]):
    """A snak's value as SMW text, or the ID of an item whose label is still to be read."""
    if snak.get("snaktype") != "value":
        return None
    value = snak["datavalue"]["value"]
    kind = snak["datavalue"]["type"]
    if kind == "wikibase-entityid":
        return labels.get(value["id"], value["id"])
    if kind == "time":
        return value["time"].lstrip("+").split("-")[0].lstrip("0") or "0"
    if kind == "monolingualtext":
        return value["text"]
    if kind == "string":
        return value
    return None


def entity_ids(items: Dict[str, dict]) -> List[str]:
    ids = set()
    for item in items.values():
        for pid, claims in item.get("claims", {}).items():
            ids.add(pid)
            for c in claims:
                v = c["mainsnak"].get("datavalue", {})
                if v.get("type") == "wikibase-entityid":
                    ids.add(v["value"]["id"])
    return sorted(ids)


def smw_name(label: str) -> str:
    """An SMW property name: the label, first letter capitalized, without characters a name cannot hold."""
    name = re.sub(r"[#|\[\]{}<>:=]", " ", label).strip()
    return name[:1].upper() + name[1:]


def smw_value(value: str) -> str:
    value = re.sub(r"\s+", " ", value).strip()
    value = value.replace("{{", "{ {").replace("}}", "} }").replace("[[", "[ [").replace("]]", "] ]")
    return value.replace("|", "{{!}}")


def parser_function(name: str, pairs: List[tuple]) -> str:
    """`{{#name: |Property=a;b|+sep=; …}}`, one property a line."""
    lines = ["{{#" + name + ":"]
    for prop, values in pairs:
        values = [smw_value(v) for v in values]
        if prop.startswith("@") or len(values) == 1:
            lines.append(f" |{prop}={values[0]}")
            continue
        sep = next(s for s in (";", "¦", "‖") if not any(s in v for v in values))
        lines.append(f" |{prop}={sep.join(values)}|+sep={sep}")
    lines.append("}}")
    return "\n".join(lines)


def balanced(text: str) -> bool:
    depth = 0
    for token in re.findall(r"\{\{|\}\}", text):
        depth += 1 if token == "{{" else -1
        if depth < 0:
            return False
    return depth == 0


def main() -> int:
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("export")
    p.add_argument("--vocabulary", required=True)
    p.add_argument("--api", required=True, help="the instance's api.php")
    p.add_argument("--out", required=True, help="a folder for the proposed pages, the diff and the summary")
    args = p.parse_args()

    vocab = load_vocabulary(args.vocabulary)
    header, pages = read_export(args.export)
    base_page = re.search(r"<base>(.*?)</base>", header)
    base = base_page.group(1).rsplit("/", 1)[0] + "/" if base_page else ""
    ex = Extractor(vocab, [], base)

    items = all_items(args.api)
    labels = labels_of(args.api, entity_ids(items))

    # page URL -> item ID -> property ID -> values, from the statements that cite the page.
    cited: Dict[str, Dict[str, Dict[str, List[str]]]] = collections.defaultdict(lambda: collections.defaultdict(dict))
    for qid, item in items.items():
        for pid, claims in item.get("claims", {}).items():
            for claim in claims:
                value = plain_value(claim["mainsnak"], labels)
                if value is None:
                    continue
                for ref in claim.get("references", []):
                    for snak in ref.get("snaks", {}).get(REFERENCE_URL, []):
                        url = plain_value(snak, labels)
                        values = cited[url][qid].setdefault(pid, [])
                        if value not in values:
                            values.append(value)

    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    diff: List[str] = []
    summary = []
    for page in pages:
        title = html.unescape(re.search(r"<title>(.*?)</title>", page).group(1))
        revision = re.search(r"<revision>\s*<id>(\d+)</id>", page)
        text = re.search(r"<text[^>]*>(.*?)</text>", page, re.S)
        if "<redirect" in page or not text:
            continue
        before = html.unescape(text.group(1))
        url = f"{base}index.php?title={urllib.parse.quote(title.replace(' ', '_'))}&oldid={revision.group(1) if revision else ''}"

        blocks = []
        facts = ex.page_facts(title, before)
        if facts:
            wanted = [v for values in facts.values() for v in values] + list(facts)
            labels.update(labels_of(args.api, [i for i in wanted if i not in labels]))
            blocks.append(parser_function("set", [(smw_name(labels[pid]), [labels[v] for v in values])
                                                  for pid, values in facts.items()]))
        resources = cited.get(url, {})
        for qid in sorted(resources, key=lambda q: int(q[1:])):
            pairs = [("Title", [labels_of_item(items[qid], qid)]), ("Triplespace item", [qid])]
            pairs += [(smw_name(labels.get(pid, pid)), values) for pid, values in resources[qid].items()]
            pairs.append(("@category", [CATEGORY]))
            blocks.append(parser_function("subobject", pairs))
        block = "\n".join([BEGIN, *blocks, END])
        if not balanced(block):
            sys.exit(f"{title}: the proposed wikitext has unbalanced braces")
        after = before.rstrip("\n") + "\n\n" + block + "\n" if blocks else before
        name = title.replace("/", "_")
        (out / f"{name}.wiki").write_text(after, encoding="utf-8")
        diff += difflib.unified_diff(before.splitlines(), after.splitlines(), f"a/{title}", f"b/{title}", lineterm="")
        summary.append({"page": title, "page facts": sum(len(v) for v in facts.values()),
                        "resources": len(resources),
                        "resource facts": sum(len(v) for r in resources.values() for v in r.values())})

    (out / "proposed-edits.diff").write_text("\n".join(diff) + "\n", encoding="utf-8")
    with open(out / "summary.csv", "w", newline="", encoding="utf-8") as f:
        w = csv.DictWriter(f, fieldnames=["page", "page facts", "resources", "resource facts"])
        w.writeheader()
        w.writerows(summary)
    print(f"{len(items)} items read; {len(summary)} pages, {sum(s['resources'] for s in summary)} subobjects, "
          f"{sum(1 for s in summary if s['page facts'])} pages with facts of their own, to {out}")
    none = [s["page"] for s in summary if not s["resources"]]
    if none:
        print("no approved resources cite: " + "; ".join(none))
    return 0


def labels_of_item(item: dict, qid: str) -> str:
    return item.get("labels", {}).get("en", {}).get("value", qid)


if __name__ == "__main__":
    sys.exit(main())
