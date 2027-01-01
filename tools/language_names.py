#!/usr/bin/env python3
"""Writes the English names of languages into `docs/registry/languages.toml`.

    python3 tools/language_names.py

The `[names]` table is replaced by the names Wikidata's `meta=languageinfo` gives the codes of
the file's other lists, in their order; a code it has no name for is left out and printed. Run it after
adding a code. Requests are read-only, fifty codes each, and paced as `capture_values.py` paces
its own, which these go through.
"""

import json
import pathlib
import sys
import time
import tomllib

import capture_values

REGISTRY = pathlib.Path(__file__).resolve().parent.parent / "docs/registry/languages.toml"
TABLE = "[names]\n"
AT_ONCE = 50


def names(codes):
    found = {}
    for i in range(0, len(codes), AT_ONCE):
        if i:
            time.sleep(capture_values.PAUSE)
        body = capture_values.ask({
            "action": "query",
            "meta": "languageinfo",
            "liprop": "name",
            "licode": "|".join(codes[i:i + AT_ONCE]),
            "uselang": "en",
        })
        if "continue" in body or "query" not in body:
            raise SystemExit(f"not a whole answer: {json.dumps(body)[:500]}")
        found.update(body["query"]["languageinfo"])
    return {c: found[c]["name"] for c in codes if found.get(c, {}).get("name")}


def main():
    text = REGISTRY.read_text()
    held = tomllib.loads(text)
    codes = held["wikibase"] + held["added"] + held["text"]
    named = names(codes)
    head, mark, _ = text.partition(TABLE)
    if not mark:
        raise SystemExit(f"no {TABLE.strip()} table in {REGISTRY}")
    # A JSON string is a TOML basic string, and a code is a bare key.
    rows = (f"{c} = {json.dumps(n, ensure_ascii=False)}\n" for c, n in named.items())
    REGISTRY.write_text(head + mark + "".join(rows))
    print(f"{len(named)} names; none for: {[c for c in codes if c not in named]}", file=sys.stderr)


if __name__ == "__main__":
    main()
